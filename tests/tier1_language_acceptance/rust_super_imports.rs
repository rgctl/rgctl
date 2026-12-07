//! Parent imports must preserve binding identity and resolve only proven declarations.
use super::*;

/// Reproduce standalone extraction: relative paths and no configured repository root.
fn standalone(files: &[(&str, &str)]) -> AcceptanceGraph {
    let extractor = Extractor::new(Arc::clone(acceptance_registry()));
    let extractions: Vec<_> = files
        .iter()
        .map(|(file, source)| {
            let path = Path::new(file);
            let plugin = acceptance_registry().get_plugin_for_file(path).unwrap();
            let tree = rgctl_plugin_helpers::parse_source(
                source.as_bytes(),
                path,
                plugin.grammar().unwrap(),
            )
            .unwrap();
            assert!(!tree.root_node().has_error(), "invalid syntax: {file}");
            extractor
                .extract_file_with_source(path, source.as_bytes().to_vec())
                .unwrap()
        })
        .collect();
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    extractor
        .populate_graph(&extractions, &mut builder)
        .unwrap();
    let (nodes, edges) = builder.into_graph();
    AcceptanceGraph {
        nodes,
        edges,
        extractions,
    }
}

/// Every function is a distinct source declaration; unresolved calls add no stubs.
fn inventory(built: &AcceptanceGraph, files: &[(&str, &str)], imports: usize) {
    let expected: BTreeSet<_> = files
        .iter()
        .flat_map(|(file, source)| {
            source
                .match_indices("fn ")
                .map(move |(start, _)| ((*file).to_owned(), start as u32))
        })
        .collect();
    let functions: Vec<_> = built
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Function)
        .collect();
    let actual: BTreeSet<_> = functions
        .iter()
        .map(|node| {
            (
                node.file_path
                    .as_deref()
                    .expect("no function placeholders")
                    .to_owned(),
                node.start_byte.expect("source function start"),
            )
        })
        .collect();
    assert_eq!(actual, expected, "exact source function inventory");
    assert_eq!(functions.len(), expected.len(), "no duplicate declarations");
    assert_eq!(
        built
            .nodes
            .iter()
            .filter(|n| n.node_type == NodeType::Import)
            .count(),
        imports,
        "exact source binding inventory"
    );
    let constructors: Vec<_> = built
        .edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Instantiates)
        .collect();
    assert!(
        constructors.is_empty(),
        "these fixtures call functions, not constructors: {constructors:?}"
    );
    let declarations = files
        .iter()
        .map(|(_, source)| source.matches("mod ").count() + source.matches("struct ").count())
        .sum::<usize>();
    assert_eq!(
        built.nodes.len(),
        files.len() + expected.len() + imports + declarations,
        "exact node inventory, with no extra declarations or placeholders: {:#?}",
        built
            .nodes
            .iter()
            .map(|n| (n.node_type, n.name.as_str(), n.file_path.as_deref()))
            .collect::<Vec<_>>()
    );
}

fn binding<'a>(
    built: &'a AcceptanceGraph,
    file: &str,
    source: &str,
    leaf: &str,
    alias: &str,
    original: &str,
    caller: &str,
    invocation: &str,
) -> &'a Node {
    let imported = source_import(&built.nodes, file, source, leaf);
    let caller = function(&built.nodes, file, caller);
    assert_import_binding_use(&built.edges, caller, imported);
    assert_import_binding_search(&built.nodes, &built.edges, imported, alias, original);
    let facts = call_facts_at(built, file, source.find(invocation).unwrap());
    assert_eq!(facts.len(), 1, "one original native call per source site");
    assert!(!facts[0].indirect_call);
    let import_call = facts[0].import_call.as_ref().expect("native import call");
    assert_eq!(import_call.local.as_ref(), alias);
    let extraction = built
        .extractions
        .iter()
        .find(|e| e.path == Path::new(file))
        .unwrap();
    let symbols: Vec<_> = extraction
        .symbols
        .iter()
        .filter(|s| s.start_byte == Some(import_call.binding_start))
        .collect();
    assert_eq!(symbols.len(), 1, "exact native binding identity");
    let native = symbols[0].import_binding.as_ref().unwrap();
    assert_eq!(native.target.as_ref(), original);
    imported
}

#[test]
fn standalone_super_import_resolves_root_declaration() {
    let source = "fn helper(n: i32) {} mod m { use super::helper; fn caller() { helper(7); } }";
    let files = [("box.rs", source)];
    let built = standalone(&files);
    binding(
        &built,
        "box.rs",
        source,
        "super::helper",
        "helper",
        "super::helper",
        "caller",
        "helper(7)",
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        function(&built.nodes, "box.rs", "caller"),
        &[function(&built.nodes, "box.rs", "helper")],
    );
    inventory(&built, &files, 1);
}

#[test]
fn standalone_grouped_parent_aliases_reject_all_same_named_decoys() {
    let source = r#"fn helper(_: i32) {}
fn other(_: i32) {}
fn container() { fn helper(_: i32) {} }
struct Worker;
impl Worker { fn helper(_: i32) {} }
mod unrelated { fn helper(_: i32) {} }
mod m {
    use super::{helper as selected, other as alternate};
    fn caller() { selected(7); }
    fn other_caller() { alternate(8); }
}"#;
    let files = [
        ("box.rs", source),
        ("decoy.rs", "fn helper(_: i32) {} fn other(_: i32) {}"),
    ];
    let built = standalone(&files);
    let selected = binding(
        &built,
        "box.rs",
        source,
        "helper as selected",
        "selected",
        "super::helper",
        "caller",
        "selected(7)",
    );
    let alternate = binding(
        &built,
        "box.rs",
        source,
        "other as alternate",
        "alternate",
        "super::other",
        "other_caller",
        "alternate(8)",
    );
    assert_ne!(selected.id, alternate.id);
    for (caller, marker) in [
        ("caller", "fn helper(_: i32) {}"),
        ("other_caller", "fn other(_: i32) {}"),
    ] {
        let root_start = source.find(marker).unwrap() as u32;
        let root: Vec<_> = built
            .nodes
            .iter()
            .filter(|n| {
                n.node_type == NodeType::Function
                    && n.file_path.as_deref() == Some("box.rs")
                    && n.start_byte == Some(root_start)
            })
            .collect();
        assert_eq!(root.len(), 1);
        exact_calls(
            &built.nodes,
            &built.edges,
            function(&built.nodes, "box.rs", caller),
            &[root[0]],
        );
    }
    inventory(&built, &files, 2);
}

#[test]
fn standalone_one_super_step_selects_inline_parent() {
    ancestor(
        "super::helper as selected",
        "super::helper",
        "fn helper(_: i32) { let parent = 1; }",
    );
}

#[test]
fn standalone_two_super_steps_select_file_root() {
    ancestor(
        "super::super::helper as selected",
        "super::super::helper",
        "fn helper(_: i32) { let root = 1; }",
    );
}

fn ancestor(import: &str, original: &str, expected: &str) {
    let source = format!("fn helper(_: i32) {{ let root = 1; }}\nmod outer {{ fn helper(_: i32) {{ let parent = 1; }} mod inner {{ use {import}; fn caller() {{ selected(7); }} }} }}");
    let files = [
        ("box.rs", source.as_str()),
        ("other.rs", "fn helper(_: i32) {}"),
    ];
    let built = standalone(&files);
    binding(
        &built,
        "box.rs",
        &source,
        import,
        "selected",
        original,
        "caller",
        "selected(7)",
    );
    let target = inheritance_declaration(&built.nodes, "box.rs", &source, expected, "fn helper");
    exact_calls(
        &built.nodes,
        &built.edges,
        function(&built.nodes, "box.rs", "caller"),
        &[target],
    );
    inventory(&built, &files, 1);
}

#[test]
fn invalid_top_level_parent_preserves_binding_without_guessing_calls() {
    // This parses as Rust, but rustc rejects parent traversal above the crate root.
    unresolved(
        "box.rs",
        "fn helper(_: i32) {} use super::helper as selected; fn caller() { selected(7); }",
        "super::helper as selected",
        "super::helper",
    );
}

#[test]
fn invalid_excessive_parent_preserves_binding_without_guessing_calls() {
    // This parses as Rust, but rustc rejects two parent steps from one inline module.
    unresolved("box.rs", "fn helper(_: i32) {} mod m { use super::super::helper as selected; fn caller() { selected(7); } }", "super::super::helper as selected", "super::super::helper");
}

#[test]
fn out_of_line_parent_import_does_not_bind_current_file_declaration() {
    // Valid as worker.rs in a crate whose parent helper is outside this extraction.
    // A same-named function in worker.rs is not that parent declaration.
    unresolved(
        "worker.rs",
        "fn helper(_: i32) {} use super::helper as selected; fn caller() { selected(7); }",
        "super::helper as selected",
        "super::helper",
    );
}

#[test]
fn unavailable_parent_submodule_does_not_bind_bare_root_helper() {
    // Valid when external is supplied out of line; its declaration is unavailable here.
    unresolved("box.rs", "fn helper(_: i32) {} mod external; mod m { use super::external::helper as selected; fn caller() { selected(7); } }", "super::external::helper as selected", "super::external::helper");
}

fn unresolved(file: &str, source: &str, leaf: &str, original: &str) {
    let files = [(file, source), ("decoy.rs", "fn helper(_: i32) {}")];
    let built = standalone(&files);
    binding(
        &built,
        file,
        source,
        leaf,
        "selected",
        original,
        "caller",
        "selected(7)",
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        function(&built.nodes, file, "caller"),
        &[],
    );
    inventory(&built, &files, 1);
}

#[test]
fn out_of_line_parent_uses_known_parent_declaration_instead_of_local_decoy() {
    let parent = "mod worker; fn helper(_: i32) { let parent = 1; }";
    let worker = "fn helper(_: i32) {} use super::helper as selected; fn caller() { selected(7); }";
    let files = [
        ("src/lib.rs", parent),
        ("src/worker.rs", worker),
        ("another/src/lib.rs", "fn helper(_: i32) {}"),
    ];
    let built = standalone(&files);
    binding(
        &built,
        "src/worker.rs",
        worker,
        "super::helper as selected",
        "selected",
        "super::helper",
        "caller",
        "selected(7)",
    );
    let parent_targets: Vec<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name == "helper"
                && node.file_path.as_deref() == Some("src/lib.rs")
        })
        .collect();
    assert_eq!(parent_targets.len(), 1, "one exact parent declaration");
    exact_calls(
        &built.nodes,
        &built.edges,
        function(&built.nodes, "src/worker.rs", "caller"),
        &[parent_targets[0]],
    );
    inventory(&built, &files, 1);
}

#[test]
fn imported_functions_are_not_constructors_even_when_unaliased() {
    let files = [(
        "box.rs",
        "fn helper(_: i32) {} mod m { use super::helper; fn caller() { helper(7); } }",
    )];
    let built = standalone(&files);
    let native: Vec<_> = built.extractions[0]
        .relations
        .iter()
        .filter(|r| r.relation_type == rgctl_plugin_api::RelationType::Instantiates)
        .collect();
    assert!(
        native.is_empty(),
        "a proven imported function invocation is not a constructor: {native:?}"
    );
    inventory(&built, &files, 1);
}

#[test]
fn imported_struct_constructor_retains_declaration_instantiation() {
    constructor("Selected(7)", "Widget", NodeType::Struct);
}

#[test]
fn imported_enum_constructor_retains_declaration_instantiation() {
    constructor("Pick::Item(8)", "Choice", NodeType::Enum);
}

fn constructor(invocation: &str, name: &str, kind: NodeType) {
    let source = "struct Widget(i32); enum Choice { Item(i32) } mod m { use super::{Widget as Selected, Choice as Pick}; fn caller() { let _ = Selected(7); let _ = Pick::Item(8); } }";
    let built = standalone(&[("box.rs", source)]);
    let extraction = &built.extractions[0];
    let start = source.find(invocation).unwrap();
    let facts: Vec<_> = extraction
        .relations
        .iter()
        .filter(|r| {
            r.relation_type == rgctl_plugin_api::RelationType::Instantiates
                && native_call_span(extraction, r).is_some_and(|(at, _)| at == start)
        })
        .collect();
    assert_eq!(
        facts.len(),
        1,
        "real imported constructor must retain native instantiation: {invocation}"
    );
    let target: Vec<_> = built
        .nodes
        .iter()
        .filter(|n| {
            n.node_type == kind && n.name == name && n.file_path.as_deref() == Some("box.rs")
        })
        .collect();
    assert_eq!(target.len(), 1, "one actual source type declaration");
    let mut selected = built.extractions.clone();
    for file in &mut selected {
        file.relations.retain(|r| {
            r.relation_type != rgctl_plugin_api::RelationType::Instantiates
                || native_call_span(extraction, r).is_some_and(|(at, _)| at == start)
        });
    }
    let extractor = Extractor::new(Arc::clone(acceptance_registry()));
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    extractor.populate_graph(&selected, &mut builder).unwrap();
    let (_, edges) = builder.into_graph();
    let caller = function(&built.nodes, "box.rs", "caller");
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Instantiates && e.from == caller.id)
        .map(|e| e.to)
        .collect();
    assert_eq!(
        actual,
        BTreeSet::from([target[0].id]),
        "exact constructor type target for {invocation}"
    );
}

#[test]
fn ambiguous_crate_roots_preserve_parent_import_without_guessing() {
    // The same source module can belong to both crate roots; this extraction
    // provides no Cargo/crate-instance identity that would choose between them.
    let source = "use super::helper as selected; fn caller() { selected(7); }";
    let files = [
        ("src/lib.rs", "mod worker; fn helper(_: i32) {}"),
        ("src/main.rs", "mod worker; fn helper(_: i32) {}"),
        ("src/worker.rs", source),
    ];
    let built = standalone(&files);
    binding(
        &built,
        "src/worker.rs",
        source,
        "super::helper as selected",
        "selected",
        "super::helper",
        "caller",
        "selected(7)",
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        function(&built.nodes, "src/worker.rs", "caller"),
        &[],
    );
    inventory(&built, &files, 1);
}
