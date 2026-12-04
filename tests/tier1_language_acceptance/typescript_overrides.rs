//! TypeScript runtime override slots retain independent source overload contracts.
use super::*;
use rgctl_analysis::mro::{InheritanceGraph, MroIndex, MroStrategy};
use rgctl_graph::backend::MemoryBackend;

fn exact_source<'a>(
    built: &'a AcceptanceGraph,
    file: &str,
) -> &'a rgctl_extraction::FileExtraction {
    let exact = Path::new("/repo").join(file);
    let matches: Vec<_> = built
        .extractions
        .iter()
        .filter(|e| e.path == exact)
        .collect();
    assert_eq!(matches.len(), 1, "one exact source file");
    matches[0]
}

fn method<'a>(built: &'a AcceptanceGraph, file: &str, source: &str, declaration: &str) -> &'a Node {
    assert_eq!(
        source.matches(declaration).count(),
        1,
        "unique source declaration"
    );
    let start = source.find(declaration).unwrap() as u32;
    let exact = Path::new("/repo").join(file);
    let native: Vec<_> = exact_source(built, file)
        .symbols
        .iter()
        .filter(|s| {
            s.symbol_type == rgctl_plugin_api::SymbolType::Function && s.start_byte == Some(start)
        })
        .collect();
    assert_eq!(
        native.len(),
        1,
        "one native declaration at {file}:{declaration}"
    );
    let nodes: Vec<_> = built
        .nodes
        .iter()
        .filter(|n| {
            n.node_type == NodeType::Function
                && n.file_path.as_deref() == exact.to_str()
                && n.start_byte == Some(start)
        })
        .collect();
    assert_eq!(
        nodes.len(),
        1,
        "one graph declaration at {file}:{declaration}; nodes={:#?}",
        built.nodes
    );
    assert_eq!(nodes[0].end_byte, native[0].end_byte);
    nodes[0]
}

fn inventory(built: &AcceptanceGraph, expected_methods: usize, expected_types: usize) {
    let functions: Vec<_> = built
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Function)
        .collect();
    assert_eq!(
        functions.len(),
        expected_methods,
        "all source methods/signatures remain distinct"
    );
    assert_eq!(
        functions
            .iter()
            .map(|n| n.id)
            .collect::<BTreeSet<_>>()
            .len(),
        expected_methods
    );
    assert_eq!(
        built
            .nodes
            .iter()
            .filter(|n| matches!(n.node_type, NodeType::Class | NodeType::Interface))
            .count(),
        expected_types
    );
    let native = built
        .extractions
        .iter()
        .flat_map(|e| &e.symbols)
        .filter(|s| s.symbol_type == rgctl_plugin_api::SymbolType::Function)
        .count();
    assert_eq!(
        native, expected_methods,
        "native/graph declaration inventory"
    );
    assert!(
        built
            .nodes
            .iter()
            .all(|n| n.get_property("is_external_stub") != Some("true")),
        "available declarations must not create placeholder nodes"
    );
}

fn overrides(built: &AcceptanceGraph, pairs: &[(&Node, &Node)]) {
    let expected: BTreeSet<_> = pairs.iter().map(|(from, to)| (from.id, to.id)).collect();
    let raw: Vec<_> = built
        .edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Overrides)
        .collect();
    let actual: BTreeSet<_> = raw.iter().map(|e| (e.from, e.to)).collect();
    assert_eq!(
        actual, expected,
        "exact nearest source Overrides; nodes={:#?}",
        built.nodes
    );
    assert_eq!(raw.len(), expected.len(), "no duplicate override relations");

    let mut backend = MemoryBackend::new();
    backend.insert_nodes_batch(built.nodes.clone()).unwrap();
    backend.insert_edges_batch(built.edges.clone()).unwrap();
    let mut mro = MroIndex::build(
        InheritanceGraph::from_backend(&backend).unwrap(),
        MroStrategy::from_language("typescript"),
    )
    .unwrap();
    mro.index_methods_from_backend(&backend).unwrap();
    let edges = mro.overrides_edges();
    let actual: BTreeSet<_> = edges.iter().map(|e| (e.from, e.to)).collect();
    assert_eq!(
        actual, expected,
        "compatibility adapter delegates same source override contracts"
    );
    assert_eq!(edges.len(), expected.len());
}

const PLAIN: &str = r#"class Base { work(value: number): number { return 1; } }
class Middle extends Base { override work(value: number): number { return 2; } }
class Leaf extends Middle { override work(value: number): number { return 3; } }
class Decoy { work(value: number): number { return 4; } }
"#;

#[test]
fn plain_methods_override_only_the_nearest_real_source_owner() {
    let built = graph_with_facts(&[("plain.ts", PLAIN)]);
    inventory(&built, 4, 4);
    let base = method(
        &built,
        "plain.ts",
        PLAIN,
        "work(value: number): number { return 1; }",
    );
    let mid = method(
        &built,
        "plain.ts",
        PLAIN,
        "override work(value: number): number { return 2; }",
    );
    let leaf = method(
        &built,
        "plain.ts",
        PLAIN,
        "override work(value: number): number { return 3; }",
    );
    overrides(&built, &[(mid, base), (leaf, mid)]);
}

const PARENT_OVERLOADS: &str = r#"class Base {
    work(value: number): number;
    work(value: string): number;
    work(value: number | string): number { return 11; }
}
class Child extends Base {
    override work(value: number | string): number { return 21; }
}
class Decoy { work(value: boolean): number { return 31; } }
"#;

#[test]
fn overloaded_parent_keeps_each_signature_but_child_overrides_its_one_implementation() {
    let built = graph_with_facts(&[("overloads.ts", PARENT_OVERLOADS)]);
    inventory(&built, 5, 3);
    let number = method(
        &built,
        "overloads.ts",
        PARENT_OVERLOADS,
        "work(value: number): number;",
    );
    let string = method(
        &built,
        "overloads.ts",
        PARENT_OVERLOADS,
        "work(value: string): number;",
    );
    let body = method(
        &built,
        "overloads.ts",
        PARENT_OVERLOADS,
        "work(value: number | string): number { return 11; }",
    );
    let child = method(
        &built,
        "overloads.ts",
        PARENT_OVERLOADS,
        "override work(value: number | string): number { return 21; }",
    );
    assert_eq!(
        BTreeSet::from([number.id, string.id, body.id, child.id]).len(),
        4
    );
    assert_eq!(number.get_property("callable_role"), Some("declaration"));
    assert_eq!(string.get_property("callable_role"), Some("declaration"));
    assert_eq!(body.get_property("callable_role"), Some("implementation"));
    overrides(&built, &[(child, body)]);
}

const BOTH_OVERLOADS: &str = r#"class Base {
    work(value: number): number;
    work(value: string): number;
    work(value: number | string): number { return 1; }
}
class Middle extends Base {
    override work(value: number): number;
    override work(value: string): number;
    override work(value: number | string): number { return 2; }
}
class Leaf extends Middle { override work(value: number | string): number { return 3; } }
"#;

#[test]
fn paired_overload_signatures_do_not_create_redundant_or_transitive_overrides() {
    let built = graph_with_facts(&[("families.ts", BOTH_OVERLOADS)]);
    inventory(&built, 7, 3);
    let base = method(
        &built,
        "families.ts",
        BOTH_OVERLOADS,
        "work(value: number | string): number { return 1; }",
    );
    let mid = method(
        &built,
        "families.ts",
        BOTH_OVERLOADS,
        "override work(value: number | string): number { return 2; }",
    );
    let leaf = method(
        &built,
        "families.ts",
        BOTH_OVERLOADS,
        "override work(value: number | string): number { return 3; }",
    );
    overrides(&built, &[(mid, base), (leaf, mid)]);
}

const STATIC: &str = r#"class Base { static work(value: number): number { return 1; } }
class Child extends Base { static override work(value: number): number { return 2; } }
"#;

#[test]
fn explicit_static_override_replaces_the_inherited_static_implementation() {
    let built = graph_with_facts(&[("static.ts", STATIC)]);
    inventory(&built, 2, 2);
    let base = method(
        &built,
        "static.ts",
        STATIC,
        "static work(value: number): number { return 1; }",
    );
    let child = method(
        &built,
        "static.ts",
        STATIC,
        "static override work(value: number): number { return 2; }",
    );
    overrides(&built, &[(child, base)]);
}

const DUAL: &str = r#"class Base {
    work(value: number): number { return 11; }
    static work(value: number): number { return 12; }
}
class Child extends Base {
    override work(value: number): number { return 21; }
    static override work(value: number): number { return 22; }
}
"#;

#[test]
fn same_named_static_and_instance_methods_keep_distinct_ids_and_override_families() {
    let built = graph_with_facts(&[("dual.ts", DUAL)]);
    inventory(&built, 4, 2);
    let base = method(
        &built,
        "dual.ts",
        DUAL,
        "work(value: number): number { return 11; }",
    );
    let base_static = method(
        &built,
        "dual.ts",
        DUAL,
        "static work(value: number): number { return 12; }",
    );
    let child = method(
        &built,
        "dual.ts",
        DUAL,
        "override work(value: number): number { return 21; }",
    );
    let child_static = method(
        &built,
        "dual.ts",
        DUAL,
        "static override work(value: number): number { return 22; }",
    );
    overrides(&built, &[(child, base), (child_static, base_static)]);
}

const MIXED: &str = r#"class StaticBase { static work(value: number): number { return 1; } }
class InstanceChild extends StaticBase { work(value: number): number { return 2; } }
class InstanceBase { work(value: number): number { return 3; } }
class StaticChild extends InstanceBase { static work(value: number): number { return 4; } }
"#;

#[test]
fn a_same_named_member_in_the_other_dispatch_mode_does_not_override() {
    let built = graph_with_facts(&[("mixed.ts", MIXED)]);
    inventory(&built, 4, 4);
    overrides(&built, &[]);
}

const PRIVATE: &str = r#"class Base {
    constructor() {}
    protected work(value: number): number { return 1; }
    #hidden(): number { return 2; }
}
class Child extends Base {
    constructor() { super(); }
    public override work(value: number): number { return 3; }
    #hidden(): number { return 4; }
}
"#;

#[test]
fn protected_methods_override_but_private_brands_and_constructors_stay_separate() {
    let built = graph_with_facts(&[("private.ts", PRIVATE)]);
    inventory(&built, 6, 2);
    let base = method(
        &built,
        "private.ts",
        PRIVATE,
        "protected work(value: number): number { return 1; }",
    );
    let child = method(
        &built,
        "private.ts",
        PRIVATE,
        "public override work(value: number): number { return 3; }",
    );
    let first = method(
        &built,
        "private.ts",
        PRIVATE,
        "#hidden(): number { return 2; }",
    );
    let second = method(
        &built,
        "private.ts",
        PRIVATE,
        "#hidden(): number { return 4; }",
    );
    assert_eq!(first.name.as_str(), "#hidden");
    assert_eq!(second.name.as_str(), "#hidden");
    assert_ne!(first.id, second.id);
    overrides(&built, &[(child, base)]);
}

const ABSTRACT: &str = r#"interface Contract {
    work(value: number): number;
    work(value: string): number;
}
abstract class Base { abstract work(value: number | string): number; }
class Child extends Base implements Contract {
    override work(value: number | string): number { return 1; }
}
"#;

#[test]
fn a_real_body_implements_each_abstract_interface_signature_when_no_parent_body_exists() {
    let built = graph_with_facts(&[("abstract.ts", ABSTRACT)]);
    inventory(&built, 4, 3);
    let number = method(
        &built,
        "abstract.ts",
        ABSTRACT,
        "work(value: number): number;",
    );
    let string = method(
        &built,
        "abstract.ts",
        ABSTRACT,
        "work(value: string): number;",
    );
    let base = method(
        &built,
        "abstract.ts",
        ABSTRACT,
        "abstract work(value: number | string): number;",
    );
    let child = method(
        &built,
        "abstract.ts",
        ABSTRACT,
        "override work(value: number | string): number { return 1; }",
    );
    overrides(&built, &[(child, base), (child, number), (child, string)]);
}

#[test]
fn same_basename_modules_do_not_cross_link_overrides_or_adapter_owners() {
    let left = "export class Base { work(value: number): number { return 1; } }\nexport class Child extends Base { override work(value: number): number { return 2; } }\n";
    let right = "export class Base { work(value: number): number { return 3; } }\nexport class Child extends Base { override work(value: number): number { return 4; } }\n";
    let built = graph_with_facts(&[("left/shared.ts", left), ("right/shared.ts", right)]);
    inventory(&built, 4, 4);
    let mut pairs = Vec::new();
    for (file, source, first, last) in [
        (
            "left/shared.ts",
            left,
            "work(value: number): number { return 1; }",
            "override work(value: number): number { return 2; }",
        ),
        (
            "right/shared.ts",
            right,
            "work(value: number): number { return 3; }",
            "override work(value: number): number { return 4; }",
        ),
    ] {
        pairs.push((
            method(&built, file, source, last),
            method(&built, file, source, first),
        ));
    }
    overrides(&built, &pairs);
}

const MISSING: &str = r#"declare class External {}
class Child extends External { work(value: number): number { return 1; } }
class Decoy { work(value: number): number { return 2; } }
"#;

#[test]
fn an_unavailable_parent_member_does_not_bind_a_same_named_unrelated_method() {
    let built = graph_with_facts(&[("missing.ts", MISSING)]);
    inventory(&built, 2, 3);
    overrides(&built, &[]);
}

const BROADER: &str = r#"class Base { work(value: number): number { return 1; } }
class Child extends Base { override work(): number { return 2; } }
"#;

#[test]
fn a_compatible_parameter_shape_change_still_overrides_the_same_method_slot() {
    let built = graph_with_facts(&[("compatible.ts", BROADER)]);
    inventory(&built, 2, 2);
    let base = method(
        &built,
        "compatible.ts",
        BROADER,
        "work(value: number): number { return 1; }",
    );
    let child = method(
        &built,
        "compatible.ts",
        BROADER,
        "override work(): number { return 2; }",
    );
    overrides(&built, &[(child, base)]);
}

#[test]
fn body_edits_layout_and_snapshot_keep_overload_declaration_ids_and_hash_boundaries() {
    let built = graph_with_facts(&[("identities.ts", PARENT_OVERLOADS)]);
    inventory(&built, 5, 3);
    let base = method(
        &built,
        "identities.ts",
        PARENT_OVERLOADS,
        "work(value: number | string): number { return 11; }",
    );
    let before: std::collections::BTreeMap<_, _> = built
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Function)
        .map(|n| {
            (
                (
                    n.qualified_name.as_deref().unwrap().to_owned(),
                    n.identity_discriminator().unwrap_or("").to_owned(),
                ),
                (n.id, n.code_hash.as_ref().map(ToString::to_string)),
            )
        })
        .collect();
    assert_eq!(before.len(), 5);
    for source in [
        format!("\n\n{PARENT_OVERLOADS}"),
        PARENT_OVERLOADS.replace("value", "renamed"),
    ] {
        let changed = graph_with_facts(&[("identities.ts", &source)]);
        let after: BTreeSet<_> = changed
            .nodes
            .iter()
            .filter(|n| n.node_type == NodeType::Function)
            .map(|n| n.id)
            .collect();
        assert_eq!(after, before.values().map(|(id, _)| *id).collect());
    }
    let edited = PARENT_OVERLOADS.replacen("return 11", "return 12", 1);
    let changed = graph_with_facts(&[("identities.ts", &edited)]);
    let after: std::collections::BTreeMap<_, _> = changed
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Function)
        .map(|n| (n.id, n.code_hash.as_ref().map(ToString::to_string)))
        .collect();
    let changed_ids: BTreeSet<_> = before
        .values()
        .filter(|(id, hash)| after.get(id) != Some(hash))
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(
        changed_ids,
        BTreeSet::from([base.id]),
        "only edited implementation hash changes"
    );
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("graph.bin");
    rgctl_graph::write_columnar_from_nodes_edges(built.nodes.clone(), built.edges.clone(), &path)
        .unwrap();
    let loaded = rgctl_graph::CodeGraph::open_snapshot(&path)
        .unwrap()
        .snapshot()
        .unwrap();
    let restored: std::collections::BTreeMap<_, _> = loaded
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Function)
        .map(|n| {
            (
                (
                    n.qualified_name.as_deref().unwrap().to_owned(),
                    n.identity_discriminator().unwrap_or("").to_owned(),
                ),
                (n.id, n.code_hash.as_ref().map(ToString::to_string)),
            )
        })
        .collect();
    assert_eq!(
        before, restored,
        "snapshot retains each source overload identity/hash"
    );
}

const CALLS: &str = r#"class Base {
    work(value: number): number;
    work(value: string): number;
    work(value: number | string): number { return 1; }
}
class Child extends Base { override work(value: number | string): number { return 2; } }
function throughBase(value: Base): number { return value.work(7); }
function throughChild(value: Child): number { return value.work(7); }
"#;

fn source_call(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    site: (&str, &str),
    owner: &Node,
    target: &Node,
) {
    let (marker, invocation) = site;
    assert_eq!(source.matches(marker).count(), 1);
    let start = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    let end = start + invocation.len();
    let extraction = exact_source(built, file);
    let facts: Vec<_> = extraction
        .relations
        .iter()
        .filter(|r| {
            r.relation_type == rgctl_plugin_api::RelationType::Calls
                && native_call_span(extraction, r) == Some((start, end))
        })
        .collect();
    assert_eq!(facts.len(), 1, "one actual native invocation");
    assert_eq!(facts[0].from, owner.qualified_name.as_deref().unwrap());
    let path = Path::new("/repo").join(file);
    let (_, edges) = graph_from_selected_calls(built, |e, r| {
        e.path == path && native_call_span(e, r) == Some((start, end))
    });
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Calls && e.from == owner.id)
        .map(|e| e.to)
        .collect();
    assert_eq!(
        actual,
        BTreeSet::from([target.id]),
        "source contract chosen at original invocation, no implementation expansion"
    );
}

#[test]
fn compiler_selected_overload_calls_and_runtime_override_edges_have_separate_targets() {
    // User-approved policy: Calls follows the exposed compiler-selected overload;
    // Overrides follows the nearest actual implementation when one exists.
    let built = graph_with_facts(&[("calls.ts", CALLS)]);
    inventory(&built, 6, 2);
    let number = method(&built, "calls.ts", CALLS, "work(value: number): number;");
    let base = method(
        &built,
        "calls.ts",
        CALLS,
        "work(value: number | string): number { return 1; }",
    );
    let child = method(
        &built,
        "calls.ts",
        CALLS,
        "override work(value: number | string): number { return 2; }",
    );
    let through_base = method(
        &built,
        "calls.ts",
        CALLS,
        "function throughBase(value: Base): number { return value.work(7); }",
    );
    let through_child = method(
        &built,
        "calls.ts",
        CALLS,
        "function throughChild(value: Child): number { return value.work(7); }",
    );
    source_call(
        &built,
        "calls.ts",
        CALLS,
        (
            "function throughBase(value: Base): number { return value.work(7); }",
            "value.work(7)",
        ),
        through_base,
        number,
    );
    source_call(
        &built,
        "calls.ts",
        CALLS,
        (
            "function throughChild(value: Child): number { return value.work(7); }",
            "value.work(7)",
        ),
        through_child,
        child,
    );
    let calls: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Calls)
        .map(|e| (e.from, e.to))
        .collect();
    assert_eq!(
        calls,
        BTreeSet::from([(through_base.id, number.id), (through_child.id, child.id)])
    );
    overrides(&built, &[(child, base)]);
}

const DUAL_CALLS: &str = r#"class Base {
    work(value: number): number { return 11; }
    static work(value: number): number { return 12; }
}
class Child extends Base {
    override work(value: number): number { return 21; }
    static override work(value: number): number { return 22; }
}
function instanceCall(value: Base): number { return value.work(7); }
function staticCall(): number { return Base.work(7); }
"#;

#[test]
fn same_named_static_and_instance_calls_select_their_own_source_declarations() {
    let built = graph_with_facts(&[("dual_calls.ts", DUAL_CALLS)]);
    inventory(&built, 6, 2);
    let instance = method(
        &built,
        "dual_calls.ts",
        DUAL_CALLS,
        "work(value: number): number { return 11; }",
    );
    let static_method = method(
        &built,
        "dual_calls.ts",
        DUAL_CALLS,
        "static work(value: number): number { return 12; }",
    );
    let from_instance = method(
        &built,
        "dual_calls.ts",
        DUAL_CALLS,
        "function instanceCall(value: Base): number { return value.work(7); }",
    );
    let from_static = method(
        &built,
        "dual_calls.ts",
        DUAL_CALLS,
        "function staticCall(): number { return Base.work(7); }",
    );
    source_call(
        &built,
        "dual_calls.ts",
        DUAL_CALLS,
        (
            "function instanceCall(value: Base): number { return value.work(7); }",
            "value.work(7)",
        ),
        from_instance,
        instance,
    );
    source_call(
        &built,
        "dual_calls.ts",
        DUAL_CALLS,
        (
            "function staticCall(): number { return Base.work(7); }",
            "Base.work(7)",
        ),
        from_static,
        static_method,
    );
}

const INTERFACE_CALLS: &str = r#"interface Contract {
    work(value: number): number;
    work(value: string): number;
}
class First implements Contract { work(value: number | string): number { return 1; } }
class Second implements Contract { work(value: number | string): number { return 2; } }
function throughContract(value: Contract): number { return value.work(7); }
"#;

#[test]
fn interface_receiver_calls_its_selected_contract_without_guessing_an_implementation() {
    let built = graph_with_facts(&[("contract_calls.ts", INTERFACE_CALLS)]);
    inventory(&built, 5, 3);
    let number = method(
        &built,
        "contract_calls.ts",
        INTERFACE_CALLS,
        "work(value: number): number;",
    );
    let from = method(
        &built,
        "contract_calls.ts",
        INTERFACE_CALLS,
        "function throughContract(value: Contract): number { return value.work(7); }",
    );
    source_call(
        &built,
        "contract_calls.ts",
        INTERFACE_CALLS,
        (
            "function throughContract(value: Contract): number { return value.work(7); }",
            "value.work(7)",
        ),
        from,
        number,
    );
    exact_callees(&built.nodes, &built.edges, from, &[number]);
}

const DUAL_OVERLOADS: &str = r#"class Base {
    work(value: number): number;
    work(value: string): number;
    work(value: number | string): number { return 11; }
    static work(staticValue: number): number;
    static work(staticValue: string): number;
    static work(staticValue: number | string): number { return 12; }
}
class Child extends Base {
    override work(value: number | string): number { return 21; }
    static override work(staticValue: number | string): number { return 22; }
}
"#;

#[test]
fn static_and_instance_overload_declarations_also_keep_separate_stable_nodes() {
    let built = graph_with_facts(&[("dual_overloads.ts", DUAL_OVERLOADS)]);
    inventory(&built, 8, 2);
    let declarations = [
        "work(value: number): number;",
        "work(value: string): number;",
        "static work(staticValue: number): number;",
        "static work(staticValue: string): number;",
    ];
    let ids: BTreeSet<_> = declarations
        .iter()
        .map(|declaration| method(&built, "dual_overloads.ts", DUAL_OVERLOADS, declaration).id)
        .collect();
    assert_eq!(
        ids.len(),
        4,
        "overload contract identities include dispatch mode"
    );
    let base = method(
        &built,
        "dual_overloads.ts",
        DUAL_OVERLOADS,
        "work(value: number | string): number { return 11; }",
    );
    let base_static = method(
        &built,
        "dual_overloads.ts",
        DUAL_OVERLOADS,
        "static work(staticValue: number | string): number { return 12; }",
    );
    let child = method(
        &built,
        "dual_overloads.ts",
        DUAL_OVERLOADS,
        "override work(value: number | string): number { return 21; }",
    );
    let child_static = method(
        &built,
        "dual_overloads.ts",
        DUAL_OVERLOADS,
        "static override work(staticValue: number | string): number { return 22; }",
    );
    overrides(&built, &[(child, base), (child_static, base_static)]);
}
