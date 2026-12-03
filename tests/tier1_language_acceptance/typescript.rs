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

mod receiver_binding_contract {
    use super::*;

    fn inventory(built: &AcceptanceGraph, expected: usize) {
        let native = built
            .extractions
            .iter()
            .flat_map(|extraction| &extraction.symbols)
            .filter(|symbol| symbol.symbol_type == rgctl_plugin_api::SymbolType::Function)
            .count();
        assert_eq!(
            native, expected,
            "retain actual source callable declarations"
        );
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Function)
                .count(),
            expected,
            "do not invent callable nodes for unresolved receiver members"
        );
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        caller: &Node,
        targets: &[&Node],
    ) {
        assert_eq!(source.matches(invocation).count(), 1);
        let start = source.find(invocation).unwrap();
        let facts = call_facts_at(built, file, start);
        assert_eq!(facts.len(), 1, "retain one original receiver invocation");
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        let (_, edges) = graph_from_call_sites(built, file, &[start]);
        exact_callees(&built.nodes, &edges, caller, targets);
    }

    fn declared<'a>(built: &'a AcceptanceGraph, suffix: &str) -> &'a Node {
        let found: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Function
                    && node
                        .qualified_name
                        .as_deref()
                        .is_some_and(|name| name.ends_with(suffix.trim_start_matches('.')))
            })
            .collect();
        assert_eq!(found.len(), 1, "unique source callable {suffix}: {found:?}");
        found[0]
    }

    #[test]
    fn any_receiver_does_not_capture_a_same_file_free_function() {
        let source = r#"
function inspect(): number { return 1; }
function run(value: any): number { return value.inspect(); }
"#;
        let built = graph_with_facts(&[("any_local.ts", source)]);
        inventory(&built, 2);
        named(&built.nodes, NodeType::Function, "inspect");
        let run = named(&built.nodes, NodeType::Function, "run");
        site(&built, "any_local.ts", source, "value.inspect()", run, &[]);
        exact_callees(&built.nodes, &built.edges, run, &[]);
    }

    #[test]
    fn external_receiver_does_not_capture_a_cross_file_free_function() {
        // The valid vendor type and its member declaration are outside this graph.
        let source = r#"
import type { Client } from 'vendor';
export function run(value: Client): number { return value.inspect(); }
"#;
        let built = graph_with_facts(&[
            ("external.ts", source),
            (
                "unrelated.ts",
                "export function inspect(): number { return 1; }",
            ),
        ]);
        inventory(&built, 2);
        named(&built.nodes, NodeType::Function, "inspect");
        let run = named(&built.nodes, NodeType::Function, "run");
        site(&built, "external.ts", source, "value.inspect()", run, &[]);
        exact_callees(&built.nodes, &built.edges, run, &[]);
    }

    #[test]
    fn any_receiver_does_not_capture_a_unique_foreign_function() {
        let source = "export function run(value: any): number { return value.inspect(); }";
        let built = graph_with_facts(&[
            ("foreign_receiver.ts", source),
            ("unrelated.py", "def inspect():\n    return 1\n"),
        ]);
        inventory(&built, 2);
        named(&built.nodes, NodeType::Function, "inspect");
        let run = named(&built.nodes, NodeType::Function, "run");
        site(
            &built,
            "foreign_receiver.ts",
            source,
            "value.inspect()",
            run,
            &[],
        );
        exact_callees(&built.nodes, &built.edges, run, &[]);
    }

    #[test]
    fn any_receiver_does_not_capture_an_unrelated_class_method() {
        let source = r#"
class Decoy { inspect(): number { return 1; } }
function run(value: any): number { return value.inspect(); }
"#;
        let built = graph_with_facts(&[("unrelated_method.ts", source)]);
        inventory(&built, 2);
        declared(&built, ".Decoy.inspect");
        let run = named(&built.nodes, NodeType::Function, "run");
        site(
            &built,
            "unrelated_method.ts",
            source,
            "value.inspect()",
            run,
            &[],
        );
        exact_callees(&built.nodes, &built.edges, run, &[]);
    }

    #[test]
    fn concrete_receiver_and_real_free_and_qualified_calls_keep_exact_targets() {
        let source = r#"
class Client { inspect(): number { return 1; } }
class Decoy { inspect(): number { return 2; } }
function inspect(): number { return 3; }
namespace Tools { export function inspect(): number { return 4; } }
function run(value: Client): number {
    return value.inspect() + inspect() + Tools.inspect();
}
"#;
        let built = graph_with_facts(&[("proven.ts", source)]);
        inventory(&built, 5);
        let concrete = declared(&built, ".Client.inspect");
        declared(&built, ".Decoy.inspect");
        let qualified = declared(&built, ".Tools.inspect");
        let free_start = source
            .find("function inspect(): number { return 3; }")
            .unwrap() as u32;
        let free: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Function && node.start_byte == Some(free_start)
            })
            .collect();
        assert_eq!(free.len(), 1, "retain the actual free function declaration");
        let free = free[0];
        let run = named(&built.nodes, NodeType::Function, "run");
        site(
            &built,
            "proven.ts",
            source,
            "value.inspect()",
            run,
            &[concrete],
        );
        site(
            &built,
            "proven.ts",
            source,
            "inspect() + Tools",
            run,
            &[free],
        );
        site(
            &built,
            "proven.ts",
            source,
            "Tools.inspect()",
            run,
            &[qualified],
        );
        exact_callees(
            &built.nodes,
            &built.edges,
            run,
            &[concrete, free, qualified],
        );
    }

    #[test]
    fn constrained_generic_receiver_calls_its_interface_contract_only() {
        let source = r#"
interface Inspectable { inspect(): number; }
class First implements Inspectable { inspect(): number { return 1; } }
class Second implements Inspectable { inspect(): number { return 2; } }
function throughInterface(value: Inspectable): number { return value.inspect(); }
function throughGeneric<T extends Inspectable>(value: T): number { return value.inspect(); }
"#;
        let built = graph_with_facts(&[("generic_receiver.ts", source)]);
        inventory(&built, 5);
        let contract = declared(&built, ".Inspectable.inspect");
        declared(&built, ".First.inspect");
        declared(&built, ".Second.inspect");
        for (name, marker) in [
            ("throughInterface", "function throughInterface"),
            ("throughGeneric", "function throughGeneric"),
        ] {
            let caller = named(&built.nodes, NodeType::Function, name);
            let start = source.find(marker).unwrap();
            let invocation = start + source[start..].find("value.inspect()").unwrap();
            let facts = call_facts_at(&built, "generic_receiver.ts", invocation);
            assert_eq!(facts.len(), 1, "retain the original {name} invocation");
            assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
            let (_, edges) = graph_from_call_sites(&built, "generic_receiver.ts", &[invocation]);
            exact_callees(&built.nodes, &edges, caller, &[contract]);
            exact_callees(&built.nodes, &built.edges, caller, &[contract]);
        }
    }
}

mod source_import_role_contract {
    use super::*;

    const CONSUMER: &str = r#"import { convert as selected } from './provider';
export { convert as selected } from './provider';
export function run(): number { return selected(7); }
export function unrelated(): number { return 1; }
"#;
    const PROVIDER: &str = "export function convert(value: number): number { return value + 1; }\n";

    fn binding_at<'a>(
        built: &'a AcceptanceGraph,
        source: &str,
        statement: &str,
        exported: bool,
    ) -> &'a Node {
        assert_eq!(source.matches(statement).count(), 1);
        let start =
            source.find(statement).unwrap() + statement.find("convert as selected").unwrap();
        let end = start + "convert as selected".len();
        let extraction = built
            .extractions
            .iter()
            .find(|extraction| extraction.path == Path::new("/repo/consumer.ts"))
            .expect("the actual consumer extraction");
        let native: Vec<_> = extraction
            .symbols
            .iter()
            .filter(|symbol| {
                symbol.symbol_type == rgctl_plugin_api::SymbolType::Import
                    && symbol.start_byte == Some(start as u32)
                    && symbol.end_byte == Some(end as u32)
            })
            .collect();
        assert_eq!(native.len(), 1, "one original source specifier");
        let role = native[0]
            .import_binding
            .as_ref()
            .expect("source binding fact");
        assert_eq!(
            role.exported, exported,
            "import and reexport have different source roles"
        );
        assert_eq!(role.local.as_ref(), "selected");
        assert_eq!(role.target.as_ref(), "./provider.convert");
        assert_eq!(&source[start..end], "convert as selected");
        let nodes: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Import
                    && node.file_path.as_deref() == Some("/repo/consumer.ts")
                    && node.start_byte == Some(start as u32)
                    && node.end_byte == Some(end as u32)
            })
            .collect();
        assert_eq!(nodes.len(), 1, "retain this exact source binding span");
        assert_eq!(nodes[0].name.as_str(), "selected");
        assert_eq!(
            nodes[0].qualified_name.as_deref(),
            Some("./provider.convert")
        );
        nodes[0]
    }

    fn uses_only(edges: &[Edge], from: &Node, expected: &[&Node]) {
        let actual: BTreeSet<_> = edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Uses && edge.from == from.id)
            .map(|edge| edge.to)
            .collect();
        assert_eq!(actual, expected.iter().map(|node| node.id).collect());
    }

    fn assert_contract(built: &AcceptanceGraph, source: &str) -> [String; 4] {
        let imported = binding_at(
            built,
            source,
            "import { convert as selected } from './provider';",
            false,
        );
        let reexported = binding_at(
            built,
            source,
            "export { convert as selected } from './provider';",
            true,
        );
        assert_ne!(
            imported.id, reexported.id,
            "two source roles share a declaration target, not a source binding identity"
        );
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Import)
                .count(),
            3,
            "one module import plus two distinct source specifiers"
        );
        let convert = named(&built.nodes, NodeType::Function, "convert");
        let run = named(&built.nodes, NodeType::Function, "run");
        let unrelated = named(&built.nodes, NodeType::Function, "unrelated");
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Function)
                .count(),
            3,
            "retain actual function declarations without invented endpoints"
        );
        uses_only(&built.edges, imported, &[convert]);
        uses_only(&built.edges, reexported, &[convert]);
        uses_only(&built.edges, run, &[imported]);
        exact_callees(&built.nodes, &built.edges, run, &[convert]);
        exact_callees(&built.nodes, &built.edges, convert, &[]);
        exact_callees(&built.nodes, &built.edges, unrelated, &[]);
        assert!(!built.edges.iter().any(|edge| {
            edge.edge_type == EdgeType::Calls
                && (edge.to == imported.id || edge.to == reexported.id)
        }));

        let invocation = source.find("selected(7)").unwrap();
        let facts = call_facts_at(built, "consumer.ts", invocation);
        assert_eq!(facts.len(), 1, "retain the original local invocation");
        assert_eq!(facts[0].from, run.qualified_name.as_deref().unwrap());
        let call = facts[0]
            .import_call
            .as_ref()
            .expect("actual import usage provenance");
        assert_eq!(Some(call.binding_start), imported.start_byte);
        assert_ne!(Some(call.binding_start), reexported.start_byte);
        let (_, site_edges) = graph_from_call_sites(built, "consumer.ts", &[invocation]);
        exact_callees(&built.nodes, &site_edges, run, &[convert]);
        uses_only(&site_edges, run, &[imported]);

        // Search is exercised through the real written snapshot, so UUID dedup
        // cannot silently remove one of the source bindings behind these checks.
        assert_import_binding_search(
            &built.nodes,
            &built.edges,
            imported,
            "selected",
            "./provider.convert",
        );
        assert_import_binding_search(
            &built.nodes,
            &built.edges,
            reexported,
            "selected",
            "./provider.convert",
        );
        [
            imported.id.to_string(),
            reexported.id.to_string(),
            convert.id.to_string(),
            run.id.to_string(),
        ]
    }

    #[test]
    fn import_and_reexport_keep_distinct_source_ids_and_share_only_the_actual_target() {
        let built = graph_with_facts(&[("provider.ts", PROVIDER), ("consumer.ts", CONSUMER)]);
        assert_contract(&built, CONSUMER);
    }

    #[test]
    fn import_role_ids_survive_layout_and_unrelated_body_edits() {
        let before = graph_with_facts(&[("provider.ts", PROVIDER), ("consumer.ts", CONSUMER)]);
        let ids = assert_contract(&before, CONSUMER);
        for (consumer, provider) in [
            (format!("\n\n{CONSUMER}"), format!("\n{PROVIDER}")),
            (
                CONSUMER.replace("{ return 1; }", "{ return 99; }"),
                PROVIDER.to_owned(),
            ),
        ] {
            let built = graph_with_facts(&[("provider.ts", &provider), ("consumer.ts", &consumer)]);
            assert_eq!(assert_contract(&built, &consumer), ids);
        }
    }

    fn build_memory(extractions: Vec<rgctl_extraction::FileExtraction>) -> AcceptanceGraph {
        let mut builder = GraphBuilder::new();
        builder.set_materialize_fields(true);
        acceptance_extractor()
            .populate_graph(&extractions, &mut builder)
            .unwrap();
        let (nodes, edges) = builder.into_graph();
        AcceptanceGraph {
            nodes,
            edges,
            extractions,
        }
    }

    fn read_snapshot(
        path: &Path,
        extractions: Vec<rgctl_extraction::FileExtraction>,
    ) -> AcceptanceGraph {
        let snapshot = rgctl_graph::CodeGraph::open_snapshot(path)
            .unwrap()
            .snapshot()
            .unwrap();
        AcceptanceGraph {
            nodes: snapshot.nodes,
            edges: snapshot.edges,
            extractions,
        }
    }

    fn assert_same_source_graph(left: &AcceptanceGraph, right: &AcceptanceGraph) {
        let nodes = |graph: &AcceptanceGraph| -> BTreeSet<_> {
            graph
                .nodes
                .iter()
                .map(|node| {
                    (
                        node.id,
                        format!("{:?}", node.node_type),
                        node.name.to_string(),
                        node.qualified_name.as_deref().map(str::to_owned),
                        node.file_path.as_deref().map(str::to_owned),
                        node.start_byte,
                        node.end_byte,
                    )
                })
                .collect()
        };
        let edges = |graph: &AcceptanceGraph| -> BTreeSet<_> {
            graph
                .edges
                .iter()
                .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
                .collect()
        };
        assert_eq!(
            nodes(left),
            nodes(right),
            "source nodes, identities and exact spans must survive persistence"
        );
        assert_eq!(
            edges(left),
            edges(right),
            "typed topology must survive persistence"
        );
    }

    #[test]
    fn source_import_roles_have_memory_spill_and_disk_facts_cache_parity() {
        let directory = tempfile::tempdir().unwrap();
        let cold_cache = Arc::new(rgctl_extraction::FactsCache::new());
        let cold_extractor = Extractor::new(Arc::clone(acceptance_registry()))
            .with_repo_root("/repo")
            .with_facts_cache(Arc::clone(&cold_cache));
        let extract = |extractor: &Extractor| {
            [("provider.ts", PROVIDER), ("consumer.ts", CONSUMER)]
                .into_iter()
                .map(|(file, source)| {
                    extractor
                        .extract_file_with_source(
                            &Path::new("/repo").join(file),
                            source.as_bytes().to_vec(),
                        )
                        .unwrap()
                })
                .collect::<Vec<_>>()
        };
        let cold = extract(&cold_extractor);
        assert_eq!(cold_cache.miss_count(), 2);
        let cache_path = directory.path().join("facts.bin");
        cold_cache.save_to_path(&cache_path).unwrap();
        let loaded_cache =
            Arc::new(rgctl_extraction::FactsCache::load_from_path(&cache_path).unwrap());
        let cached_extractor = Extractor::new(Arc::clone(acceptance_registry()))
            .with_repo_root("/repo")
            .with_facts_cache(Arc::clone(&loaded_cache));
        let cached = extract(&cached_extractor);
        assert_eq!(
            loaded_cache.hit_count(),
            2,
            "exercise actual persisted facts-cache hits"
        );
        let memory = build_memory(cold.clone());
        assert_contract(&memory, CONSUMER);
        let cached_memory = build_memory(cached.clone());
        assert_contract(&cached_memory, CONSUMER);
        assert_same_source_graph(&memory, &cached_memory);

        let memory_path = directory.path().join("memory.bin");
        rgctl_graph::write_columnar_from_nodes_edges(
            memory.nodes.clone(),
            memory.edges.clone(),
            &memory_path,
        )
        .unwrap();
        let persisted_memory = read_snapshot(&memory_path, cold.clone());
        assert_contract(&persisted_memory, CONSUMER);
        assert_same_source_graph(&memory, &persisted_memory);

        for (name, extractions) in [("cold", cold), ("cached", cached)] {
            let mut builder =
                GraphBuilder::with_spill(directory.path().join(format!("{name}-spill"))).unwrap();
            builder.set_materialize_fields(true);
            acceptance_extractor()
                .populate_graph(&extractions, &mut builder)
                .unwrap();
            let path = directory.path().join(format!("{name}-snapshot.bin"));
            rgctl_graph::write_columnar_from_spill(builder.finish_spill().unwrap(), &path).unwrap();
            let spilled = read_snapshot(&path, extractions);
            assert_contract(&spilled, CONSUMER);
            assert_same_source_graph(&memory, &spilled);
        }
    }
}
