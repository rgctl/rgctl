//! Real examples for the complete Tier 1 inventory. Declarative/template
//! languages are explicit non-applicable cases, not invented overload fixtures.
use rgctl_analysis::mro::{InheritanceGraph, MroIndex, MroStrategy};
use rgctl_extraction::{Extractor, GraphBuilder};
use rgctl_graph::{
    backend::MemoryBackend,
    schema::{Edge, Node, NodeType},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};
fn root() -> PathBuf {
    rgctl_test_suite::repo_root()
        .as_path()
        .join("tests/fixtures/tier1_callable_identity")
}
fn cases() -> Vec<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(root().join("inventory.json")).unwrap()).unwrap()
}
fn graph(file: &str, source: &str) -> (Vec<Node>, Vec<Edge>) {
    graph_with_members(file, source, false)
}
fn graph_with_members(file: &str, source: &str, fields: bool) -> (Vec<Node>, Vec<Edge>) {
    static EXTRACTOR: std::sync::OnceLock<Extractor> = std::sync::OnceLock::new();
    let extractor =
        EXTRACTOR.get_or_init(|| Extractor::new(Arc::new(rgctl_languages::default_registry())));
    let extraction = extractor
        .extract_file_with_source(Path::new(file), source.as_bytes().to_vec())
        .unwrap();
    if std::env::var_os("RGCTL_REVIEW_DEBUG").is_some() {
        eprintln!("{file}: {:#?}", extraction);
    }
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(fields);
    extractor
        .populate_graph(&[extraction], &mut builder)
        .unwrap();
    builder.into_graph()
}

#[test]
fn java_fields_share_byte_spans_and_stay_stable_across_line_shifts() {
    let source = r#"package demo;
import java.util.List;
class Base { int value; }
@Deprecated
class Example extends Base {
    /* 😀 */ @Deprecated List<String> first, second;
    int café;
    int value;
    int quote(int value) { return value; }
    int quote(String value) { return value.length(); }
    class Inner { int value; }
}
interface Flags { int LIMIT = 1, OTHER = 2; }
@interface Settings { int CONSTANT = 3; }
enum Choice { FIRST, SECOND; }
record Pair(int left, String right) {}
"#;
    let (nodes, edges) = graph_with_members("Example.java", source, true);
    let fields: Vec<_> = nodes
        .iter()
        .filter(|n| n.has_label("field"))
        .cloned()
        .collect();
    let names: BTreeSet<_> = fields
        .iter()
        .map(|n| n.qualified_name.as_deref().unwrap())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "demo.Base.value",
            "demo.Example.first",
            "demo.Example.second",
            "demo.Example.café",
            "demo.Example.value",
            "demo.Example.Inner.value",
            "demo.Flags.LIMIT",
            "demo.Flags.OTHER",
            "demo.Settings.CONSTANT",
            "demo.Choice.FIRST",
            "demo.Choice.SECOND",
            "demo.Pair.left",
            "demo.Pair.right",
        ])
    );
    assert_eq!(
        fields.iter().map(|n| n.id).collect::<BTreeSet<_>>().len(),
        fields.len()
    );
    for field in fields
        .iter()
        .filter(|n| matches!(n.name.as_ref(), "first" | "second"))
    {
        assert_eq!(field.get_property("field_type_fqn"), Some("java.util.List"));
    }
    let directory = tempfile::tempdir().unwrap();
    let base_path = directory.path().join("base.bin");
    rgctl_graph::write_columnar_from_nodes_edges(nodes, edges, &base_path).unwrap();
    let base = rgctl_graph::SnapshotNodeStore::open(&base_path).unwrap();
    let col = base.columnar().unwrap();
    for field in &fields {
        let (declaration, identifier) = col.node_byte_span(field.id).unwrap();
        let (start, end) = declaration.expect("field declaration span");
        let (name_start, name_end) = identifier.expect("field name span");
        assert_eq!(
            &source[name_start as usize..name_end as usize],
            field.name.as_str()
        );
        assert!(start <= name_start && name_end <= end);
        let restored = col.get_node(field.id).unwrap().unwrap();
        assert_eq!(restored.start_byte, field.start_byte);
        assert_eq!(restored.end_byte, field.end_byte);
        assert!(restored.identity_discriminator().is_none());
    }

    let shifted = format!("\n\n{source}");
    let (nodes, edges) = graph_with_members("Example.java", &shifted, true);
    let head_path = directory.path().join("head.bin");
    rgctl_graph::write_columnar_from_nodes_edges(nodes, edges, &head_path).unwrap();
    let head = rgctl_graph::SnapshotNodeStore::open(&head_path).unwrap();
    for field in &fields {
        let (declaration, identifier) = head.columnar().unwrap().node_byte_span(field.id).unwrap();
        assert_eq!(declaration.unwrap().0, field.start_byte.unwrap() + 2);
        let (start, end) = identifier.unwrap();
        assert_eq!(&shifted[start as usize..end as usize], field.name.as_str());
    }
    let mut changes = rgctl_graph::VecDiffSink::default();
    let stats = rgctl_graph::diff_snapshots(&base, &head, &mut changes).unwrap();
    assert_eq!(stats.nodes_added, 0);
    assert_eq!(stats.nodes_removed, 0);
    assert_eq!(stats.edges_added, 0);
    assert_eq!(stats.edges_removed, 0);
    assert!(
        changes
            .nodes
            .iter()
            .filter(|event| event.kind == rgctl_graph::NodeDeltaKind::Changed)
            .all(|event| matches!(
                event.head.as_ref().unwrap().node_type,
                NodeType::File | NodeType::Module
            )),
        "location-only edits changed semantic nodes: {:?}",
        changes.nodes
    );
}

#[test]
fn java_field_name_span_survives_oversized_annotation() {
    let source = format!(
        "class Example {{ @Label(\"{}\") int target; }}",
        "x".repeat(70_000)
    );
    let (nodes, edges) = graph_with_members("Example.java", &source, true);
    let field = nodes
        .iter()
        .find(|n| n.has_label("field") && n.name == "target")
        .unwrap()
        .clone();
    assert!(field.name_span_overflow.is_some());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("graph.bin");
    rgctl_graph::write_columnar_from_nodes_edges(nodes, edges, &path).unwrap();
    let store = rgctl_graph::SnapshotNodeStore::open(&path).unwrap();
    let (_, name) = store.columnar().unwrap().node_byte_span(field.id).unwrap();
    let (start, end) = name.unwrap();
    assert_eq!(&source[start as usize..end as usize], "target");
}
fn function_keys(nodes: &[Node]) -> BTreeMap<String, (uuid::Uuid, Option<String>)> {
    nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Function)
        .map(|n| {
            (
                format!(
                    "{}\u{1f}{}",
                    n.qualified_name.as_deref().unwrap_or(&n.name),
                    n.identity_discriminator().unwrap_or("")
                ),
                (n.id, n.code_hash.as_ref().map(ToString::to_string)),
            )
        })
        .collect()
}
#[test]
fn inventory_covers_every_registered_tier1_language() {
    let actual: BTreeSet<_> = cases()
        .iter()
        .map(|c| c["language"].as_str().unwrap().to_owned())
        .collect();
    let expected: BTreeSet<_> = rgctl_ast_coverage::bundled_specs()
        .iter()
        .map(|spec| spec.id.to_owned())
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn java_overload_identity_preserves_each_declarations_lossless_name_span() {
    let source = "class Library {\n  int quote(int value) { return value; }\n  int quote(String value) { return value.length(); }\n}\n";
    let (nodes, edges) = graph("Library.java", source);
    let methods: Vec<_> = nodes
        .iter()
        .filter(|node| node.name == "quote")
        .cloned()
        .collect();
    assert_eq!(methods.len(), 2);
    assert_ne!(methods[0].id, methods[1].id);
    assert_ne!(methods[0].start_byte, methods[1].start_byte);
    assert_ne!(
        methods[0].identity_discriminator(),
        methods[1].identity_discriminator()
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.bin");
    rgctl_graph::write_columnar_from_nodes_edges(nodes, edges, &path).unwrap();
    let store = rgctl_graph::SnapshotNodeStore::open(&path).unwrap();
    let columnar = store.columnar().unwrap();
    for method in methods {
        let (declaration, name) = columnar.node_byte_span(method.id).unwrap();
        let (start, end) = declaration.expect("declaration span");
        let (name_start, name_end) = name.expect("name token span");
        assert_eq!(Some(start), method.start_byte);
        assert_eq!(Some(end), method.end_byte);
        assert_eq!(&source[name_start as usize..name_end as usize], "quote");
        assert!(start <= name_start && name_end <= end);
        let restored = columnar.get_node(method.id).unwrap().unwrap();
        assert_eq!(
            restored.identity_discriminator(),
            method.identity_discriminator()
        );
        assert_eq!(restored.start_byte, method.start_byte);
        assert_eq!(restored.end_byte, method.end_byte);
    }
}

#[test]
fn all_tier1_callables_survive_body_edits_line_shifts_parameter_renames_and_snapshots() {
    let expected = BTreeMap::from([
        ("c", 3),
        ("cpp", 3),
        ("csharp", 3),
        ("go", 2),
        ("groovy", 3),
        ("java", 5),
        ("javascript", 2),
        ("kotlin", 3),
        ("markdown", 0),
        ("php", 2),
        ("puppet", 2),
        ("erb", 0),
        ("python", 2),
        ("ruby", 2),
        ("rust", 4),
        ("typescript", 4),
        ("swift", 3),
        ("scala", 3),
        ("dart", 2),
        ("elixir", 3),
        ("lua", 2),
        ("bash", 2),
        ("sql", 2),
        ("hcl", 0),
    ]);
    for case in cases() {
        let language = case["language"].as_str().unwrap();
        let file = case["file"].as_str().unwrap();
        let source = std::fs::read_to_string(root().join(file)).unwrap();
        let (nodes, edges) = graph(file, &source);
        let before = function_keys(&nodes);
        assert_eq!(
            before.len(),
            expected[language],
            "{language}: callable declarations collapsed or missing: {before:?}"
        );
        if before.is_empty() {
            assert!(!case["semantics"].as_str().unwrap().is_empty());
            continue;
        }
        let marker = if source.contains("21") { "21" } else { "11" };
        let candidate = source.replacen(marker, "22", 1);
        let (changed, _) = graph(file, &candidate);
        let after = function_keys(&changed);
        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            after.keys().collect::<Vec<_>>(),
            "{language}: body changed identity"
        );
        let mut count = 0;
        for (key, (id, hash)) in &before {
            assert_eq!(*id, after[key].0, "{language}: UUID changed");
            assert!(hash.is_some(), "{language}: missing code hash for {key}");
            if *hash != after[key].1 {
                count += 1;
            }
        }
        assert_eq!(
            count, 1,
            "{language}: body change leaked across callable boundaries"
        );
        let shifted = graph(file, &format!("\n\n{source}")).0;
        let renamed = graph(file, &source.replace("value", "renamed")).0;
        for variant in [shifted, renamed] {
            let keys = function_keys(&variant);
            assert_eq!(
                before.keys().collect::<Vec<_>>(),
                keys.keys().collect::<Vec<_>>(),
                "{language}: layout/parameter spelling changed identity"
            );
            for (key, (id, _)) in &before {
                assert_eq!(*id, keys[key].0, "{language}: layout/rename changed UUID");
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("graph.bin");
        rgctl_graph::write_columnar_from_nodes_edges(nodes, edges, &path).unwrap();
        let loaded = rgctl_graph::CodeGraph::open_snapshot(&path)
            .unwrap()
            .snapshot()
            .unwrap();
        assert_eq!(
            before,
            function_keys(&loaded.nodes),
            "{language}: snapshot lost callable identity"
        );
    }
}
#[test]
fn inherited_overrides_never_bind_a_different_overload() {
    for language in [
        "cpp",
        "csharp",
        "groovy",
        "java",
        "kotlin",
        "swift",
        "scala",
        "javascript",
        "typescript",
        "python",
        "ruby",
        "php",
        "dart",
    ] {
        let case = cases()
            .into_iter()
            .find(|c| c["language"] == language)
            .unwrap();
        let file = case["file"].as_str().unwrap();
        let source = std::fs::read_to_string(root().join(file)).unwrap();
        let (nodes, edges) = graph(file, &source);
        let method_name = if language == "csharp" {
            "Quote"
        } else {
            "quote"
        };
        let children: Vec<_> = nodes
            .iter()
            .filter(|n| {
                n.node_type == NodeType::Function
                    && n.name.as_str() == method_name
                    && n.qualified_name.as_deref().is_some_and(|q| {
                        q.starts_with("Child.")
                            || q.starts_with("Child::")
                            || q.starts_with("Child#")
                    })
            })
            .collect();
        assert_eq!(
            children.len(),
            1,
            "{language}: expected one Child.{method_name} source method: {nodes:?}"
        );
        let child = children[0];
        let expected = nodes
            .iter()
            .find(|n| {
                n.node_type == NodeType::Function
                    && n.qualified_name.as_deref().is_some_and(|q| {
                        q.starts_with("Base.") || q.starts_with("Base::") || q.starts_with("Base#")
                    })
                    && n.name == child.name
                    && n.identity_discriminator() == child.identity_discriminator()
            })
            .unwrap_or_else(|| panic!("{language}: base missing: {nodes:?}"));
        let extracted_overrides: Vec<_> = edges
            .iter()
            .filter(|edge| {
                edge.edge_type == rgctl_graph::schema::EdgeType::Overrides && edge.from == child.id
            })
            .collect();
        assert_eq!(
            extracted_overrides.len(),
            1,
            "{language}: extraction-time override missing/ambiguous"
        );
        assert_eq!(
            extracted_overrides[0].to, expected.id,
            "{language}: extraction-time override chose another overload"
        );
        let mut backend = MemoryBackend::new();
        backend.insert_nodes_batch(nodes.clone()).unwrap();
        backend.insert_edges_batch(edges).unwrap();
        let mut index = MroIndex::build(
            InheritanceGraph::from_backend(&backend).unwrap(),
            MroStrategy::from_language(language),
        )
        .unwrap();
        index.index_methods_from_backend(&backend).unwrap();
        let overrides = index.overrides_edges();
        assert!(
            overrides
                .iter()
                .any(|edge| edge.from == child.id && edge.to == expected.id),
            "{language}: matching override missing"
        );
        assert!(
            !overrides
                .iter()
                .any(|edge| edge.from == child.id && edge.to != expected.id),
            "{language}: override selected another overload"
        );
    }
}

#[test]
fn literal_calls_bind_their_own_overloads_and_callers() {
    let examples = [
        (
            "cpp",
            "calls.cpp",
            "class Example { public: int quote(int value){return 11;} int quote(const char* value){return 21;} int intCaller(){return quote(7);} int stringCaller(){return quote(\"hello\");} };",
            "int",
            "constchar*",
        ),
        (
            "csharp",
            "calls.cs",
            "class Example { int Quote(int value){return 11;} int Quote(string value){return 21;} int intCaller(){return Quote(7);} int stringCaller(){return Quote(\"hello\");} }",
            "int",
            "string",
        ),
        (
            "groovy",
            "calls.groovy",
            "class Example {\nint quote(int value){return 11}\nint quote(String value){return 21}\nint intCaller(){return quote(7)}\nint stringCaller(){return quote(\"hello\")}\n}",
            "int",
            "String",
        ),
        (
            "java",
            "Calls.java",
            "class Example { int quote(int value){return 11;} int quote(String value){return 21;} int intCaller(){return quote(7);} int stringCaller(){return quote(\"hello\");} }",
            "int",
            "String",
        ),
        (
            "kotlin",
            "calls.kt",
            "class Example {\nfun quote(value: Int): Int { return 11 }\nfun quote(value: String): Int { return 21 }\nfun intCaller(): Int { return quote(7) }\nfun stringCaller(): Int { return quote(\"hello\") }\n}",
            "Int",
            "String",
        ),
        (
            "swift",
            "calls.swift",
            "class Example {\nfunc quote(_ value: Int) -> Int { return 11 }\nfunc quote(_ value: String) -> Int { return 21 }\nfunc intCaller() -> Int { return quote(7) }\nfunc stringCaller() -> Int { return quote(\"hello\") }\n}",
            "_:Int",
            "_:String",
        ),
        (
            "scala",
            "calls.scala",
            "class Example {\ndef quote(value: Int): Int = { return 11 }\ndef quote(value: String): Int = { return 21 }\ndef intCaller(): Int = quote(7)\ndef stringCaller(): Int = quote(\"hello\")\n}",
            "Int",
            "String",
        ),
    ];
    for (language, file, source, int, string) in examples {
        let (nodes, edges) = graph(file, source);
        for (caller, parameter) in [("intCaller", int), ("stringCaller", string)] {
            let from = nodes
                .iter()
                .find(|n| n.name == caller)
                .unwrap_or_else(|| panic!("{language}: missing caller {caller}"));
            let expected = nodes
                .iter()
                .find(|n| {
                    n.node_type == NodeType::Function
                        && n.identity_discriminator() == Some(&format!("({parameter})"))
                })
                .unwrap_or_else(|| panic!("{language}: missing overload {parameter}"));
            let calls: Vec<_> = edges
                .iter()
                .filter(|edge| {
                    edge.from == from.id && edge.edge_type == rgctl_graph::schema::EdgeType::Calls
                })
                .collect();
            assert_eq!(
                calls.len(),
                1,
                "{language}: missing or extra calls from {caller}: {calls:?}"
            );
            assert_eq!(
                calls[0].to, expected.id,
                "{language}: caller bound the wrong overload"
            );
        }
    }
}
#[test]
fn rust_trait_implementations_override_only_their_own_trait() {
    let source = std::fs::read_to_string(root().join("rust/example.rs")).unwrap();
    let (nodes, edges) = graph("example.rs", &source);
    let mut backend = MemoryBackend::new();
    backend.insert_nodes_batch(nodes.clone()).unwrap();
    backend.insert_edges_batch(edges).unwrap();
    let mut index = MroIndex::build(
        InheritanceGraph::from_backend(&backend).unwrap(),
        MroStrategy::RustInherentOverTrait,
    )
    .unwrap();
    index.index_methods_from_backend(&backend).unwrap();
    let overrides = index.overrides_edges();
    for name in ["One", "Two"] {
        let implementation = nodes
            .iter()
            .find(|n| n.identity_discriminator() == Some(&format!("trait:{name}")))
            .unwrap();
        let declared = nodes
            .iter()
            .find(|n| n.qualified_name.as_deref() == Some(&format!("{name}::quote")))
            .unwrap();
        assert!(
            overrides
                .iter()
                .any(|edge| edge.from == implementation.id && edge.to == declared.id)
        );
        assert!(
            !overrides
                .iter()
                .any(|edge| edge.from == implementation.id && edge.to != declared.id)
        );
    }
}

#[test]
fn generic_arity_is_identity_and_type_parameter_spelling_is_not() {
    for (file, source) in [
        (
            "generic.cs",
            "class Example { T quote<T>() {return default(T);} T quote<T,U>() {return default(T);} }",
        ),
        (
            "generic.cpp",
            "template<class T> int quote(){return 11;} template<class T,class U> int quote(){return 21;}",
        ),
    ] {
        let before = function_keys(&graph(file, source).0);
        assert_eq!(
            before.len(),
            2,
            "{file}: generic arities collapsed: {before:?}"
        );
        let after = function_keys(&graph(file, &source.replace("T", "Renamed")).0);
        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            after.keys().collect::<Vec<_>>(),
            "{file}: type parameter spelling changed identity"
        );
    }
}

#[test]
fn cpp_function_pointer_parameter_names_are_not_part_of_identity() {
    let source = "int quote(void (*callback)(int item)){return 11;} int quote(void (*callback)(double item)){return 21;}";
    let before = function_keys(&graph("pointers.cpp", source).0);
    assert_eq!(before.len(), 2);
    let changed = function_keys(
        &graph(
            "pointers.cpp",
            &source
                .replace("callback", "renamed")
                .replace("item", "another"),
        )
        .0,
    );
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        changed.keys().collect::<Vec<_>>()
    );
}

#[test]
fn receiver_qualifiers_labels_modifiers_and_sql_schemas_distinguish_callables() {
    for (file, source) in [
        (
            "qualifiers.cpp",
            "class Example { int quote(int value){return 11;} int quote(int value) const {return 21;} };",
        ),
        (
            "modifiers.cs",
            "class Example { int quote(int value){return 11;} int quote(ref int value){return 21;} }",
        ),
        (
            "labels.swift",
            "func quote(left value: Int) -> Int {return 11}\nfunc quote(right value: Int) -> Int {return 21}\n",
        ),
        (
            "receivers.kt",
            "fun Int.quote(): Int { return 11 }\nfun String.quote(): Int { return 21 }\n",
        ),
        (
            "schemas.sql",
            "CREATE FUNCTION first.quote(value INTEGER) RETURNS INTEGER AS $$ BEGIN RETURN 11; END; $$ LANGUAGE plpgsql;\nCREATE FUNCTION second.quote(value INTEGER) RETURNS INTEGER AS $$ BEGIN RETURN 21; END; $$ LANGUAGE plpgsql;\n",
        ),
    ] {
        let functions = function_keys(&graph(file, source).0);
        assert_eq!(
            functions.len(),
            2,
            "{file}: dispatch identities collapsed: {functions:?}"
        );
    }
}
#[test]
fn dynamic_redefinitions_keep_both_bodies_and_bind_calls_to_the_active_definition() {
    for (file, source) in [
        (
            "redefined.py",
            "def quote(value):\n    return 11\ndef quote(value):\n    return 21\ndef caller(value):\n    return quote(value)\n",
        ),
        (
            "redefined.js",
            "function quote(value){return 11;}\nfunction quote(value){return 21;}\nfunction caller(value){return quote(value);}\n",
        ),
        (
            "redefined.rb",
            "def quote(value)\nreturn 11\nend\ndef quote(value)\nreturn 21\nend\ndef caller(value)\nquote(value)\nend\n",
        ),
    ] {
        let (nodes, edges) = graph(file, source);
        let active = nodes
            .iter()
            .find(|n| n.identity_discriminator() == Some("definition:1"))
            .unwrap();
        let caller = nodes.iter().find(|n| n.name == "caller").unwrap();
        let calls: Vec<_> = edges
            .iter()
            .filter(|e| e.from == caller.id && e.edge_type == rgctl_graph::schema::EdgeType::Calls)
            .collect();
        assert_eq!(
            function_keys(&nodes).len(),
            3,
            "{file}: definition discarded"
        );
        assert_eq!(calls.len(), 1, "{file}: active binding not unique");
        assert_eq!(
            calls[0].to, active.id,
            "{file}: call selected the superseded definition"
        );
    }
}

#[test]
fn discover_rebuilds_stale_semantics_instead_of_reusing_collapsed_snapshots() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path();
    std::fs::write(
        repo.join("Example.java"),
        "class Example { int quote(int value){return 11;} int quote(String value){return 21;} }",
    )
    .unwrap();
    let discover = |extra: &[&str]| {
        let output = std::process::Command::new(rgctl_test_suite::rgctl_bin())
            .current_dir(repo)
            .args(["discover", "."])
            .args(extra)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "discover failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let snapshot = rgctl_graph::snapshot::MmappedGraphSnapshot::default_path(repo);
    let stamp = repo.join(".rgctl/extraction_semantics.json");
    discover(&[]);
    assert!(rgctl_extraction::callable_resolution::semantics_current(
        repo
    ));
    for incremental in [false, true] {
        // Simulate an older extractor's collapsed snapshot, while source hashes stay unchanged.
        let mut loaded = rgctl_graph::CodeGraph::open_snapshot(&snapshot)
            .unwrap()
            .snapshot()
            .unwrap();
        let victim = loaded
            .nodes
            .iter()
            .find(|n| n.node_type == NodeType::Function)
            .unwrap()
            .id;
        loaded.nodes.retain(|n| n.id != victim);
        loaded.edges.retain(|e| e.from != victim && e.to != victim);
        rgctl_graph::write_columnar_from_nodes_edges(loaded.nodes, loaded.edges, &snapshot)
            .unwrap();
        if incremental {
            std::fs::write(&stamp, "{\"version\":0}").unwrap();
            discover(&["--files", "Example.java"]);
        } else {
            std::fs::remove_file(&stamp).unwrap();
            discover(&[]);
        }
        assert!(rgctl_extraction::callable_resolution::semantics_current(
            repo
        ));
        let loaded = rgctl_graph::CodeGraph::open_snapshot(&snapshot)
            .unwrap()
            .snapshot()
            .unwrap();
        assert_eq!(
            function_keys(&loaded.nodes).len(),
            2,
            "stale snapshot reused"
        );
        assert!(repo.join(".rgctl/callable_resolution.json").is_file());
    }
}

#[test]
fn unresolved_call_evidence_is_bounded_and_replaced_after_recovery() {
    let extractor = Extractor::new(Arc::new(rgctl_languages::default_registry()));
    let directory = tempfile::tempdir().unwrap();
    let calls = "quote(unknown());".repeat(1030);
    for body in [calls.as_str(), "quote(7);"] {
        let source = format!(
            "class Example {{ int quote(int value){{return 11;}} int quote(string value){{return 21;}} void caller(){{{body}}} }}"
        );
        let extraction = extractor
            .extract_file_with_source(Path::new("Example.cs"), source.into_bytes())
            .unwrap();
        let mut builder = GraphBuilder::new();
        extractor
            .populate_graph(&[extraction], &mut builder)
            .unwrap();
        rgctl_extraction::callable_resolution::save(directory.path(), &mut builder).unwrap();
        let report: serde_json::Value = serde_json::from_slice(
            &std::fs::read(directory.path().join(".rgctl/callable_resolution.json")).unwrap(),
        )
        .unwrap();
        if body == calls {
            assert!(report["unresolved_calls"].as_u64().unwrap() > 1024);
            assert_eq!(report["samples"].as_array().unwrap().len(), 1024);
            assert_eq!(report["samples_truncated"], true);
        } else {
            assert_eq!(report["unresolved_calls"], 0);
            assert!(report["samples"].as_array().unwrap().is_empty());
        }
        // Diagnostic persistence alone must not bless a snapshot that wasn't written.
        assert!(!rgctl_extraction::callable_resolution::semantics_current(
            directory.path()
        ));
    }
}

#[test]
fn extraction_never_overrides_a_unique_parent_with_a_different_signature() {
    for (file, source) in [
        (
            "Mismatch.java",
            "class Base { int quote(int value){return 11;} } class Child extends Base { int quote(String value){return 21;} }",
        ),
        (
            "mismatch.cs",
            "class Base { int quote(int value){return 11;} } class Child : Base { int quote(string value){return 21;} }",
        ),
        (
            "mismatch.cpp",
            "class Base { public: int quote(int value){return 11;} }; class Child : public Base { public: int quote(const char* value){return 21;} };",
        ),
    ] {
        let (nodes, edges) = graph(file, source);
        let child = nodes
            .iter()
            .find(|n| {
                n.node_type == NodeType::Function
                    && n.qualified_name
                        .as_deref()
                        .is_some_and(|qn| qn.starts_with("Child.") || qn.starts_with("Child::"))
            })
            .unwrap();
        assert!(
            !edges
                .iter()
                .any(|e| e.from == child.id
                    && e.edge_type == rgctl_graph::schema::EdgeType::Overrides),
            "{file}: wrong-signature override emitted"
        );
    }
}

#[test]
fn inheritance_never_resolves_trait_names_to_methods_inside_their_identity_suffix() {
    let (nodes, edges) = graph(
        "mask.rs",
        "struct Mask;\nimpl std::ops::BitOr for Mask { type Output = Mask; fn bitor(self, other: Mask) -> Mask { self } }\nimpl std::ops::BitOrAssign for Mask { fn bitor_assign(&mut self, other: Mask) {} }\n",
    );
    let implementations: Vec<_> = edges
        .iter()
        .filter(|e| e.edge_type == rgctl_graph::schema::EdgeType::Implements)
        .collect();
    assert_eq!(implementations.len(), 2);
    for edge in implementations {
        let target = nodes.iter().find(|n| n.id == edge.to).unwrap();
        assert_eq!(
            target.node_type,
            NodeType::Interface,
            "trait identity suffix resolved to a function"
        );
        assert!(matches!(target.name.as_str(), "BitOr" | "BitOrAssign"));
    }
}

#[test]
fn every_tier1_language_has_a_checked_field_span_contract() {
    let root = rgctl_test_suite::repo_root()
        .as_path()
        .join("tests/fixtures/tier1_field_spans");
    let inventory: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(root.join("inventory.json")).unwrap()).unwrap();
    let actual: BTreeSet<_> = inventory
        .iter()
        .map(|v| v["language"].as_str().unwrap())
        .collect();
    let expected: BTreeSet<_> = rgctl_ast_coverage::bundled_specs()
        .iter()
        .map(|v| v.id)
        .collect();
    assert_eq!(actual, expected);
    let mut failures = Vec::new();
    for case in inventory {
        let language = case["language"].as_str().unwrap();
        let names = case["fields"].as_array().unwrap();
        assert!(!case["applicability"].as_str().unwrap().is_empty());
        let source = std::fs::read_to_string(root.join(case["file"].as_str().unwrap())).unwrap();
        if names.is_empty() {
            continue;
        }
        let result = std::panic::catch_unwind(|| {
            let file = case["file"].as_str().unwrap();
            let (nodes, edges) = graph_with_members(file, &source, true);
            let fields: Vec<_> = nodes
                .iter()
                .filter(|n| {
                    n.node_type == NodeType::Variable
                        && names
                            .iter()
                            .any(|name| name.as_str() == Some(n.name.as_str()))
                })
                .cloned()
                .collect();
            for name in names {
                assert!(
                    fields
                        .iter()
                        .any(|n| Some(n.name.as_str()) == name.as_str()),
                    "{language}: missing field {name}; nodes={nodes:?}"
                );
            }
            let dir = tempfile::tempdir().unwrap();
            let base_path = dir.path().join("base.bin");
            rgctl_graph::write_columnar_from_nodes_edges(nodes, edges, &base_path).unwrap();
            let base = rgctl_graph::SnapshotNodeStore::open(&base_path).unwrap();
            for field in &fields {
                let (decl, name) = base.columnar().unwrap().node_byte_span(field.id).unwrap();
                let (start, end) =
                    name.unwrap_or_else(|| panic!("{language}: missing name span for {field:?}"));
                let (decl_start, decl_end) = decl.expect("field declaration");
                assert!(decl_start <= start && end <= decl_end);
                assert_eq!(
                    &source[start as usize..end as usize],
                    field.name.as_str(),
                    "{language}"
                );
            }
            let shifted = format!("\n\n{source}");
            let (nodes, edges) = graph_with_members(file, &shifted, true);
            let head_path = dir.path().join("head.bin");
            rgctl_graph::write_columnar_from_nodes_edges(nodes, edges, &head_path).unwrap();
            let head = rgctl_graph::SnapshotNodeStore::open(&head_path).unwrap();
            for field in &fields {
                let (_, span) = head.columnar().unwrap().node_byte_span(field.id).unwrap();
                let (start, end) = span.expect("shifted field span");
                assert_eq!(
                    &shifted[start as usize..end as usize],
                    field.name.as_str(),
                    "{language}"
                );
            }
            let mut sink = rgctl_graph::VecDiffSink::default();
            let stats = rgctl_graph::diff_snapshots(&base, &head, &mut sink).unwrap();
            assert_eq!(
                stats.nodes_added + stats.nodes_removed,
                0,
                "{language}: unstable field identity"
            );
            assert_eq!(
                stats.edges_added + stats.edges_removed,
                0,
                "{language}: unstable relationships"
            );
            assert!(
                sink.nodes
                    .iter()
                    .filter(|v| v.kind == rgctl_graph::NodeDeltaKind::Changed)
                    .all(|v| matches!(
                        v.head.as_ref().unwrap().node_type,
                        NodeType::File | NodeType::Module
                    )),
                "{language}: location-only edits changed semantic nodes {sink:?}"
            );
        });
        if result.is_err() {
            failures.push(language.to_owned());
        }
    }
    assert!(
        failures.is_empty(),
        "field-span contract failures: {failures:?}"
    );
}

#[test]
fn materializing_fields_never_replaces_same_named_callables() {
    for (file, source) in [
        ("Box.java", "@lombok.Getter class Box { boolean isActive; }"),
        ("box.py", "class Box:\n    value = lambda: 1\n"),
        (
            "box.rb",
            "class Box\n attr_reader :value\n def self.value; 1; end\nend\n",
        ),
        ("box.js", "class Box { value = 1; value() { return 2; } }"),
    ] {
        let baseline = graph(file, source).0;
        let with_fields = graph_with_members(file, source, true).0;
        let expected = function_keys(&baseline);
        let actual = function_keys(&with_fields);
        assert!(!expected.is_empty(), "missing reproducer callable: {file}");
        assert_eq!(
            expected, actual,
            "{file}: field materialization replaced a callable; nodes={with_fields:?}"
        );
    }
}

#[test]
fn fields_only_discovery_upgrades_warm_snapshots_and_survives_incremental_updates() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    std::fs::write(
        repo.join("Box.java"),
        "@lombok.Getter class Box { boolean isActive; }\n",
    )
    .unwrap();
    std::fs::write(repo.join("Other.java"), "class Other { int count; }\n").unwrap();
    let run = |args: &[&str]| {
        let output = std::process::Command::new(rgctl_test_suite::rgctl_bin())
            .current_dir(repo)
            .args(["-f", "json"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let snapshot = || {
        rgctl_graph::CodeGraph::open_snapshot(&repo.join(".rgctl/graph.snapshot.bin"))
            .unwrap()
            .snapshot()
            .unwrap()
    };
    run(&["discover", "."]);
    let before = function_keys(&snapshot().nodes);
    assert!(!before.is_empty());
    assert!(!snapshot().nodes.iter().any(|n| n.has_label("field")));
    // An explicit --files request must upgrade the entire field-less snapshot.
    run(&["discover", ".", "--with-fields", "--files", "Box.java"]);
    let nodes = snapshot().nodes;
    assert_eq!(function_keys(&nodes), before);
    for name in ["isActive", "count"] {
        assert!(
            nodes.iter().any(|n| n.has_label("field") && n.name == name),
            "missing {name}"
        );
    }
    assert!(!rgctl_analysis::CfgPdgArchive::default_path(repo).exists());
    run(&["discover", ".", "--with-fields"]);
    assert_eq!(function_keys(&snapshot().nodes), before);
    // A subsequent plain discover can reuse the richer snapshot without erasing its mode.
    run(&["discover", "."]);
    assert!(repo.join(".rgctl/materialized_fields.digest").is_file());
    std::fs::write(
        repo.join("Box.java"),
        "@lombok.Getter class Box { boolean isActive; int added; }\n",
    )
    .unwrap();
    run(&["discover", ".", "--files", "Box.java"]);
    let nodes = snapshot().nodes;
    for name in ["isActive", "added", "count"] {
        assert!(
            nodes.iter().any(|n| n.has_label("field") && n.name == name),
            "incremental update lost {name}"
        );
    }
    assert!(
        nodes
            .iter()
            .any(|n| n.node_type == NodeType::Function && n.name == "isActive")
    );
    assert!(!rgctl_analysis::CfgPdgArchive::default_path(repo).exists());
}

#[test]
fn bound_method_field_keeps_call_edges_on_the_callable() {
    let source = "class Box { constructor(){ this.value = this.value.bind(this); } value(){return 1;} run(){this.value();} }";
    let (nodes, edges) = graph_with_members("box.js", source, true);
    let method = nodes
        .iter()
        .find(|n| n.node_type == NodeType::Function && n.name == "value")
        .unwrap();
    let field = nodes
        .iter()
        .find(|n| n.node_type == NodeType::Variable && n.name == "value")
        .unwrap();
    let caller = nodes
        .iter()
        .find(|n| n.node_type == NodeType::Function && n.name == "run")
        .unwrap();
    assert_ne!(method.id, field.id);
    assert!(
        edges
            .iter()
            .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Calls
                && e.from == caller.id
                && e.to == method.id)
    );
    assert!(
        !edges
            .iter()
            .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Calls && e.to == field.id)
    );
}

#[test]
fn incremental_bound_method_calls_never_target_fields() {
    let dir = tempfile::tempdir().unwrap();
    let source = "class Box { constructor(){ this.value = this.value.bind(this); } value(){return 1;} run(){this.value();} }";
    let file = dir.path().join("box.js");
    std::fs::write(&file, source).unwrap();
    for args in [
        vec!["discover", ".", "--with-fields"],
        vec!["discover", ".", "--files", "box.js"],
    ] {
        let output = std::process::Command::new(rgctl_test_suite::rgctl_bin())
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let graph =
            rgctl_graph::CodeGraph::open_snapshot(&dir.path().join(".rgctl/graph.snapshot.bin"))
                .unwrap()
                .snapshot()
                .unwrap();
        let method = graph
            .nodes
            .iter()
            .find(|n| n.node_type == NodeType::Function && n.name == "value")
            .unwrap();
        let field = graph
            .nodes
            .iter()
            .find(|n| n.node_type == NodeType::Variable && n.name == "value")
            .unwrap();
        let caller = graph
            .nodes
            .iter()
            .find(|n| n.node_type == NodeType::Function && n.name == "run")
            .unwrap();
        assert!(
            graph
                .edges
                .iter()
                .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Calls
                    && e.from == caller.id
                    && e.to == method.id)
        );
        assert!(
            !graph
                .edges
                .iter()
                .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Calls && e.to == field.id)
        );
        std::fs::write(&file, source.replace("return 1", "return 2")).unwrap();
    }
}

#[test]
fn declaration_helpers_isolate_groovy_methods_and_go_interface_members() {
    for (file, source, needle, changed, first) in [
        (
            "Box.groovy",
            "class Box { int first(int n) { return 1; } int second(String s) { return 2; } }",
            "return 2",
            "return 3",
            "first",
        ),
        (
            "box.go",
            "package demo\ntype Box interface { First(n int) int; Second(s string) string }",
            "Second(s string)",
            "Second(s []byte)",
            "First",
        ),
    ] {
        let (nodes, _) = graph(file, source);
        let before = nodes
            .iter()
            .find(|n| n.node_type == NodeType::Function && n.name == first)
            .unwrap();
        let (updated, _) = graph(file, &source.replace(needle, changed));
        let after = updated
            .iter()
            .find(|n| n.node_type == NodeType::Function && n.name == first)
            .unwrap();
        assert_eq!(
            before.id, after.id,
            "{file}: unrelated member changed identity"
        );
        assert_eq!(
            before.code_hash, after.code_hash,
            "{file}: unrelated member changed body hash"
        );
        let peer = nodes
            .iter()
            .find(|n| n.node_type == NodeType::Function && n.name != first)
            .unwrap();
        assert_ne!(
            before.code_hash, peer.code_hash,
            "{file}: declarations share enclosing body"
        );
    }
}

#[test]
fn lexical_and_inherited_calls_keep_argument_evidence_without_wrong_fallbacks() {
    for (file, source, caller, callee) in [
        (
            "box.rs",
            "fn helper(n: i32) {} mod m { use super::helper; fn caller() { helper(7); } }",
            "caller",
            "helper",
        ),
        (
            "box.cpp",
            "void helper(int n) {} namespace demo { void caller() { helper(7); } }",
            "caller",
            "helper",
        ),
        (
            "Box.java",
            "class Base { void helper(int n) {} void helper(String s) {} } class Child extends Base { void caller() { helper(7); } }",
            "caller",
            "helper",
        ),
    ] {
        let (nodes, edges) = graph(file, source);
        let from = nodes
            .iter()
            .find(|n| n.node_type == NodeType::Function && n.name == caller)
            .unwrap();
        let targets: Vec<_> = nodes
            .iter()
            .filter(|n| {
                n.node_type == NodeType::Function
                    && n.name == callee
                    && n.identity_discriminator().is_none_or(|i| i == "(int)")
            })
            .collect();
        assert_eq!(targets.len(), 1, "{file}: {nodes:?}");
        assert!(
            edges
                .iter()
                .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Calls
                    && e.from == from.id
                    && e.to == targets[0].id),
            "{file}: missing intended call: {edges:?}"
        );
    }
    // An explicitly qualified missing receiver must never bind a free helper.
    let (nodes, edges) = graph(
        "Box.java",
        "class Helpers { static void helper(int n) {} } class Other {} class Child { void caller(Other other) { other.helper(7); } }",
    );
    let caller = nodes
        .iter()
        .find(|n| n.node_type == NodeType::Function && n.name == "caller")
        .unwrap();
    let helper = nodes
        .iter()
        .find(|n| n.node_type == NodeType::Function && n.name == "helper")
        .unwrap();
    assert!(
        !edges
            .iter()
            .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Calls
                && e.from == caller.id
                && e.to == helper.id)
    );
}

#[test]
fn incremental_cross_file_inheritance_keeps_calls_and_never_resurrects_mismatches() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Base.java"),
        "class Base { int helper; void helper(int n) {} }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("I.java"),
        "interface I { void helper(int n); }\n",
    )
    .unwrap();
    let child = dir.path().join("Child.java");
    let source = "class Child extends Base implements I { void caller() { helper(7); } }\n";
    std::fs::write(&child, source).unwrap();
    for (index, args) in [
        vec!["discover", ".", "--with-fields"],
        vec!["discover", ".", "--files", "Child.java"],
        vec!["discover", ".", "--files", "Child.java"],
    ]
    .iter()
    .enumerate()
    {
        let output = std::process::Command::new(rgctl_test_suite::rgctl_bin())
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let graph =
            rgctl_graph::CodeGraph::open_snapshot(&dir.path().join(".rgctl/graph.snapshot.bin"))
                .unwrap()
                .snapshot()
                .unwrap();
        let from = graph
            .nodes
            .iter()
            .find(|n| n.node_type == NodeType::Function && n.name == "caller")
            .unwrap();
        let target = graph
            .nodes
            .iter()
            .find(|n| {
                n.node_type == NodeType::Function
                    && n.qualified_name.as_deref() == Some("Base.helper")
            })
            .unwrap();
        assert_eq!(
            graph
                .edges
                .iter()
                .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Calls
                    && e.from == from.id
                    && e.to == target.id),
            index < 2,
            "cross-file call state mismatch at step {index}"
        );
        assert!(!graph.edges.iter().any(|e| {
            e.edge_type == rgctl_graph::schema::EdgeType::Calls
                && graph
                    .nodes
                    .iter()
                    .any(|n| n.id == e.to && n.has_label("field"))
        }));
        std::fs::write(
            &child,
            source.replace(
                "helper(7)",
                if index == 0 {
                    "helper(8)"
                } else {
                    "helper(\"wrong\")"
                },
            ),
        )
        .unwrap();
    }
}

#[test]
fn java_inherited_overload_remains_callable_when_child_declares_another_signature() {
    let (nodes, edges) = graph(
        "Own.java",
        "class Base { void helper(String value) {} } class Child extends Base { void helper(int n) {} void caller() { helper(\"hello\"); } }",
    );
    let caller = nodes
        .iter()
        .find(|n| n.node_type == NodeType::Function && n.name == "caller")
        .unwrap();
    let inherited = nodes
        .iter()
        .find(|n| {
            n.node_type == NodeType::Function && n.qualified_name.as_deref() == Some("Base.helper")
        })
        .unwrap();
    assert!(
        edges
            .iter()
            .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Calls
                && e.from == caller.id
                && e.to == inherited.id)
    );
}

#[test]
fn incremental_module_imports_keep_unique_suffix_call_targets() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.hpp"),
        "namespace a { inline void helper(int n) {} }\n",
    )
    .unwrap();
    let source =
        "#include \"a.hpp\"\nnamespace b { using a::helper; void caller() { helper(7); } }\n";
    std::fs::write(dir.path().join("b.cpp"), source).unwrap();
    for args in [
        vec!["discover", "."],
        vec!["discover", ".", "--files", "b.cpp"],
    ] {
        let output = std::process::Command::new(rgctl_test_suite::rgctl_bin())
            .current_dir(dir.path())
            .args(&args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let graph =
            rgctl_graph::CodeGraph::open_snapshot(&dir.path().join(".rgctl/graph.snapshot.bin"))
                .unwrap()
                .snapshot()
                .unwrap();
        let caller = graph
            .nodes
            .iter()
            .find(|n| n.node_type == NodeType::Function && n.name == "caller")
            .unwrap();
        let helper = graph
            .nodes
            .iter()
            .find(|n| n.node_type == NodeType::Function && n.name == "helper")
            .unwrap();
        assert!(
            graph
                .edges
                .iter()
                .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Calls
                    && e.from == caller.id
                    && e.to == helper.id),
            "missing call in {args:?}"
        );
        std::fs::write(
            dir.path().join("b.cpp"),
            source.replace("helper(7)", "helper(8)"),
        )
        .unwrap();
    }
}

#[test]
fn inferred_call_owners_never_fall_back_to_unrelated_type_members() {
    let extractor = Extractor::new(Arc::new(rgctl_languages::default_registry()));
    let files = [
        ("Other.java", "class Other { void helper(int n) {} }"),
        ("Child.java", "class Child { void caller() { helper(7); } }"),
    ];
    let extractions: Vec<_> = files
        .iter()
        .map(|(file, source)| {
            extractor
                .extract_file_with_source(Path::new(file), source.as_bytes().to_vec())
                .unwrap()
        })
        .collect();
    let mut builder = GraphBuilder::new();
    extractor
        .populate_graph(&extractions, &mut builder)
        .unwrap();
    let (nodes, edges) = builder.into_graph();
    let caller = nodes
        .iter()
        .find(|n| n.node_type == NodeType::Function && n.name == "caller")
        .unwrap();
    let unrelated = nodes
        .iter()
        .find(|n| n.node_type == NodeType::Function && n.name == "helper")
        .unwrap();
    assert!(
        !edges
            .iter()
            .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Calls
                && e.from == caller.id
                && e.to == unrelated.id)
    );
}
