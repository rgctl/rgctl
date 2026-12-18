use super::*;

#[test]
fn test_rust_plugin_language_id() {
    let plugin = RustPlugin::new().unwrap();
    assert_eq!(plugin.language_id(), "rust");
}

#[test]
fn test_rust_plugin_file_extensions() {
    let plugin = RustPlugin::new().unwrap();
    assert_eq!(plugin.file_extensions(), vec!["rs"]);
}

#[test]
fn test_rust_plugin_can_handle() {
    let plugin = RustPlugin::new().unwrap();
    assert!(plugin.can_handle(Path::new("test.rs")));
    assert!(plugin.can_handle(Path::new("src/lib.rs")));
    assert!(!plugin.can_handle(Path::new("test.py")));
}

#[test]
fn test_extract_simple_function() {
    let plugin = RustPlugin::new().unwrap();
    let source = b"fn add(a: i32, b: i32) -> i32 { a + b }";
    let symbols = plugin
        .extract_symbols(Path::new("test.rs"), source)
        .unwrap();

    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name, "add");
    assert_eq!(symbols[0].symbol_type, SymbolType::Function);
    assert_eq!(symbols[0].parameters.len(), 2);
    assert_eq!(symbols[0].parameters[0].name, "a");
    assert_eq!(symbols[0].parameters[1].name, "b");
    assert!(symbols[0].return_type.is_some());
}

#[test]
fn test_extract_function_with_modifiers() {
    let plugin = RustPlugin::new().unwrap();
    let source = b"pub async fn fetch_data() -> Result<String> { Ok(String::new()) }";
    let symbols = plugin
        .extract_symbols(Path::new("test.rs"), source)
        .unwrap();

    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name, "fetch_data");
    assert!(symbols[0].modifiers.contains(&"pub".to_string()));
}

#[test]
fn test_extract_struct() {
    let plugin = RustPlugin::new().unwrap();
    let source = b"pub struct User { pub name: String, age: u32 }";
    let symbols = plugin
        .extract_symbols(Path::new("test.rs"), source)
        .unwrap();

    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name, "User");
    assert_eq!(symbols[0].symbol_type, SymbolType::Struct);
    assert_eq!(symbols[0].fields.len(), 2);
    assert_eq!(symbols[0].fields[0].name, "name");
    assert_eq!(symbols[0].fields[1].name, "age");
}

#[test]
fn test_extract_struct_fields_and_new_constructor() {
    let source = br#"
pub struct User {
    pub name: String,
    age: u32,
}

impl User {
    pub fn new(name: String, age: u32) -> Self {
        Self { name, age }
    }
}
"#;
    let plugin = RustPlugin::new().unwrap();
    let symbols = plugin
        .extract_symbols(Path::new("user.rs"), source)
        .unwrap();
    let st = symbols
        .iter()
        .find(|s| s.name == "User" && s.symbol_type == SymbolType::Struct)
        .expect("struct");
    assert_eq!(st.fields.len(), 2);
    assert_eq!(st.fields[0].field_type.as_deref(), Some("String"));
    assert_eq!(st.fields[1].field_type.as_deref(), Some("u32"));
    let ctor = symbols
        .iter()
        .find(|s| {
            matches!(s.symbol_type, SymbolType::Function | SymbolType::Method)
                && s.metadata.get("is_constructor").and_then(|v| v.as_bool()) == Some(true)
        })
        .expect("constructor");
    assert_eq!(ctor.name, "new");
    assert_eq!(ctor.qualified_name.as_deref(), Some("User::<init>"));
    assert!(
        ctor.parameters
            .iter()
            .any(|p| { p.name == "name" && p.param_type.as_deref() == Some("String") })
    );
    assert!(
        ctor.parameters
            .iter()
            .any(|p| p.name == "age" && p.param_type.as_deref() == Some("u32"))
    );
}

#[test]
fn test_extract_enum() {
    let plugin = RustPlugin::new().unwrap();
    let source = b"enum Status { Active, Inactive, Pending }";
    let symbols = plugin
        .extract_symbols(Path::new("test.rs"), source)
        .unwrap();

    let status = symbols
        .iter()
        .find(|s| s.name == "Status" && s.symbol_type == SymbolType::Enum)
        .expect("Status enum");
    assert_eq!(status.fields.len(), 3);
    assert!(symbols.iter().any(|s| {
        s.name == "Active"
            && s.metadata.get("is_enum_variant").and_then(|v| v.as_bool()) == Some(true)
    }));
}

#[test]
fn test_extract_multiple_symbols() {
    let plugin = RustPlugin::new().unwrap();
    let source = br#"
            fn helper() -> i32 { 42 }

            struct Config {
                port: u16,
            }

            fn main() {
                let c = Config { port: 8080 };
            }
        "#;
    let symbols = plugin
        .extract_symbols(Path::new("test.rs"), source)
        .unwrap();

    assert_eq!(symbols.len(), 3); // helper, Config, main
    assert_eq!(symbols[0].name, "helper");
    assert_eq!(symbols[1].name, "Config");
    assert_eq!(symbols[2].name, "main");
}

#[test]
fn test_calculate_complexity_simple() {
    let plugin = RustPlugin::new().unwrap();
    let source = b"fn simple() { println!(\"hello\"); }";
    let symbols = plugin
        .extract_symbols(Path::new("test.rs"), source)
        .unwrap();

    assert_eq!(symbols.len(), 1);
    let complexity = plugin.calculate_complexity(&symbols[0], source).unwrap();

    assert!(complexity.is_some());
    let metrics = complexity.unwrap();
    assert_eq!(metrics.cyclomatic, 1); // No branches
    assert_eq!(metrics.parameters, 0);
}

#[test]
fn test_calculate_complexity_with_branches() {
    let plugin = RustPlugin::new().unwrap();
    let source = br#"
            fn check(x: i32) -> bool {
                if x > 0 {
                    if x < 100 {
                        return true;
                    }
                }
                false
            }
        "#;
    let symbols = plugin
        .extract_symbols(Path::new("test.rs"), source)
        .unwrap();

    assert_eq!(symbols.len(), 1);
    let complexity = plugin.calculate_complexity(&symbols[0], source).unwrap();

    assert!(complexity.is_some());
    let metrics = complexity.unwrap();
    assert_eq!(metrics.cyclomatic, 3); // Base + 2 if statements
    assert!(metrics.cognitive >= 2); // Nested conditions should have cognitive cost
    assert_eq!(metrics.parameters, 1);
    assert_eq!(metrics.returns, 1);
}

#[test]
fn test_calculate_complexity_with_match() {
    let plugin = RustPlugin::new().unwrap();
    let source = br#"
            fn handle(x: Option<i32>) -> i32 {
                match x {
                    Some(v) => v,
                    None => 0,
                }
            }
        "#;
    let symbols = plugin
        .extract_symbols(Path::new("test.rs"), source)
        .unwrap();

    assert_eq!(symbols.len(), 1);
    let complexity = plugin.calculate_complexity(&symbols[0], source).unwrap();

    assert!(complexity.is_some());
    let metrics = complexity.unwrap();
    assert!(metrics.cyclomatic >= 2); // Match + arms
}

#[test]
fn test_complexity_not_calculated_for_structs() {
    let plugin = RustPlugin::new().unwrap();
    let source = b"struct Data { value: i32 }";
    let symbols = plugin
        .extract_symbols(Path::new("test.rs"), source)
        .unwrap();

    assert_eq!(symbols.len(), 1);
    let complexity = plugin.calculate_complexity(&symbols[0], source).unwrap();
    assert!(complexity.is_none()); // Structs don't have complexity
}

#[test]
fn test_source_location_accuracy() {
    let plugin = RustPlugin::new().unwrap();
    let source = br#"
fn first() {}

fn second() {}
"#;
    let symbols = plugin
        .extract_symbols(Path::new("test.rs"), source)
        .unwrap();

    assert_eq!(symbols.len(), 2);
    assert_eq!(symbols[0].location.start_line, 2); // first() on line 2
    assert_eq!(symbols[1].location.start_line, 4); // second() on line 4
}

#[test]
fn test_extract_relations_calls() {
    let source = br#"
fn caller() {
    helper();
}

fn helper() {}
"#;
    let plugin = RustPlugin::new().unwrap();
    let path = Path::new("test.rs");
    let symbols = plugin.extract_symbols(path, source).unwrap();
    let relations = plugin.extract_relations(path, source, &symbols).unwrap();
    assert!(
        relations
            .iter()
            .any(|r| matches!(r.relation_type, RelationType::Calls) && r.to == "helper"),
        "expected Calls -> helper, got {relations:?}"
    );
}

#[test]
fn test_extract_use_imports() {
    let source = br#"use crate::services::order;
use uuid::Uuid as Id;

fn main() {}
"#;
    let plugin = RustPlugin::new().unwrap();
    let symbols = plugin
        .extract_symbols(Path::new("src/main.rs"), source)
        .unwrap();
    let imports: Vec<_> = symbols
        .iter()
        .filter(|s| s.symbol_type == SymbolType::Import)
        .collect();
    assert!(imports.len() >= 2, "{imports:?}");
    assert!(imports.iter().any(|i| i.name == "order"));
    assert!(imports.iter().any(|i| i.name == "Id"));
}

#[test]
fn test_extract_impl_implements_and_derive() {
    let source = br#"
#[derive(Debug)]
struct Item { v: i32 }

impl Default for Item {
    fn default() -> Self { Item { v: 0 } }
}
"#;
    let plugin = RustPlugin::new().unwrap();
    let path = Path::new("src/item.rs");
    let symbols = plugin.extract_symbols(path, source).unwrap();
    let relations = plugin.extract_relations(path, source, &symbols).unwrap();
    assert!(
        relations.iter().any(|r| {
            r.relation_type == RelationType::Implements
                && r.from.ends_with("Item")
                && r.to == "Default"
        }),
        "Implements: {relations:?}"
    );
    assert!(
        relations.iter().any(|r| {
            r.relation_type == RelationType::AnnotatedWith
                && r.from.ends_with("Item")
                && r.to == "derive"
        }),
        "AnnotatedWith: {relations:?}"
    );
    let item = symbols
        .iter()
        .find(|s| s.name == "Item" && s.symbol_type == SymbolType::Struct)
        .expect("struct");
    assert_eq!(item.qualified_name.as_deref(), Some("item::Item"));
}

#[test]
fn test_extract_all_single_pass_forward_calls_and_complexity() {
    let source = br#"
fn caller() {
    helper();
    if true {
        return;
    }
}

fn helper() {}
"#;
    let plugin = RustPlugin::new().unwrap();
    let path = Path::new("test.rs");
    let result = plugin.extract_all(path, source).unwrap();
    assert!(
        result
            .relations
            .iter()
            .any(|r| { r.relation_type == RelationType::Calls && r.to.contains("helper") }),
        "forward Calls -> helper: {:?}",
        result.relations
    );
    let caller = result
        .symbols
        .iter()
        .find(|s| s.name == "caller")
        .expect("caller");
    let from_meta = complexity_from_metadata(caller).expect("rgctl_complexity on extract_all");
    assert_eq!(from_meta.cyclomatic, 2);
    assert_eq!(from_meta.returns, 1);
    let via_api = plugin
        .calculate_complexity(caller, source)
        .unwrap()
        .unwrap();
    assert_eq!(via_api, from_meta);
}

#[test]
fn test_rust_depth_scoped_self_and_turbofish_calls() {
    let source = br#"
struct Widget { id: u32 }

impl Widget {
    fn new() -> Self { Self { id: 0 } }
    fn helper(&self) {}
    fn build(&self) {
        let _w = Widget::new();
        Self::helper(self);
        let _ = parse::<Widget>("");
        self.helper();
    }
}

fn parse<T>(_s: &str) -> Option<T> { None }
"#;
    let plugin = RustPlugin::new().unwrap();
    let result = plugin.extract_all(Path::new("widget.rs"), source).unwrap();
    let calls: Vec<_> = result
        .relations
        .iter()
        .filter(|r| r.relation_type == RelationType::Calls)
        .collect();
    let widget_new = calls.iter().find(|r| {
        r.to_type_hint.as_deref() == Some("Widget")
            && (r.to.contains("new")
                || r.to.contains("<init>")
                || r.to_qualified_hint
                    .as_deref()
                    .is_some_and(|h| h.contains("Widget") && h.contains("new")))
    });
    assert!(
        widget_new.is_some(),
        "expected Widget::new type hint, calls={calls:?}"
    );
    let self_helper = calls.iter().find(|r| {
        r.to.contains("helper")
            && r.to_type_hint.as_deref() == Some("Widget")
            && r.from.contains("build")
    });
    assert!(
        self_helper.is_some(),
        "expected Self::helper -> Widget, calls={calls:?}"
    );
    let turbofish = calls.iter().find(|r| r.to.contains("parse"));
    assert!(
        turbofish.is_some(),
        "expected parse::<Widget> call, calls={calls:?}"
    );
}

#[test]
fn test_rust_depth_enum_variants_type_alias_macro_trait() {
    let source = br#"
enum Status { Active, Inactive }

type Point = (i32, i32);

macro_rules! say {
    ($x:expr) => { $x };
}

trait Drawable {
    type Brush;
    fn draw(&self);
}
"#;
    let plugin = RustPlugin::new().unwrap();
    let result = plugin.extract_all(Path::new("depth.rs"), source).unwrap();
    let status = result
        .symbols
        .iter()
        .find(|s| s.name == "Status" && s.symbol_type == SymbolType::Enum)
        .expect("enum");
    assert!(
        status.fields.iter().any(|f| f.name == "Active"),
        "enum fields: {:?}",
        status.fields
    );
    assert!(
        result.symbols.iter().any(|s| {
            s.name == "Active"
                && s.metadata.get("is_enum_variant").and_then(|v| v.as_bool()) == Some(true)
        }),
        "variant symbol missing: {:?}",
        result.symbols
    );
    assert!(
        result
            .symbols
            .iter()
            .any(|s| s.name == "Point" && s.symbol_type == SymbolType::TypeAlias),
        "type alias: {:?}",
        result.symbols
    );
    assert!(
        result
            .symbols
            .iter()
            .any(|s| s.name == "say" && s.symbol_type == SymbolType::Macro),
        "macro: {:?}",
        result.symbols
    );
    assert!(
        result.symbols.iter().any(|s| {
            s.name == "Brush"
                && s.symbol_type == SymbolType::TypeAlias
                && s.metadata.get("associated").and_then(|v| v.as_bool()) == Some(true)
        }),
        "associated type: {:?}",
        result.symbols
    );
    assert!(
        result.symbols.iter().any(|s| {
            s.name == "draw"
                && s.metadata.get("trait_method").and_then(|v| v.as_bool()) == Some(true)
        }),
        "trait method signature: {:?}",
        result.symbols
    );
}

#[test]
fn actix_get_and_axum_state_emit_exposes_route_and_injects() {
    let source = br#"
use axum::extract::State;
use std::sync::Arc;

#[get("/health")]
async fn health() -> &'static str { "ok" }

async fn list_users(State(state): State<Arc<AppState>>) -> String {
    state.name.clone()
}

struct AppState { name: String }
"#;
    let plugin = RustPlugin::new().unwrap();
    let result = plugin
        .extract_all(Path::new("src/routes.rs"), source)
        .unwrap();
    let routes: Vec<_> = result
        .relations
        .iter()
        .filter(|r| r.relation_type == RelationType::ExposesRoute)
        .collect();
    assert!(
        routes.iter().any(|r| r.to == "GET /health"),
        "actix #[get]: {:?}",
        result.relations
    );
    assert!(
        result
            .relations
            .iter()
            .any(|r| { r.relation_type == RelationType::Injects && r.to.contains("AppState") }),
        "State<Arc<AppState>> Injects: {:?}",
        result.relations
    );
}

#[test]
fn extracts_pub_use_alias_wildcard_and_function_body_use() {
    let source = br#"
pub use rgctl_gql as gql;
pub use rgctl_pipeline::prelude::*;

fn run() {
    use crate::gql::execute;
    let _ = execute();
}
"#;
    let plugin = RustPlugin::new().unwrap();
    let result = plugin.extract_all(Path::new("src/lib.rs"), source).unwrap();
    let imports: Vec<_> = result
        .symbols
        .iter()
        .filter(|s| s.symbol_type == SymbolType::Import)
        .collect();

    assert!(
        imports
            .iter()
            .any(|s| s.name == "gql" && s.qualified_name.as_deref() == Some("rgctl_gql")),
        "pub use alias missing: {imports:?}"
    );
    assert!(
        imports.iter().any(|s| {
            s.name == "*" && s.qualified_name.as_deref() == Some("rgctl_pipeline::prelude::*")
        }),
        "wildcard path missing: {imports:?}"
    );
    assert!(
        imports
            .iter()
            .any(|s| s.name == "execute"
                && s.qualified_name.as_deref() == Some("crate::gql::execute")),
        "function-body use missing: {imports:?}"
    );
}

#[test]
fn extracts_const_static_and_qualified_constant_references() {
    let source = br#"
pub const GRAPH_DIR: &str = ".rgctl";
pub(crate) static COUNTER: usize = 0;
const _: usize = 1;

pub struct Config;
impl Config {
    pub const DEFAULT_LIMIT: usize = 50;
}

pub fn use_consts() -> (&'static str, usize) {
    let a = rgctl_graph::code_graph::GRAPH_DIR;
    let b = crate::config::MAX_ITEMS;
    (a, b)
}
"#;
    let plugin = RustPlugin::new().unwrap();
    let result = plugin
        .extract_all(Path::new("src/code_graph.rs"), source)
        .unwrap();

    let graph_dir = result
        .symbols
        .iter()
        .find(|s| s.name == "GRAPH_DIR" && s.symbol_type == SymbolType::Variable)
        .expect("GRAPH_DIR const extracted");
    assert_eq!(
        graph_dir.qualified_name.as_deref(),
        Some("code_graph::GRAPH_DIR")
    );
    assert_eq!(graph_dir.visibility, SymbolVisibility::Public);
    assert!(graph_dir.modifiers.contains(&"const".to_string()));
    assert_eq!(graph_dir.return_type.as_deref(), Some("&str"));
    assert!(graph_dir.start_byte.is_some());

    let counter = result
        .symbols
        .iter()
        .find(|s| s.name == "COUNTER" && s.symbol_type == SymbolType::Variable)
        .expect("COUNTER static extracted");
    assert_eq!(counter.visibility, SymbolVisibility::Internal);
    assert!(counter.modifiers.contains(&"static".to_string()));

    // Unnamed `const _` should not pollute symbols.
    assert!(
        !result.symbols.iter().any(|s| s.name == "_"),
        "const _ should be ignored"
    );

    // Impl associated const
    let assoc = result
        .symbols
        .iter()
        .find(|s| s.name == "DEFAULT_LIMIT" && s.symbol_type == SymbolType::Variable)
        .expect("associated const extracted");
    assert_eq!(
        assoc.qualified_name.as_deref(),
        Some("code_graph::Config::DEFAULT_LIMIT")
    );

    // Qualified constant references
    let refs: Vec<_> = result
        .relations
        .iter()
        .filter(|r| r.relation_type == RelationType::References)
        .collect();
    assert!(
        refs.iter().any(|r| {
            r.to == "GRAPH_DIR"
                && r.to_qualified_hint.as_deref() == Some("rgctl_graph::code_graph::GRAPH_DIR")
                && r.from.contains("use_consts")
        }),
        "cross-crate qualified constant reference missing: {refs:?}"
    );
    assert!(
        refs.iter().any(|r| {
            r.to == "MAX_ITEMS"
                && r.to_qualified_hint.as_deref() == Some("config::MAX_ITEMS")
                && r.from.contains("use_consts")
        }),
        "crate:: qualified constant reference missing: {refs:?}"
    );
}

#[test]
fn extracts_references_for_type_annotations_struct_literals_and_enum_variants() {
    let source = br#"
use rgctl_service::query::QueryArgs;
use rgctl_service::Command;

pub struct Wrapper {
    pub args: QueryArgs,
}

pub fn handle(input: &QueryArgs, cmd: Command) -> Option<QueryArgs> {
    let local: QueryArgs = QueryArgs { limit: 10 };
    match cmd {
        Command::Query(_) => Some(local),
        _ => None,
    }
}
"#;
    let plugin = RustPlugin::new().unwrap();
    let result = plugin
        .extract_all(Path::new("src/handler.rs"), source)
        .unwrap();
    let refs: Vec<_> = result
        .relations
        .iter()
        .filter(|r| r.relation_type == RelationType::References)
        .collect();

    assert!(
        refs.iter().any(|r| {
            r.from.contains("Wrapper")
                && r.to == "QueryArgs"
                && r.to_qualified_hint.as_deref() == Some("rgctl_service::query::QueryArgs")
        }),
        "field type annotation ref missing: {refs:?}"
    );
    assert!(
        refs.iter().any(|r| {
            r.from.contains("handle")
                && r.to == "QueryArgs"
                && r.to_qualified_hint.as_deref() == Some("rgctl_service::query::QueryArgs")
        }),
        "fn param/struct literal ref missing: {refs:?}"
    );
    assert!(
        refs.iter().any(|r| {
            r.from.contains("handle")
                && r.to == "Query"
                && r.to_qualified_hint.as_deref() == Some("rgctl_service::Command::Query")
        }),
        "enum variant ref missing: {refs:?}"
    );
}
