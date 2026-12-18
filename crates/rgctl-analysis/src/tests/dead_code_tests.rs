use super::*;
use rgctl_graph::backend::{GraphBackend, MemoryBackend};
use rgctl_graph::schema::{Edge, Node};

fn temp_snapshot(backend: &MemoryBackend) -> (SnapshotNodeStore, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!("dc_{}.bin", Uuid::new_v4()));
    rgctl_graph::write_columnar_from_backend(backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    (store, path)
}

fn build_test_backend() -> MemoryBackend {
    let mut backend = MemoryBackend::new();

    let main_fn = Node::new(NodeType::Function, "main")
        .with_file_path("src/main.rs")
        .with_location(1, 10);
    let used_fn = Node::new(NodeType::Function, "process")
        .with_file_path("src/lib.rs")
        .with_location(1, 5);
    let dead_fn = Node::new(NodeType::Function, "unused_helper")
        .with_file_path("src/lib.rs")
        .with_location(10, 15);
    let used_import = Node::new(NodeType::Import, "std::io")
        .with_file_path("src/main.rs")
        .with_location(1, 1);
    let unused_import = Node::new(NodeType::Import, "std::collections::HashMap")
        .with_file_path("src/main.rs")
        .with_location(2, 2);

    let main_id = main_fn.id;
    let used_id = used_fn.id;
    let _dead_id = dead_fn.id;
    let used_imp_id = used_import.id;
    let _unused_imp_id = unused_import.id;

    backend.insert_node(main_fn).unwrap();
    backend.insert_node(used_fn).unwrap();
    backend.insert_node(dead_fn).unwrap();
    backend.insert_node(used_import).unwrap();
    backend.insert_node(unused_import).unwrap();

    backend
        .insert_edge(Edge::new(main_id, used_id, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(main_id, used_imp_id, EdgeType::Uses))
        .unwrap();

    backend
}

#[test]
fn detects_unreferenced_function() {
    let backend = build_test_backend();
    let (store, path) = temp_snapshot(&backend);

    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();

    let dead_fns: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.kind == DeadCodeKind::UnreferencedFunction)
        .collect();
    assert!(
        dead_fns.iter().any(|f| f.symbol_name == "unused_helper"),
        "should detect unused_helper as dead code"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn main_is_entry_point() {
    let backend = build_test_backend();
    let (store, path) = temp_snapshot(&backend);

    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();

    assert!(
        !report.findings.iter().any(|f| f.symbol_name == "main"),
        "main should not be reported as dead code"
    );
    assert!(
        !report.findings.iter().any(|f| f.symbol_name == "process"),
        "process (called from main) should not be dead code"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn unreferenced_public_fn_reported_as_low_confidence() {
    let mut backend = MemoryBackend::new();
    let public_fn = Node::new(NodeType::Function, "api_handler")
        .with_file_path("src/api.rs")
        .with_location(1, 10)
        .with_visibility(SymbolVisibility::Public);
    backend.insert_node(public_fn).unwrap();

    let (store, path) = temp_snapshot(&backend);

    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    let finding = report
        .findings
        .iter()
        .find(|f| f.symbol_name == "api_handler");
    assert!(
        finding.is_some(),
        "unreferenced public function should be reported as dead code"
    );
    assert_eq!(
        finding.unwrap().confidence,
        DeadCodeConfidence::Low,
        "unreferenced public function should have Low confidence"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn external_import_not_flagged() {
    let mut backend = MemoryBackend::new();
    let main_fn = Node::new(NodeType::Function, "main").with_file_path("src/main.rs");
    let ext_import =
        Node::new(NodeType::Import, "std::collections::HashMap").with_file_path("src/main.rs");
    backend.insert_node(main_fn).unwrap();
    backend.insert_node(ext_import).unwrap();

    let (store, path) = temp_snapshot(&backend);

    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.kind == DeadCodeKind::UnusedImport),
        "external imports without Imports edges should not be flagged"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn entry_point_class_methods_reachable_via_qn_prefix() {
    // Real `discover` graphs carry `Contains` only for File→Symbol (never
    // Type→Method), so methods of entry-point types are reached through
    // qualified-name prefix propagation.
    let mut backend = MemoryBackend::new();
    let class = Node::new(NodeType::Class, "MyController")
        .with_file_path("src/controller.rs")
        .with_qualified_name("MyController")
        .with_visibility(SymbolVisibility::Public);
    let annotation = Node::new(NodeType::Annotation, "RestController");
    let method = Node::new(NodeType::Function, "handle_request")
        .with_file_path("src/controller.rs")
        .with_qualified_name("MyController.handle_request");

    let class_id = class.id;
    let ann_id = annotation.id;

    backend.insert_node(class).unwrap();
    backend.insert_node(annotation).unwrap();
    backend.insert_node(method).unwrap();
    backend
        .insert_edge(Edge::new(class_id, ann_id, EdgeType::AnnotatedWith))
        .unwrap();

    let (store, path) = temp_snapshot(&backend);

    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.symbol_name == "handle_request"),
        "methods on entry-point classes should be reachable via qn prefix propagation"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_only_symbols_excluded_by_default() {
    let mut backend = MemoryBackend::new();
    let test_fn = Node::new(NodeType::Function, "test_something")
        .with_file_path("tests/test_api.rs")
        .with_location(1, 10);
    backend.insert_node(test_fn).unwrap();

    let (store, path) = temp_snapshot(&backend);

    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.symbol_name == "test_something"),
        "test symbols should be excluded by default"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn glob_matching_works() {
    assert!(glob_matches("*.rs", "main.rs"));
    assert!(glob_matches("test_*", "test_foo"));
    assert!(!glob_matches("*.rs", "main.py"));
    assert!(glob_matches("foo", "foo"));
    assert!(!glob_matches("foo", "bar"));
}

#[test]
fn framework_annotation_matching_is_anchored() {
    // Exact simple names (case-insensitive).
    assert!(is_framework_annotation("RestController"));
    assert!(is_framework_annotation("Service"));
    assert!(is_framework_annotation("Bean"));
    assert!(is_framework_annotation("Inject"));
    assert!(is_framework_annotation("Export"));
    // Qualified names resolve to their last segment.
    assert!(is_framework_annotation(
        "org.springframework.stereotype.Service"
    ));
    assert!(is_framework_annotation("jakarta.inject.Inject"));
    // Mapping verbs via the `mapping` suffix rule.
    assert!(is_framework_annotation("RequestMapping"));
    assert!(is_framework_annotation("GetMapping"));
    assert!(is_framework_annotation("PatchMapping"));
    // JUnit family via the `test` suffix rule.
    assert!(is_framework_annotation("Test"));
    assert!(is_framework_annotation("ParameterizedTest"));
    // Endpoint annotations via the `endpoint` suffix rule.
    assert!(is_framework_annotation("Endpoint"));
    assert!(is_framework_annotation("RestControllerEndpoint"));
    // Lifecycle / DI annotations from the expanded list.
    assert!(is_framework_annotation("Autowired"));
    assert!(is_framework_annotation("Scheduled"));
    assert!(is_framework_annotation("EventListener"));
    assert!(is_framework_annotation("MessageDriven"));
    assert!(is_framework_annotation("Stateless"));
}

#[test]
fn lookalike_annotations_are_not_framework_entries() {
    // Substring look-alikes must NOT match (anchored simple-name check).
    assert!(!is_framework_annotation("TestVisible"));
    assert!(!is_framework_annotation("TestConfiguration"));
    assert!(!is_framework_annotation("BeanFactory"));
    assert!(!is_framework_annotation("ServiceLocator"));
    assert!(!is_framework_annotation("ExportedResource"));
    assert!(!is_framework_annotation("InjectionUtils"));
    assert!(!is_framework_annotation("EndpointProvider"));
    assert!(!is_framework_annotation(""));
    assert!(!is_framework_annotation("@"));
}

#[test]
fn lookalike_annotation_does_not_create_entry_point() {
    // `@TestVisible` shares a substring with `@Test` but is not a test
    // runner entry point: the annotated class and its method must stay
    // in the dead-code report.
    let mut backend = MemoryBackend::new();
    let class = Node::new(NodeType::Class, "MyInternal").with_file_path("src/internal.rs");
    let annotation = Node::new(NodeType::Annotation, "TestVisible");
    let method = Node::new(NodeType::Function, "helper").with_file_path("src/internal.rs");

    let class_id = class.id;
    let ann_id = annotation.id;
    let method_id = method.id;

    backend.insert_node(class).unwrap();
    backend.insert_node(annotation).unwrap();
    backend.insert_node(method).unwrap();
    backend
        .insert_edge(Edge::new(class_id, ann_id, EdgeType::AnnotatedWith))
        .unwrap();
    backend
        .insert_edge(Edge::new(class_id, method_id, EdgeType::Contains))
        .unwrap();

    let (store, path) = temp_snapshot(&backend);

    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        report.findings.iter().any(|f| f.symbol_name == "helper"),
        "@TestVisible must not make the class a framework entry point"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn pascal_case_main_is_entry_point() {
    // C# `Program.Main` — PascalCase `Main` in a `.cs` source must seed
    // reachability.
    let mut backend = MemoryBackend::new();
    let main_fn = Node::new(NodeType::Function, "Main").with_file_path("src/Program.cs");
    let helper = Node::new(NodeType::Function, "Run").with_file_path("src/Program.cs");
    let main_id = main_fn.id;
    let helper_id = helper.id;
    backend.insert_node(main_fn).unwrap();
    backend.insert_node(helper).unwrap();
    backend
        .insert_edge(Edge::new(main_id, helper_id, EdgeType::Calls))
        .unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        !report.findings.iter().any(|f| f.symbol_name == "Main"),
        "PascalCase Main in .cs must be an entry point"
    );
    assert!(
        !report.findings.iter().any(|f| f.symbol_name == "Run"),
        "callees of Main must be reachable"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn pascal_case_main_outside_csharp_is_not_entry_point() {
    // A dead class named `Main` in Java (or any non-C#/F# language) must
    // stay reportable — the PascalCase gate is `.cs`/`.fs`-only.
    let mut backend = MemoryBackend::new();
    let main_class = Node::new(NodeType::Class, "Main").with_file_path("src/Main.java");
    backend.insert_node(main_class).unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        report.findings.iter().any(|f| f.symbol_name == "Main"),
        "a Java class named Main is not a program entry point"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn elixir_otp_callbacks_seeded_only_for_behaviour_modules() {
    // GenServer behaviour callbacks are invoked by the BEAM — but only
    // in modules that actually adopt the behaviour (`use GenServer`
    // emits an `Extends` edge from the module).
    let mut backend = MemoryBackend::new();
    let gen_server = Node::new(NodeType::Module, "GenServer").with_file_path("<external>");
    let server_mod = Node::new(NodeType::Module, "Server")
        .with_file_path("lib/server.ex")
        .with_qualified_name("Server");
    let handle_call = Node::new(NodeType::Function, "handle_call")
        .with_file_path("lib/server.ex")
        .with_qualified_name("Server.handle_call");
    let plain_mod = Node::new(NodeType::Module, "Plain")
        .with_file_path("lib/plain.ex")
        .with_qualified_name("Plain");
    let plain_handle = Node::new(NodeType::Function, "handle_call")
        .with_file_path("lib/plain.ex")
        .with_qualified_name("Plain.handle_call");

    let gs_id = gen_server.id;
    let server_id = server_mod.id;
    backend.insert_node(gen_server).unwrap();
    backend.insert_node(server_mod).unwrap();
    backend.insert_node(handle_call).unwrap();
    backend.insert_node(plain_mod).unwrap();
    backend.insert_node(plain_handle).unwrap();
    backend
        .insert_edge(Edge::new(server_id, gs_id, EdgeType::Extends))
        .unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.symbol_name == "handle_call"
                && f.qualified_name.as_deref() == Some("Server.handle_call")),
        "handle_call in a `use GenServer` module must be an entry point"
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.symbol_name == "handle_call"
                && f.qualified_name.as_deref() == Some("Plain.handle_call")),
        "handle_call in a module without the behaviour stays dead-code candidate"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn elixir_application_start_is_entry_point() {
    let mut backend = MemoryBackend::new();
    let start = Node::new(NodeType::Function, "start")
        .with_file_path("lib/my_app.ex")
        .with_qualified_name("MyApp.Application.start");
    backend.insert_node(start).unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        !report.findings.iter().any(|f| f.symbol_name == "start"),
        "Application.start/2 must be an entry point"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn scala_extends_app_is_entry_point() {
    // `object Main extends App` — the subclass executes its body at
    // startup, so it and its callees are reachable.
    let mut backend = MemoryBackend::new();
    let app_trait = Node::new(NodeType::Class, "App").with_file_path("<external>");
    let main_obj = Node::new(NodeType::Class, "Main")
        .with_file_path("src/Main.scala")
        .with_qualified_name("Main");
    let method = Node::new(NodeType::Function, "run")
        .with_file_path("src/Main.scala")
        .with_qualified_name("Main.run");
    let app_id = app_trait.id;
    let main_id = main_obj.id;
    backend.insert_node(app_trait).unwrap();
    backend.insert_node(main_obj).unwrap();
    backend.insert_node(method).unwrap();
    backend
        .insert_edge(Edge::new(main_id, app_id, EdgeType::Extends))
        .unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        !report.findings.iter().any(|f| f.symbol_name == "run"),
        "methods of `extends App` objects must be reachable"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn main_annotation_creates_entry_point() {
    // Swift / Scala 3 `@main` — the annotated declaration is the
    // program entry point.
    let mut backend = MemoryBackend::new();
    let annotation = Node::new(NodeType::Annotation, "main");
    let app_struct = Node::new(NodeType::Struct, "MyApp")
        .with_file_path("src/Main.swift")
        .with_qualified_name("MyApp");
    let method = Node::new(NodeType::Function, "start")
        .with_file_path("src/Main.swift")
        .with_qualified_name("MyApp.start");
    let ann_id = annotation.id;
    let struct_id = app_struct.id;
    backend.insert_node(annotation).unwrap();
    backend.insert_node(app_struct).unwrap();
    backend.insert_node(method).unwrap();
    backend
        .insert_edge(Edge::new(struct_id, ann_id, EdgeType::AnnotatedWith))
        .unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        !report.findings.iter().any(|f| f.symbol_name == "start"),
        "@main-annotated declarations must be framework entry points"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn go_exported_function_is_low_confidence() {
    // Go exports are encoded as uppercase-initial identifiers.
    let mut backend = MemoryBackend::new();
    let exported = Node::new(NodeType::Function, "CorrectnessRoot")
        .with_file_path("src/harness.go")
        .with_visibility(SymbolVisibility::Public);
    backend.insert_node(exported).unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    let finding = report
        .findings
        .iter()
        .find(|f| f.symbol_name == "CorrectnessRoot")
        .expect("exported Go function still reported");
    assert_eq!(
        finding.confidence,
        DeadCodeConfidence::Low,
        "unreferenced Go exports classify as Low"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn elixir_defp_is_high_confidence() {
    // Elixir `def` (public) vs `defp` (private), recorded in `kind`.
    let mut backend = MemoryBackend::new();
    let public = Node::new(NodeType::Function, "public_fn")
        .with_file_path("lib/mod.ex")
        .with_visibility(SymbolVisibility::Public);
    let private = Node::new(NodeType::Function, "private_fn")
        .with_file_path("lib/mod.ex")
        .with_visibility(SymbolVisibility::Private);
    backend.insert_node(public).unwrap();
    backend.insert_node(private).unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    let pub_f = report
        .findings
        .iter()
        .find(|f| f.symbol_name == "public_fn")
        .expect("def function reported");
    let priv_f = report
        .findings
        .iter()
        .find(|f| f.symbol_name == "private_fn")
        .expect("defp function reported");
    assert_eq!(pub_f.confidence, DeadCodeConfidence::Low);
    assert_eq!(priv_f.confidence, DeadCodeConfidence::High);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn c_static_vs_external_linkage_confidence() {
    // C `static` functions have internal linkage (High); non-static
    // definitions may be called from other translation units (Low).
    let mut backend = MemoryBackend::new();
    let static_fn = Node::new(NodeType::Function, "helper")
        .with_file_path("src/a.c")
        .with_visibility(SymbolVisibility::Private);
    let extern_fn = Node::new(NodeType::Function, "api")
        .with_file_path("src/a.c")
        .with_visibility(SymbolVisibility::Public);
    backend.insert_node(static_fn).unwrap();
    backend.insert_node(extern_fn).unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    let s = report
        .findings
        .iter()
        .find(|f| f.symbol_name == "helper")
        .expect("static fn reported");
    let e = report
        .findings
        .iter()
        .find(|f| f.symbol_name == "api")
        .expect("extern fn reported");
    assert_eq!(s.confidence, DeadCodeConfidence::High);
    assert_eq!(e.confidence, DeadCodeConfidence::Low);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn isolated_mutual_recursion_cycle_is_reported() {
    // `dead_a <-> dead_b` with zero external callers: both members are
    // reported as an isolated dead cycle.
    let mut backend = MemoryBackend::new();
    let a = Node::new(NodeType::Function, "dead_a").with_file_path("src/lib.rs");
    let b = Node::new(NodeType::Function, "dead_b").with_file_path("src/lib.rs");
    let a_id = a.id;
    let b_id = b.id;
    backend.insert_node(a).unwrap();
    backend.insert_node(b).unwrap();
    backend
        .insert_edge(Edge::new(a_id, b_id, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(b_id, a_id, EdgeType::Calls))
        .unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    let names: Vec<&str> = report
        .findings
        .iter()
        .map(|f| f.symbol_name.as_str())
        .collect();
    assert!(
        names.contains(&"dead_a") && names.contains(&"dead_b"),
        "isolated cycle members must be reported, got {names:?}"
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.symbol_name == "dead_a" && f.reason.contains("isolated dead cycle")),
        "cycle findings must explain the isolated cycle"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn self_recursive_dead_function_is_reported() {
    let mut backend = MemoryBackend::new();
    let f = Node::new(NodeType::Function, "dead_rec").with_file_path("src/lib.rs");
    let f_id = f.id;
    backend.insert_node(f).unwrap();
    backend
        .insert_edge(Edge::new(f_id, f_id, EdgeType::Calls))
        .unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    assert!(
        report
            .findings
            .iter()
            .any(|x| x.symbol_name == "dead_rec" && x.reason.contains("isolated dead cycle")),
        "self-recursive dead functions must be reported as isolated cycles"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn cycle_reachable_from_dead_root_stays_suppressed() {
    // dead_root -> dead_a <-> dead_b: the cycle is downstream of a dead
    // root and must stay suppressed (root-only semantics).
    let mut backend = MemoryBackend::new();
    let root = Node::new(NodeType::Function, "dead_root").with_file_path("src/lib.rs");
    let a = Node::new(NodeType::Function, "dead_a").with_file_path("src/lib.rs");
    let b = Node::new(NodeType::Function, "dead_b").with_file_path("src/lib.rs");
    let root_id = root.id;
    let a_id = a.id;
    let b_id = b.id;
    backend.insert_node(root).unwrap();
    backend.insert_node(a).unwrap();
    backend.insert_node(b).unwrap();
    backend
        .insert_edge(Edge::new(root_id, a_id, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(a_id, b_id, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(b_id, a_id, EdgeType::Calls))
        .unwrap();

    let (store, path) = temp_snapshot(&backend);
    let report = DeadCodeAnalyzer::new(&store).unwrap().analyze().unwrap();
    let names: Vec<&str> = report
        .findings
        .iter()
        .map(|f| f.symbol_name.as_str())
        .collect();
    assert_eq!(names, vec!["dead_root"], "only the dead root is reported");

    let _ = std::fs::remove_file(&path);
}

#[test]
fn jaxrs_annotations_are_framework_entries() {
    assert!(is_framework_annotation("Path"));
    assert!(is_framework_annotation("GET"));
    assert!(is_framework_annotation("POST"));
    assert!(is_framework_annotation("Put"));
    assert!(is_framework_annotation("DELETE"));
    assert!(is_framework_annotation("Patch"));
    assert!(is_framework_annotation("main"));
    // Anchored: look-alikes still rejected.
    assert!(!is_framework_annotation("PathProvider"));
    assert!(!is_framework_annotation("Postpone"));
    assert!(!is_framework_annotation("Getter"));
}

#[test]
fn simple_name_segments() {
    assert_eq!(simple_name_segment("main"), "main");
    assert_eq!(simple_name_segment("crate::main"), "main");
    assert_eq!(simple_name_segment("Program.Main"), "Main");
    assert_eq!(simple_name_segment("Mod#inner"), "inner");
    assert_eq!(simple_name_segment("__init__"), "__init__");
}

#[test]
fn ends_with_ignore_ascii_case_is_byte_safe() {
    // `haystack[len - suffix.len()..]` used to land inside a multi-byte char.
    assert!(!ends_with_ignore_ascii_case("aé", "x"));
    assert!(ends_with_ignore_ascii_case("aé", "é"));
    assert!(ends_with_ignore_ascii_case("Foo.EX", ".ex"));
    assert!(!ends_with_ignore_ascii_case("short", "longer-suffix"));
}
