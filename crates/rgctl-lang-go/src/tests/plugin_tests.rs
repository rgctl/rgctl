use super::*;

#[test]
fn test_go_plugin_language_id() {
    let plugin = GoPlugin::new().unwrap();
    assert_eq!(plugin.language_id(), "go");
}

#[test]
fn test_go_plugin_file_extensions() {
    let plugin = GoPlugin::new().unwrap();
    assert_eq!(plugin.file_extensions(), vec!["go"]);
}

#[test]
fn test_extract_function() {
    let plugin = GoPlugin::new().unwrap();
    let source = b"func Add(a int, b int) int { return a + b }";
    let symbols = plugin
        .extract_symbols(Path::new("test.go"), source)
        .unwrap();

    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name, "Add");
    assert_eq!(symbols[0].symbol_type, SymbolType::Function);
    assert_eq!(symbols[0].parameters.len(), 2);
}

#[test]
fn test_extract_struct_fields_typed_params_and_new_ctor() {
    let source = br#"
package demo

type User struct {
	Name string
	Age  int
}

func NewUser(name string, age int) *User {
	return &User{Name: name, Age: age}
}

func Sum(a, b int) int {
	return a + b
}
"#;
    let plugin = GoPlugin::new().unwrap();
    let symbols = plugin
        .extract_symbols(Path::new("user.go"), source)
        .unwrap();
    let st = symbols
        .iter()
        .find(|s| s.name == "User" && s.symbol_type == SymbolType::Struct)
        .expect("struct");
    assert!(st.fields.iter().any(|f| f.name == "Name"));
    assert!(st.fields.iter().any(|f| f.name == "Age"));
    assert_eq!(
        st.fields
            .iter()
            .find(|f| f.name == "Name")
            .and_then(|f| f.field_type.as_deref()),
        Some("string")
    );

    let sum = symbols.iter().find(|s| s.name == "Sum").expect("Sum");
    assert_eq!(sum.parameters.len(), 2);
    assert_eq!(sum.parameters[0].name, "a");
    assert_eq!(sum.parameters[1].name, "b");
    assert_eq!(sum.parameters[0].param_type.as_deref(), Some("int"));
    assert_eq!(sum.parameters[1].param_type.as_deref(), Some("int"));

    let ctor = symbols
        .iter()
        .find(|s| {
            s.symbol_type == SymbolType::Function
                && s.metadata.get("is_constructor").and_then(|v| v.as_bool()) == Some(true)
        })
        .expect("constructor");
    assert_eq!(ctor.name, "NewUser");
    assert_eq!(ctor.qualified_name.as_deref(), Some("User.<init>"));
    assert_eq!(ctor.parameters.len(), 2);
    assert_eq!(ctor.parameters[0].param_type.as_deref(), Some("string"));
    assert_eq!(ctor.parameters[1].param_type.as_deref(), Some("int"));
}

#[test]
fn test_extract_struct() {
    let plugin = GoPlugin::new().unwrap();
    let source = b"type User struct { Name string; Age int }";
    let symbols = plugin
        .extract_symbols(Path::new("test.go"), source)
        .unwrap();

    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name, "User");
    assert_eq!(symbols[0].symbol_type, SymbolType::Struct);
    assert_eq!(symbols[0].fields.len(), 2);
}

#[test]
fn test_extract_interface() {
    let plugin = GoPlugin::new().unwrap();
    let source = b"type Reader interface { Read(p []byte) (n int, err error) }";
    let symbols = plugin
        .extract_symbols(Path::new("test.go"), source)
        .unwrap();

    assert!(
        symbols
            .iter()
            .any(|s| s.name == "Reader" && s.symbol_type == SymbolType::Interface)
    );
    let method = symbols
        .iter()
        .find(|s| s.name == "Read" && s.symbol_type == SymbolType::Function)
        .expect("interface method");
    assert_eq!(method.qualified_name.as_deref(), Some("Reader.Read"));
}

#[test]
fn test_method_receiver_qualified_and_selector_calls() {
    let source = br#"
package demo

type Alpha struct{}
func (a *Alpha) ListItems() int { return 1 }

type Beta struct{}
func (b *Beta) ListItems() int { return 2 }

type Orch struct {
	beta *Beta
}
func (o *Orch) Run() int {
	return o.beta.ListItems()
}
"#;
    let plugin = GoPlugin::new().unwrap();
    let path = Path::new("demo.go");
    let symbols = plugin.extract_symbols(path, source).unwrap();
    let run = symbols.iter().find(|s| s.name == "Run").expect("Run");
    assert_eq!(run.qualified_name.as_deref(), Some("Orch.Run"));
    let rels = plugin.extract_relations(path, source, &symbols).unwrap();
    let hit = rels.iter().find(|r| {
        matches!(r.relation_type, RelationType::Calls)
            && (r.from == "Orch.Run" || r.from == "Run")
            && (r.to.contains("ListItems"))
    });
    assert!(hit.is_some(), "expected Run → ListItems, got {rels:?}");
    let hit = hit.unwrap();
    assert_eq!(hit.to_type_hint.as_deref(), Some("Beta"));
    assert!(
        hit.to.ends_with("Beta.ListItems")
            || hit.to_qualified_hint.as_deref() == Some("Beta.ListItems"),
        "got to={} hint={:?}",
        hit.to,
        hit.to_qualified_hint
    );
}

#[test]
fn test_extract_all_single_pass_forward_calls_and_complexity() {
    let source = br#"
package demo

func caller() {
	helper()
	if true {
		return
	}
}

func helper() {}
"#;
    let plugin = GoPlugin::new().unwrap();
    let path = Path::new("test.go");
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
fn test_extract_relations_calls() {
    let source = br#"
package demo

func caller() {
    helper()
}

func helper() {}
"#;
    let plugin = GoPlugin::new().unwrap();
    let path = Path::new("test.go");
    let symbols = plugin.extract_symbols(path, source).unwrap();
    let relations = plugin.extract_relations(path, source, &symbols).unwrap();
    assert!(
        relations.iter().any(|r| {
            matches!(r.relation_type, RelationType::Calls)
                && r.to == "helper"
                && r.to_qualified_hint.as_deref() == Some("demo.helper")
        }),
        "expected Calls -> helper (hint demo.helper), got {relations:?}"
    );
}

#[test]
fn test_implements_and_embed_extends() {
    let source = br#"
package demo

type Runner interface {
	Run()
}

type Remote struct{}
func (r *Remote) Run() {}

type Base struct{}
func (b *Base) BaseMethod() {}

type Derived struct {
	Base
}
"#;
    let plugin = GoPlugin::new().unwrap();
    let path = Path::new("demo.go");
    let symbols = plugin.extract_symbols(path, source).unwrap();
    let relations = plugin.extract_relations(path, source, &symbols).unwrap();
    assert!(
        relations.iter().any(|r| {
            matches!(r.relation_type, RelationType::Implements)
                && r.from == "Remote"
                && r.to == "Runner"
        }),
        "expected Remote IMPLEMENTS Runner, got {relations:?}"
    );
    assert!(
        !relations
            .iter()
            .any(|r| { matches!(r.relation_type, RelationType::Implements) && r.from == "Runner" }),
        "interface must not IMPLEMENTS itself: {relations:?}"
    );
    assert!(
        relations.iter().any(|r| {
            matches!(r.relation_type, RelationType::Extends)
                && r.from == "Derived"
                && r.to == "Base"
        }),
        "expected Derived EXTENDS Base, got {relations:?}"
    );
}

#[test]
fn test_imports_consts_alias_generics_metadata() {
    let source = br#"
package demo

import (
	"fmt"
	tu "example.com/timeutil"
)

type Status int
const (
	StatusPending Status = iota
	StatusActive
)

type UserID string

type Box[T any] struct { Value T }

func Identity[T any](v T) T { return v }
"#;
    let plugin = GoPlugin::new().unwrap();
    let symbols = plugin
        .extract_symbols(Path::new("demo.go"), source)
        .unwrap();

    assert!(
        symbols.iter().any(|s| {
            s.symbol_type == SymbolType::Import
                && s.name == "fmt"
                && s.qualified_name.as_deref() == Some("fmt")
        }),
        "missing fmt Import: {symbols:?}"
    );
    assert!(
        symbols.iter().any(|s| {
            s.symbol_type == SymbolType::Import
                && s.name == "tu"
                && s.qualified_name.as_deref() == Some("example.com/timeutil")
        }),
        "missing aliased Import: {symbols:?}"
    );
    assert!(
        symbols.iter().any(|s| {
            s.name == "StatusPending"
                && s.modifiers.iter().any(|m| m == "const")
                && s.metadata.get("is_const").and_then(|v| v.as_bool()) == Some(true)
        }),
        "missing const StatusPending"
    );
    assert!(
        symbols
            .iter()
            .any(|s| { s.name == "UserID" && s.symbol_type == SymbolType::TypeAlias }),
        "missing TypeAlias UserID"
    );
    let box_sym = symbols
        .iter()
        .find(|s| s.name == "Box" && s.symbol_type == SymbolType::Struct)
        .expect("Box");
    assert!(
        box_sym
            .metadata
            .get("type_params")
            .and_then(|v| v.as_str())
            .is_some_and(|t| t.contains("T")),
        "Box type_params: {:?}",
        box_sym.metadata
    );
    let id = symbols
        .iter()
        .find(|s| s.name == "Identity")
        .expect("Identity");
    assert!(
        id.metadata
            .get("type_params")
            .and_then(|v| v.as_str())
            .is_some_and(|t| t.contains("T")),
        "Identity type_params: {:?}",
        id.metadata
    );
}

mod cri_promote {
    use super::*;
    #[test]
    fn runtime_service_promotes_runpodsandbox() {
        let path = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../example/kubernetes/staging/src/k8s.io/cri-api/pkg/apis/services.go"
        ));
        let Ok(src) = std::fs::read(path) else {
            eprintln!(
                "skipping: kubernetes corpus not present at {}",
                path.display()
            );
            return;
        };
        let plugin = GoPlugin::new().unwrap();
        let extraction = plugin.extract_all(path, &src).unwrap();
        let qns: Vec<_> = extraction
            .symbols
            .iter()
            .filter(|s| s.name == "RunPodSandbox")
            .filter_map(|s| s.qualified_name.clone())
            .collect();
        assert!(
            qns.iter().any(|q| q == "PodSandboxManager.RunPodSandbox"),
            "expected canonical PodSandboxManager.RunPodSandbox declaration: {qns:?}"
        );
        // Embedded interface methods are inherited via Extends + OverrideResolver rather
        // than duplicated as synthetic RuntimeService symbols.
        assert!(
            extraction.relations.iter().any(|r| {
                r.relation_type == RelationType::Extends
                    && r.from.ends_with("RuntimeService")
                    && r.to == "PodSandboxManager"
            }),
            "expected RuntimeService Extends PodSandboxManager relation"
        );
    }
}

mod function_literal_tests {
    use super::*;
    #[test]
    fn literals_are_canonical_callable_bodies_in_both_extraction_apis() {
        let p = GoPlugin::new().unwrap();
        let source=b"package demo\nfunc outer(){a:=func(){\n target()\n };b:=func(){target()};a();b()}\nfunc other(){a:=func(){target()};a()}\nfunc target(){}";
        let file = Path::new("main.go");
        let all = p.extract_all(file, source).unwrap();
        let split = p.extract_symbols(file, source).unwrap();
        let relations = p.extract_relations(file, source, &split).unwrap();
        for symbols in [&all.symbols, &split] {
            let names: std::collections::HashSet<_> = symbols
                .iter()
                .filter(|s| s.name.starts_with("$lambda$"))
                .map(|s| s.qualified_name.as_deref().unwrap())
                .collect();
            assert_eq!(
                names,
                std::collections::HashSet::from([
                    "demo.outer.$lambda$0",
                    "demo.outer.$lambda$1",
                    "demo.other.$lambda$0"
                ])
            );
        }
        for relations in [&all.relations, &relations] {
            for owner in [
                "demo.outer.$lambda$0",
                "demo.outer.$lambda$1",
                "demo.other.$lambda$0",
            ] {
                assert!(
                    relations
                        .iter()
                        .any(|r| r.from == owner && r.to.ends_with("target")),
                    "{owner}: {relations:?}"
                );
            }
        }
    }
}

#[test]
fn import_binding_preserves_explicit_alias_even_when_it_matches_the_path_tail() {
    let source = br#"package demo
import (
    service "example.com/explicit/service"
    "example.com/implicit/service"
)
"#;
    let symbols = GoPlugin::new()
        .unwrap()
        .extract_symbols(Path::new("test.go"), source)
        .unwrap();
    for (path, expected) in [
        ("example.com/explicit/service", true),
        ("example.com/implicit/service", false),
    ] {
        let symbol = symbols
            .iter()
            .find(|symbol| symbol.qualified_name.as_deref() == Some(path))
            .unwrap();
        let binding = symbol.import_binding.as_ref().unwrap();
        assert_eq!(binding.local.as_ref(), "service");
        assert_eq!(
            serde_json::to_value(binding).unwrap()["explicit_alias"],
            expected
        );
        assert!(symbol.metadata.get("import_alias").is_none());
    }
}

#[test]
fn indirect_callable_expressions_keep_the_outer_invocation() {
    let source = r#"package demo
type holder struct { handlers []func() }
func get() []func() { return nil }
func invoke(box holder, value any, ptr **func()) {
    box.handlers[0]()
    get()[0]()
    value.(func())()
    (*(*ptr))()
}
"#;
    let extracted = GoPlugin::new()
        .unwrap()
        .extract_all(Path::new("test.go"), source.as_bytes())
        .unwrap();
    for invocation in [
        "box.handlers[0]()",
        "get()[0]()",
        "value.(func())()",
        "(*(*ptr))()",
    ] {
        assert!(
            extracted.relations.iter().any(|relation| {
                let loc = &relation.location;
                relation.relation_type == RelationType::Calls
                    && relation.indirect_call
                    && relation.call_signature.as_ref().is_some_and(|signature| {
                        signature
                            .go_value_call
                            .as_ref()
                            .is_some_and(|call| call.arity == Some(0))
                    })
                    && loc.start_line == loc.end_line
                    && source
                        .lines()
                        .nth(loc.start_line - 1)
                        .and_then(|line| line.get(loc.start_column..loc.end_column))
                        == Some(invocation)
            }),
            "missing indirect call for {invocation}: {:?}",
            extracted.relations
        );
    }
}

#[test]
fn callable_supplies_survive_special_invocations_and_conversions() {
    let source = r#"package demo
type Handler func()
func target() {}
func iterator(yield func(int) bool) {}
func invoke() {
    (func(cb func()) { cb() })(target)
    _ = Handler(target)
    for range iterator {}
}
"#;
    let extracted = GoPlugin::new()
        .unwrap()
        .extract_all(Path::new("test.go"), source.as_bytes())
        .unwrap();
    for (statement, target) in [
        ("(func(cb func()) { cb() })(target)", "target"),
        ("_ = Handler(target)", "target"),
        ("for range iterator {}", "iterator"),
    ] {
        let line = source
            .lines()
            .position(|line| line.trim() == statement)
            .unwrap()
            + 1;
        assert!(
            extracted.relations.iter().any(|relation| {
                relation.relation_type == RelationType::References
                    && relation.to == target
                    && relation.location.start_line == line
            }),
            "missing reference for {statement}"
        );
    }
}

#[test]
fn go_callable_member_roles_come_from_declaration_syntax() {
    let source = b"package demo\ntype Contract interface { Run() }\ntype Worker struct{}\nfunc (Worker) Run() {}\nfunc Plain() {}\n";
    let symbols = GoPlugin::new()
        .unwrap()
        .extract_all(Path::new("test.go"), source)
        .unwrap()
        .symbols;
    for (qualified, role) in [
        ("Contract.Run", "contract"),
        ("Worker.Run", "receiver"),
        ("Plain", "free"),
    ] {
        let symbol = symbols
            .iter()
            .find(|symbol| {
                symbol
                    .qualified_name
                    .as_deref()
                    .is_some_and(|name| name.ends_with(qualified))
            })
            .unwrap();
        assert_eq!(
            serde_json::to_value(symbol).unwrap()["callable_member_kind"],
            role
        );
    }
}
