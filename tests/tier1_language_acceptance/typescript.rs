//! Reviewed `typescript_depth_extraction`, `typescript_langfeatures`, Tier 1
//! lexical/callable identity, and cross-language MRO tests. Those cover AST
//! dispatch, basic namespace/interface presence, ordinary callbacks, overloads,
//! inheritance and method calls. Contracts below add exact generic call sets,
//! multiple-interface topology, destructuring/catch scope, aliased imports,
//! namespace collisions, and type-only syntax isolation.
use super::*;
use std::collections::BTreeSet;

fn named<'a>(nodes: &'a [Node], kind: NodeType, name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == kind && node.name.as_str() == name)
        .collect();
    assert_eq!(found.len(), 1, "expected unique {kind:?} {name}: {found:?}");
    found[0]
}

fn exact_callees(nodes: &[Node], edges: &[Edge], caller: &Node, expected: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = expected.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "incorrect callees of {caller:?}; graph nodes: {nodes:?}"
    );
}

#[test]
fn generic_instantiations_share_one_definition_and_type_constraints_do_not_call() {
    let (nodes, edges) = graph(&[(
        "generic.ts",
        r#"
interface Sized { size(): number; }
function identity<T extends Sized>(value: T): T { return value; }
function run(value: Sized): Sized {
    identity<Sized>(value);
    return identity(value);
}
"#,
    )]);
    let identity = named(&nodes, NodeType::Function, "identity");
    let run = named(&nodes, NodeType::Function, "run");
    exact_callees(&nodes, &edges, run, &[identity]);
    exact_callees(&nodes, &edges, identity, &[]);
    assert!(
        !nodes
            .iter()
            .any(|node| node.node_type == NodeType::Function && node.name.contains("identity<")),
        "type arguments created a second callable"
    );
}

#[test]
fn multiple_interface_inheritance_and_implementation_have_exact_endpoints() {
    let (nodes, edges) = graph(&[(
        "contracts.ts",
        r#"
interface Reader<T> { read(): T; }
interface Writer<T> { write(value: T): void; }
interface Store<T> extends Reader<T>, Writer<T> {}
interface Unrelated { close(): void; }
class Memory implements Store<string>, Unrelated {
    read(): string { return ""; }
    write(value: string): void {}
    close(): void {}
}
"#,
    )]);
    let reader = named(&nodes, NodeType::Interface, "Reader");
    let writer = named(&nodes, NodeType::Interface, "Writer");
    let store = named(&nodes, NodeType::Interface, "Store");
    let unrelated = named(&nodes, NodeType::Interface, "Unrelated");
    let memory = named(&nodes, NodeType::Class, "Memory");
    for (from, relation, expected) in [
        (
            store,
            EdgeType::Extends,
            BTreeSet::from([reader.id, writer.id]),
        ),
        (
            memory,
            EdgeType::Implements,
            BTreeSet::from([store.id, unrelated.id]),
        ),
    ] {
        let actual: BTreeSet<_> = edges
            .iter()
            .filter(|edge| edge.from == from.id && edge.edge_type == relation)
            .map(|edge| edge.to)
            .collect();
        assert_eq!(actual, expected, "wrong {relation:?} targets for {from:?}");
    }
}

#[test]
fn destructured_callback_parameter_shadows_same_named_module_function() {
    let source = r#"
function helper(): number { return 1; }
function shadowed({ callback: helper }: { callback: () => number }): number {
    return helper();
}
function direct(): number { return helper(); }
"#;
    let built = graph_with_facts(&[("destructure.ts", source)]);
    let (nodes, edges) = (built.nodes.clone(), built.edges.clone());
    let helper = named(&nodes, NodeType::Function, "helper");
    let shadowed = named(&nodes, NodeType::Function, "shadowed");
    let direct = named(&nodes, NodeType::Function, "direct");
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == shadowed.id
            && edge.to == helper.id),
        "destructuring lost lexical binding"
    );
    exact_callees(&nodes, &edges, direct, &[helper]);
    prove_site(
        &built,
        "destructure.ts",
        source,
        ("    return helper();", "helper()", true),
        (shadowed, &[]),
    );
    prove_site(
        &built,
        "destructure.ts",
        source,
        (
            "function direct(): number { return helper(); }",
            "helper()",
            false,
        ),
        (direct, &[helper]),
    );
}

#[test]
fn catch_binding_does_not_leak_outside_its_block() {
    let (nodes, edges) = graph(&[(
        "catch_scope.ts",
        r#"
function helper(): number { return 1; }
function inside(): void {
    try { throw 1; } catch (helper) { (helper as () => number)(); }
}
function after(): number {
    try { throw 1; } catch (helper) { void helper; }
    return helper();
}
"#,
    )]);
    let helper = named(&nodes, NodeType::Function, "helper");
    let inside = named(&nodes, NodeType::Function, "inside");
    let after = named(&nodes, NodeType::Function, "after");
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == inside.id
            && edge.to == helper.id),
        "catch variable called module helper"
    );
    exact_callees(&nodes, &edges, after, &[helper]);
}

#[test]
fn named_import_alias_selects_exporting_module_among_same_named_functions() {
    let source = "import { convert as selected } from './left'; export function run(): number { return selected(); }";
    let built = graph_with_facts(&[
        ("left.ts", "export function convert(): number { return 1; }"),
        (
            "right.ts",
            "export function convert(): number { return 2; }",
        ),
        ("consumer.ts", source),
    ]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let convert: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name == "convert")
        .collect();
    assert_eq!(convert.len(), 2, "same-name module definitions collapsed");
    let left: Vec<_> = convert
        .iter()
        .copied()
        .filter(|node| {
            node.file_path
                .as_deref()
                .is_some_and(|path| path.ends_with("/left.ts"))
        })
        .collect();
    assert_eq!(left.len(), 1, "missing left.ts definition: {convert:?}");
    let run = named(nodes, NodeType::Function, "run");
    exact_callees(nodes, edges, run, &[left[0]]);
    let binding = import_binding(nodes, "consumer.ts", source, "convert as selected");
    import_usage_at(
        &built,
        "consumer.ts",
        source,
        "selected()",
        named(nodes, NodeType::Function, "run"),
        binding,
    );
    prove_site(
        &built,
        "consumer.ts",
        source,
        ("return selected()", "selected()", false),
        (named(nodes, NodeType::Function, "run"), &[left[0]]),
    );
}

#[test]
fn namespace_qualified_calls_keep_same_named_functions_distinct() {
    let (nodes, edges) = graph(&[(
        "namespaces.ts",
        r#"
namespace Blue { export function paint(): number { return 1; } }
namespace Red { export function paint(): number { return 2; } }
function blue(): number { return Blue.paint(); }
function red(): number { return Red.paint(); }
"#,
    )]);
    let paint: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name == "paint")
        .collect();
    assert_eq!(paint.len(), 2, "namespace members collapsed");
    for (owner, caller) in [("Blue", "blue"), ("Red", "red")] {
        let targets: Vec<_> = paint
            .iter()
            .copied()
            .filter(|node| {
                node.qualified_name
                    .as_deref()
                    .is_some_and(|name| name.contains(&format!("{owner}.paint")))
            })
            .collect();
        assert_eq!(
            targets.len(),
            1,
            "missing namespace identity {owner}: {paint:?}"
        );
        exact_callees(
            &nodes,
            &edges,
            named(&nodes, NodeType::Function, caller),
            &[targets[0]],
        );
    }
}

#[test]
fn type_queries_and_type_imports_do_not_create_executable_calls() {
    let (nodes, edges) = graph(&[
        ("types.ts", "export interface Shape { area(): number; }"),
        (
            "annotations.ts",
            r#"
import type { Shape } from './types';
function helper(): number { return 1; }
type Handler = typeof helper;
type Result = ReturnType<Handler>;
function run(value: Shape): Result {
    type Local = typeof helper;
    const text = "helper()";
    // helper();
    return helper();
}
function typesOnly(value: Shape): void { type Local = typeof helper; }
"#,
        ),
    ]);
    let helper = named(&nodes, NodeType::Function, "helper");
    exact_callees(
        &nodes,
        &edges,
        named(&nodes, NodeType::Function, "run"),
        &[helper],
    );
    exact_callees(
        &nodes,
        &edges,
        named(&nodes, NodeType::Function, "typesOnly"),
        &[],
    );
    exact_callees(&nodes, &edges, helper, &[]);
}

// Keep native call provenance and materialized endpoints tied to one invocation.
fn prove_site(
    g: &AcceptanceGraph,
    file: &str,
    source: &str,
    (marker, invocation, indirect): (&str, &str, bool),
    (caller, targets): (&Node, &[&Node]),
) {
    assert_eq!(
        source.matches(marker).count(),
        1,
        "ambiguous source marker {marker}"
    );
    let at = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    let facts = call_facts_at(g, file, at);
    assert_eq!(
        facts.len(),
        1,
        "missing or duplicate call fact at {marker}: {facts:#?}"
    );
    assert_eq!(
        facts[0].indirect_call, indirect,
        "wrong binding at {marker}"
    );
    let (_, edges) = graph_from_call_sites(g, file, &[at]);
    let actual: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Calls && e.from == caller.id)
        .map(|e| e.to)
        .collect();
    assert_eq!(
        actual,
        targets.iter().map(|n| n.id).collect(),
        "wrong site targets at {marker}"
    );
}

#[test]
fn destructured_parameter_binds_value_alias_but_preserves_property_key_and_body_calls() {
    let source = r#"
function helper(): number { return 1; }
function callback(): number { return 2; }
function audit(): number { return 3; }
function run({ callback: helper }: { callback: () => number }): number {
    audit();
    return callback() + helper();
}
"#;
    let built = graph_with_facts(&[("alias_key.ts", source)]);
    let nodes = &built.nodes;
    let run = named(nodes, NodeType::Function, "run");
    let callback = named(nodes, NodeType::Function, "callback");
    let audit = named(nodes, NodeType::Function, "audit");
    exact_callees(nodes, &built.edges, run, &[callback, audit]);
    prove_site(
        &built,
        "alias_key.ts",
        source,
        ("    audit();", "audit()", false),
        (run, &[audit]),
    );
    prove_site(
        &built,
        "alias_key.ts",
        source,
        ("return callback() +", "callback()", false),
        (run, &[callback]),
    );
    prove_site(
        &built,
        "alias_key.ts",
        source,
        ("+ helper();", "helper()", true),
        (run, &[]),
    );
}

// A binding is the source-written specifier/clause, not the statement's module
// import or a graph-created external callable.
fn import_binding<'a>(nodes: &'a [Node], file: &str, source: &str, clause: &str) -> &'a Node {
    assert_eq!(source.matches(clause).count(), 1);
    let start = source.find(clause).unwrap() as u32;
    let end = start + clause.len() as u32;
    let bindings: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Import
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node
                    .start_byte
                    .is_some_and(|node_start| node_start <= start)
                && node.end_byte.is_some_and(|node_end| end <= node_end)
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .and_then(|(a, b)| source.get(a as usize..b as usize))
                    .is_some_and(|span| {
                        let span = span.trim_start();
                        !span.starts_with("import ")
                            && !span.starts_with("from ")
                            && !span.starts_with("use ")
                    })
        })
        .collect();
    assert_eq!(
        bindings.len(),
        1,
        "expected source-written import binding {file}:{clause}: {nodes:#?}"
    );
    bindings[0]
}

fn import_usage_at(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    invocation: &str,
    caller: &Node,
    binding: &Node,
) {
    assert_eq!(source.matches(invocation).count(), 1);
    let site = source.find(invocation).unwrap();
    let facts = call_facts_at(built, file, site);
    assert_eq!(facts.len(), 1, "missing native alias call: {facts:#?}");
    assert!(
        !facts[0].indirect_call,
        "named import became an unknown value call"
    );
    assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
    let (_, edges) = graph_from_call_sites(built, file, &[site]);
    assert!(
        edges.iter().any(|edge| edge.edge_type == EdgeType::Uses
            && edge.from == caller.id
            && edge.to == binding.id),
        "caller must use the actual import binding: {edges:#?}"
    );
    assert!(
        !edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls && edge.to == binding.id),
        "Import is not a callable declaration"
    );
}

// The vendor module/declaration is deliberately outside this graph. Import
// syntax is valid; no claim is made that the absent dependency can execute.
fn missing_import_fixture() -> (AcceptanceGraph, &'static str) {
    let source = r#"import { convert as selected } from 'vendor'; export function run(): number { return selected(); }"#;
    (
        graph_with_facts(&[
            ("missing_consumer.ts", source),
            (
                "missing_decoys.ts",
                r#"export function convert(): number { return 1; } export function selected(): number { return 2; }"#,
            ),
        ]),
        source,
    )
}

#[test]
fn missing_import_alias_usage_links_its_source_binding_without_decoy_capture() {
    let (built, source) = missing_import_fixture();
    let file = "missing_consumer.ts";
    let binding = import_binding(&built.nodes, file, source, r#"convert as selected"#);
    let caller = named(&built.nodes, NodeType::Function, "run");
    let (_, edges) = graph_from_call_sites(&built, file, &[source.find("selected()").unwrap()]);
    let decoys: std::collections::BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with("missing_decoys.ts"))
        })
        .map(|node| node.id)
        .collect();
    assert_eq!(
        decoys.len(),
        2,
        "both original-name and alias-name declaration decoys must exist"
    );
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == caller.id
            && decoys.contains(&edge.to)),
        "unavailable import captured an unrelated declaration: {edges:#?}"
    );
    import_usage_at(&built, file, source, "selected()", caller, binding);
}

#[test]
fn missing_import_binding_is_searchable_by_alias_and_qualified_original() {
    let (built, source) = missing_import_fixture();
    let binding = import_binding(
        &built.nodes,
        "missing_consumer.ts",
        source,
        r#"convert as selected"#,
    );
    assert_import_binding_search(
        &built.nodes,
        &built.edges,
        binding,
        "selected",
        r#"vendor.convert"#,
    );
}

#[test]
fn parameter_shadowing_blocks_import_usage_only_in_its_function() {
    let file = "alias_shadow.ts";
    let source = r#"import { convert as selected } from 'vendor'; function shadowed(selected: (value: number) => number): number { return selected(1); } function restored(): number { return selected(2); }"#;
    let built = graph_with_facts(&[(file, source)]);
    let binding = import_binding(&built.nodes, file, source, "convert as selected");
    let shadowed = named(&built.nodes, NodeType::Function, "shadowed");
    let site = source.find("selected(1)").unwrap();
    let facts = call_facts_at(&built, file, site);
    assert_eq!(facts.len(), 1, "retain the shadowed callback source call");
    assert!(facts[0].indirect_call);
    assert_eq!(facts[0].from, shadowed.qualified_name.as_deref().unwrap());
    let (_, edges) = graph_from_call_sites(&built, file, &[site]);
    assert!(
        !edges.iter().any(|edge| edge.from == shadowed.id
            && edge.to == binding.id
            && matches!(edge.edge_type, EdgeType::Uses | EdgeType::Calls)),
        "parameter callback must not use the hidden import: {edges:#?}"
    );
    import_usage_at(
        &built,
        file,
        source,
        "selected(2)",
        named(&built.nodes, NodeType::Function, "restored"),
        binding,
    );
}

#[path = "typescript_overrides.rs"]
mod overrides;
