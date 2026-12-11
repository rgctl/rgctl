use super::*;
use crate::cfg::{ControlFlowGraph, Statement, StatementKind};
use smallvec::SmallVec;
use std::collections::HashSet;
use uuid::Uuid;

fn cfg_with_assign(line: usize, text: &str, defined: &[&str]) -> ControlFlowGraph {
    let mut cfg = ControlFlowGraph::new();
    let id = cfg.entry;
    let mut defined_vars = HashSet::new();
    for d in defined {
        if let Some((receiver, member)) = d.rsplit_once('.') {
            defined_vars.insert(DefVar::Field {
                receiver: receiver.to_string(),
                member: member.to_string(),
            });
        } else {
            defined_vars.insert(DefVar::local(*d));
        }
    }
    if let Some(block) = cfg.blocks.get_mut(&id) {
        block.statements.push(Statement {
            kind: StatementKind::Assignment,
            line,
            text: text.to_string(),
            defined_vars: defined_vars.into_iter().collect(),
            used_vars: SmallVec::new(),
        });
        block.start_line = line;
        block.end_line = line;
    }
    cfg.exits = vec![id];
    cfg
}

#[test]
fn query_excludes_ctors_and_matches_type() {
    let mut index = FieldWriteIndex {
        version: 1,
        graph_digest: None,
        writes: vec![
            FieldWrite {
                function_id: Uuid::new_v4(),
                function_name: "OrderDTO".into(),
                is_constructor: true,
                receiver_local: Some("this".into()),
                receiver_type: Some("OrderDTO".into()),
                member: "status".into(),
                file: "OrderDTO.java".into(),
                line: 10,
                code_snippet: "this.status = status;".into(),
                kind: FieldWriteKind::ThisField,
            },
            FieldWrite {
                function_id: Uuid::new_v4(),
                function_name: "process".into(),
                is_constructor: false,
                receiver_local: Some("order".into()),
                receiver_type: Some("OrderDTO".into()),
                member: "status".into(),
                file: "OrderProcessor.java".into(),
                line: 114,
                code_snippet: "order.status = \"PROCESSED\";".into(),
                kind: FieldWriteKind::DirectField,
            },
        ],
    };
    let hits = index.query(&MutationQuery {
        type_name: "OrderDTO".into(),
        exclude_ctors: true,
        member: None,
        include_unresolved: false,
    });
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].line, 114);

    let _ = &mut index;
}

#[test]
fn extract_uses_type_env() {
    let cfg = cfg_with_assign(5, "order.status = \"X\";", &["order.status"]);
    let mut writes = Vec::new();
    let mut env = HashMap::new();
    env.insert("order".into(), "OrderDTO".into());
    extract_writes_from_cfg(
        &cfg,
        Uuid::new_v4(),
        "process",
        false,
        "P.java",
        &env,
        &mut writes,
    );
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].member, "status");
    assert_eq!(writes[0].receiver_type.as_deref(), Some("OrderDTO"));
    assert_eq!(writes[0].kind, FieldWriteKind::DirectField);
}

#[test]
fn java_cfg_captures_field_write_and_query() {
    use crate::cfg_builder::build_cfg_for_function;
    use crate::cfg_pdg_archive::{CfgPdgArchive, CfgPdgRecord};
    use crate::pdg::ProgramDependenceGraph;
    use rgctl_graph::schema::{GraphParameter, Node, NodeType};
    use std::sync::Arc;

    let source = r#"
public class OrderDTO {
    private String status;
    public OrderDTO(String status) {
        this.status = status;
    }
}
public class OrderProcessor {
    public OrderDTO process(OrderDTO order) {
        order.status = "PROCESSED";
        return order;
    }
}
"#;
    let cfg_ctor = build_cfg_for_function("java", source, "OrderDTO").expect("ctor cfg");
    let cfg_proc = build_cfg_for_function("java", source, "process").expect("process cfg");
    assert!(
        cfg_proc
            .blocks
            .values()
            .flat_map(|b| &b.statements)
            .any(|s| s.defines("order.status")),
        "process CFG should define order.status"
    );

    let mut order_fn = Node::new(NodeType::Function, "OrderDTO");
    order_fn.qualified_name = Some("OrderDTO.<init>".into());
    order_fn
        .properties
        .insert("is_constructor".into(), "true".into());
    order_fn.file_path = Some("OrderDTO.java".into());

    let mut process_fn = Node::new(NodeType::Function, "process");
    process_fn.qualified_name = Some("OrderProcessor.process".into());
    process_fn.file_path = Some("OrderProcessor.java".into());
    process_fn.parameters = vec![GraphParameter {
        name: "order".into(),
        param_type: Some("OrderDTO".into()),
        default_value: None,
    }];

    let id_ctor = order_fn.id;
    let id_proc = process_fn.id;
    let pdg_ctor = ProgramDependenceGraph::build(&cfg_ctor, source.as_bytes()).unwrap();
    let pdg_proc = ProgramDependenceGraph::build(&cfg_proc, source.as_bytes()).unwrap();

    let mut archive = CfgPdgArchive::default();
    archive.insert(CfgPdgRecord {
        function_id: id_ctor,
        code_hash: "a".into(),
        function_name: "OrderDTO".into(),
        file_path: Some("OrderDTO.java".into()),
        cfg: Arc::new(cfg_ctor),
        pdg: Arc::new(pdg_ctor),
    });
    archive.insert(CfgPdgRecord {
        function_id: id_proc,
        code_hash: "b".into(),
        function_name: "process".into(),
        file_path: Some("OrderProcessor.java".into()),
        cfg: Arc::new(cfg_proc),
        pdg: Arc::new(pdg_proc),
    });

    let index =
        FieldWriteIndex::build_from_archive(&archive, &[order_fn, process_fn], None, None, None);
    let hits = index.query(&MutationQuery {
        type_name: "OrderDTO".into(),
        exclude_ctors: true,
        member: None,
        include_unresolved: false,
    });
    assert_eq!(hits.len(), 1, "hits={hits:?}");
    assert!(hits[0].code_snippet.contains("order.status"));
    assert!(!hits[0].is_constructor);
}

#[test]
fn same_file_two_functions_parse_once_resolves_locals() {
    use crate::cfg_builder::build_cfg_for_function;
    use crate::cfg_pdg_archive::{CfgPdgArchive, CfgPdgRecord};
    use crate::pdg::ProgramDependenceGraph;
    use rgctl_graph::schema::{Node, NodeType};
    use std::sync::Arc;
    use tempfile::TempDir;

    let source = r#"
public class Dual {
    public void first(OrderDTO a) {
        OrderDTO x = a;
        x.status = "A";
    }
    public void second(OrderDTO b) {
        OrderDTO y = b;
        y.status = "B";
    }
}
"#;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("Dual.java");
    std::fs::write(&path, source).unwrap();
    let file = path.to_string_lossy().to_string();

    let cfg_first = build_cfg_for_function("java", source, "first").expect("first cfg");
    let cfg_second = build_cfg_for_function("java", source, "second").expect("second cfg");

    let mut first_fn = Node::new(NodeType::Function, "first");
    first_fn.file_path = Some(file.clone().into());
    let mut second_fn = Node::new(NodeType::Function, "second");
    second_fn.file_path = Some(file.clone().into());

    let id_first = first_fn.id;
    let id_second = second_fn.id;
    let pdg_first = ProgramDependenceGraph::build(&cfg_first, source.as_bytes()).unwrap();
    let pdg_second = ProgramDependenceGraph::build(&cfg_second, source.as_bytes()).unwrap();

    let mut archive = CfgPdgArchive::default();
    archive.insert(CfgPdgRecord {
        function_id: id_first,
        code_hash: "1".into(),
        function_name: "first".into(),
        file_path: Some(file.clone()),
        cfg: Arc::new(cfg_first),
        pdg: Arc::new(pdg_first),
    });
    archive.insert(CfgPdgRecord {
        function_id: id_second,
        code_hash: "2".into(),
        function_name: "second".into(),
        file_path: Some(file.clone()),
        cfg: Arc::new(cfg_second),
        pdg: Arc::new(pdg_second),
    });

    let index = FieldWriteIndex::build_from_archive(
        &archive,
        &[first_fn, second_fn],
        None,
        Some(dir.path()),
        None,
    );
    let hits = index.query(&MutationQuery {
        type_name: "OrderDTO".into(),
        exclude_ctors: false,
        member: Some("status".into()),
        include_unresolved: false,
    });
    assert_eq!(hits.len(), 2, "hits={hits:?}");
    assert!(hits.iter().any(|h| h.function_name == "first"));
    assert!(hits.iter().any(|h| h.function_name == "second"));
    assert!(
        hits.iter()
            .all(|h| h.receiver_type.as_deref() == Some("OrderDTO"))
    );
    // Stable sort: same file, earlier line first
    assert!(hits[0].line <= hits[1].line);
}

#[test]
fn java_locals_merge() {
    let source = r#"
public class OrderProcessor {
    public void process(OrderDTO order) {
        OrderDTO other = order;
        other.status = "X";
    }
}
"#;
    let mut env = HashMap::new();
    crate::field_write_locals::merge_local_types("java", source, "process", &mut env);
    assert_eq!(env.get("order").map(String::as_str), Some("OrderDTO"));
    assert_eq!(env.get("other").map(String::as_str), Some("OrderDTO"));
}

#[test]
fn java_instanceof_pattern_field_write_resolves_type() {
    use crate::cfg_builder::build_cfg_for_function;

    let source = r#"
public class OrderDTO {
    public String status;
}
public class Demo {
    public void process(Object o) {
        if (o instanceof OrderDTO ord) {
            ord.status = "DONE";
        }
    }
}
"#;
    let cfg = build_cfg_for_function("java", source, "process").expect("cfg");
    assert!(
        cfg.blocks
            .values()
            .flat_map(|b| &b.statements)
            .any(|s| s.defines("ord.status")),
        "CFG should define ord.status"
    );
    let mut env = HashMap::new();
    crate::field_write_locals::merge_local_types("java", source, "process", &mut env);
    assert_eq!(env.get("ord").map(String::as_str), Some("OrderDTO"));
}

fn mutation_hit_helper(
    language: &str,
    source: &str,
    ctor_cfg_name: &str,
    process_cfg_name: &str,
    ctor_fn: Node,
    process_fn: Node,
    type_name: &str,
    member_substr: &str,
) {
    use crate::cfg_builder::build_cfg_for_function;
    use crate::cfg_pdg_archive::{CfgPdgArchive, CfgPdgRecord};
    use crate::pdg::ProgramDependenceGraph;
    use std::sync::Arc;

    let cfg_ctor = build_cfg_for_function(language, source, ctor_cfg_name)
        .unwrap_or_else(|e| panic!("{language} ctor cfg: {e}"));
    let cfg_proc = build_cfg_for_function(language, source, process_cfg_name)
        .unwrap_or_else(|e| panic!("{language} process cfg: {e}"));

    let id_ctor = ctor_fn.id;
    let id_proc = process_fn.id;
    let pdg_ctor = ProgramDependenceGraph::build(&cfg_ctor, source.as_bytes()).unwrap();
    let pdg_proc = ProgramDependenceGraph::build(&cfg_proc, source.as_bytes()).unwrap();

    let mut archive = CfgPdgArchive::default();
    archive.insert(CfgPdgRecord {
        function_id: id_ctor,
        code_hash: "a".into(),
        function_name: ctor_fn.name.to_string(),
        file_path: ctor_fn.file_path.as_ref().map(|s| s.to_string()),
        cfg: Arc::new(cfg_ctor),
        pdg: Arc::new(pdg_ctor),
    });
    archive.insert(CfgPdgRecord {
        function_id: id_proc,
        code_hash: "b".into(),
        function_name: process_fn.name.to_string(),
        file_path: process_fn.file_path.as_ref().map(|s| s.to_string()),
        cfg: Arc::new(cfg_proc),
        pdg: Arc::new(pdg_proc),
    });

    let index =
        FieldWriteIndex::build_from_archive(&archive, &[ctor_fn, process_fn], None, None, None);
    let hits = index.query(&MutationQuery {
        type_name: type_name.into(),
        exclude_ctors: true,
        member: None,
        include_unresolved: false,
    });
    assert_eq!(
        hits.len(),
        1,
        "{language} expected 1 non-ctor mutation, writes={:?} hits={hits:?}",
        index.writes
    );
    assert!(
        hits[0].member.contains(member_substr) || hits[0].code_snippet.contains(member_substr),
        "{language} member miss: {:?}",
        hits[0]
    );
    assert!(!hits[0].is_constructor);
}

#[test]
fn enclosing_type_name_ruby_method_qualified_name() {
    let n = fn_node(
        "mark_processed",
        "OrderDTO#mark_processed",
        "order.rb",
        false,
        vec![],
    );
    assert_eq!(enclosing_type_name(&n).as_deref(), Some("OrderDTO"));
}

fn fn_node(name: &str, qn: &str, file: &str, is_ctor: bool, params: Vec<(&str, &str)>) -> Node {
    use rgctl_graph::schema::{GraphParameter, NodeType};
    let mut n = Node::new(NodeType::Function, name);
    n.qualified_name = Some(qn.into());
    n.file_path = Some(file.into());
    if is_ctor {
        n.properties.insert("is_constructor".into(), "true".into());
    }
    n.parameters = params
        .into_iter()
        .map(|(name, ty)| GraphParameter {
            name: name.into(),
            param_type: Some(ty.into()),
            default_value: None,
        })
        .collect();
    n
}

#[test]
fn csharp_cfg_captures_field_write_and_query() {
    let source = r#"
class OrderDTO {
  public string status;
  public OrderDTO(string status) { this.status = status; }
}
class OrderProcessor {
  public OrderDTO Process(OrderDTO order) {
    order.status = "PROCESSED";
    return order;
  }
}
"#;
    mutation_hit_helper(
        "csharp",
        source,
        "OrderDTO",
        "Process",
        fn_node("OrderDTO", "OrderDTO.<init>", "OrderDTO.cs", true, vec![]),
        fn_node(
            "Process",
            "OrderProcessor.Process",
            "OrderProcessor.cs",
            false,
            vec![("order", "OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}

#[test]
fn go_cfg_captures_field_write_and_query() {
    let source = r#"
package demo
type OrderDTO struct { Status string }
func NewOrderDTO(status string) *OrderDTO {
  return &OrderDTO{Status: status}
}
func Process(order *OrderDTO) {
  order.Status = "PROCESSED"
}
"#;
    mutation_hit_helper(
        "go",
        source,
        "NewOrderDTO",
        "Process",
        fn_node("NewOrderDTO", "OrderDTO.<init>", "order.go", true, vec![]),
        fn_node(
            "Process",
            "Process",
            "order.go",
            false,
            vec![("order", "*OrderDTO")],
        ),
        "OrderDTO",
        "Status",
    );
}

#[test]
fn rust_cfg_captures_field_write_and_query() {
    let source = r#"
struct OrderDTO { status: String }
impl OrderDTO {
    fn new(status: String) -> Self { OrderDTO { status } }
}
fn process(order: &mut OrderDTO) {
    order.status = String::from("PROCESSED");
}
"#;
    mutation_hit_helper(
        "rust",
        source,
        "new",
        "process",
        fn_node("new", "OrderDTO::<init>", "order.rs", true, vec![]),
        fn_node(
            "process",
            "process",
            "order.rs",
            false,
            vec![("order", "&mut OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}

#[test]
fn python_cfg_captures_field_write_and_query() {
    let source = r#"
class OrderDTO:
    def __init__(self, status: str):
        self.status = status

def process(order: OrderDTO):
    order.status = "PROCESSED"
"#;
    mutation_hit_helper(
        "python",
        source,
        "__init__",
        "process",
        fn_node("__init__", "OrderDTO.<init>", "order.py", true, vec![]),
        fn_node(
            "process",
            "process",
            "order.py",
            false,
            vec![("order", "OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}

#[test]
fn typescript_cfg_captures_field_write_and_query() {
    let source = r#"
class OrderDTO {
  status: string;
  constructor(status: string) { this.status = status; }
}
function process(order: OrderDTO) {
  order.status = "PROCESSED";
}
"#;
    mutation_hit_helper(
        "typescript",
        source,
        "constructor",
        "process",
        fn_node("OrderDTO", "OrderDTO.<init>", "order.ts", true, vec![]),
        fn_node(
            "process",
            "process",
            "order.ts",
            false,
            vec![("order", "OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}

#[test]
fn javascript_cfg_captures_field_write_and_query() {
    let source = r#"
class OrderDTO {
  constructor(status) { this.status = status; }
}
function process(order) {
  order.status = "PROCESSED";
}
"#;
    mutation_hit_helper(
        "javascript",
        source,
        "constructor",
        "process",
        fn_node("OrderDTO", "OrderDTO.<init>", "order.js", true, vec![]),
        fn_node(
            "process",
            "process",
            "order.js",
            false,
            vec![("order", "OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}

#[test]
fn php_cfg_captures_field_write_and_query() {
    let source = r#"<?php
class OrderDTO {
    public function __construct(private string $status) {}

    public function getStatus(): string {
        return $this->status;
    }
}

function process(OrderDTO $order): void {
    $order->status = "PROCESSED";
}
"#;
    mutation_hit_helper(
        "php",
        source,
        "__construct",
        "process",
        fn_node("__construct", "OrderDTO.<init>", "order.php", true, vec![]),
        fn_node(
            "process",
            "process",
            "order.php",
            false,
            vec![("order", "OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}

#[test]
fn ruby_cfg_captures_field_write_and_query() {
    let source = r#"
class OrderDTO
  def initialize(status)
    @status = status
  end

  def mark_processed
    @status = "PROCESSED"
  end
end
"#;
    mutation_hit_helper(
        "ruby",
        source,
        "initialize",
        "mark_processed",
        fn_node("initialize", "OrderDTO.<init>", "order.rb", true, vec![]),
        fn_node(
            "mark_processed",
            "OrderDTO#mark_processed",
            "order.rb",
            false,
            vec![("self", "OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}

#[test]
fn c_cfg_captures_field_write_and_query() {
    let source = r#"
typedef struct { char *status; } OrderDTO;
void order_dto_init(OrderDTO *o, char *status) { o->status = status; }
void process(OrderDTO *order) { order->status = "PROCESSED"; }
"#;
    mutation_hit_helper(
        "c",
        source,
        "order_dto_init",
        "process",
        fn_node(
            "order_dto_init",
            "OrderDTO.<init>",
            "order.c",
            true,
            vec![("o", "OrderDTO")],
        ),
        fn_node(
            "process",
            "process",
            "order.c",
            false,
            vec![("order", "OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}

#[test]
fn cpp_cfg_captures_field_write_and_query() {
    let source = r#"
class OrderDTO {
public:
  const char* status;
  OrderDTO(const char* status) { this->status = status; }
};
OrderDTO process(OrderDTO order) {
  order.status = "PROCESSED";
  return order;
}
"#;
    mutation_hit_helper(
        "cpp",
        source,
        "OrderDTO",
        "process",
        fn_node("OrderDTO", "OrderDTO::<init>", "order.cpp", true, vec![]),
        fn_node(
            "process",
            "process",
            "order.cpp",
            false,
            vec![("order", "OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}

#[test]
fn kotlin_cfg_captures_field_write_and_query() {
    let source = r#"
class OrderDTO {
  var status: String = ""
  constructor(status: String) {
    this.status = status
  }
}
class OrderProcessor {
  fun process(order: OrderDTO): OrderDTO {
    order.status = "PROCESSED"
    return order
  }
}
"#;
    mutation_hit_helper(
        "kotlin",
        source,
        "OrderDTO",
        "process",
        fn_node("OrderDTO", "OrderDTO.<init>", "OrderDTO.kt", true, vec![]),
        fn_node(
            "process",
            "OrderProcessor.process",
            "OrderProcessor.kt",
            false,
            vec![("order", "OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}

#[test]
fn groovy_cfg_captures_field_write_and_query() {
    let source = r#"
class OrderDTO {
  String status
  OrderDTO(String status) { this.status = status }
}
class OrderProcessor {
  OrderDTO process(OrderDTO order) {
    order.status = "PROCESSED"
    return order
  }
}
"#;
    mutation_hit_helper(
        "groovy",
        source,
        "OrderDTO",
        "process",
        fn_node(
            "OrderDTO",
            "OrderDTO.<init>",
            "OrderDTO.groovy",
            true,
            vec![],
        ),
        fn_node(
            "process",
            "OrderProcessor.process",
            "OrderProcessor.groovy",
            false,
            vec![("order", "OrderDTO")],
        ),
        "OrderDTO",
        "status",
    );
}
