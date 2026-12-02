//! Audited PHP plugin units (namespace/import symbols, static-call hints, trait
//! Uses, promoted fields), php_depth_extraction (constants, includes, constructors
//! and AST dispatch), and shared lexical/callable identity and OOP/MRO tests.
//! New contracts pin namespace fallback/aliases, complete interface topology,
//! variable-function namespaces, nullsafe typed dispatch, explicit self/parent,
//! named arguments, and heredoc/nowdoc execution boundaries.
//! PHP has no native generics. These contracts do not infer Composer/include
//! loading, magic methods, trait adaptation precedence, or unknown callback values.
use super::*;
use std::collections::BTreeSet;

fn function<'a>(nodes: &'a [Node], qualified: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.qualified_name.as_deref() == Some(qualified)
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected unique PHP callable {qualified}: {nodes:#?}"
    );
    found[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &str, expected: &[&str]) {
    let owner = function(nodes, caller);
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == owner.id)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = expected
        .iter()
        .map(|name| function(nodes, name).id)
        .collect();
    assert_eq!(
        actual, expected,
        "wrong PHP callees of {caller}: {nodes:#?}; {edges:#?}"
    );
}

#[test]
fn namespace_functions_use_local_then_global_fallback_and_explicit_global_paths() {
    let (nodes, edges) = graph(&[(
        "namespaces.php",
        r#"<?php
namespace { function finish() { return 1; } }
namespace Local {
    function finish() { return 2; }
    function local() { return finish(); }
    function absolute() { return \finish(); }
}
namespace Other { function fallback() { return finish(); } }
"#,
    )]);
    assert_ne!(
        function(&nodes, "finish").id,
        function(&nodes, "Local\\finish").id
    );
    exact_calls(&nodes, &edges, "Local\\local", &["Local\\finish"]);
    exact_calls(&nodes, &edges, "Local\\absolute", &["finish"]);
    exact_calls(&nodes, &edges, "Other\\fallback", &["finish"]);
}

#[test]
fn function_import_alias_selects_the_declared_namespace_across_files() {
    let source = r#"<?php
namespace Consumer;
use function Left\convert as selected;
function run() { return selected(); }
"#;
    let built = graph_with_facts(&[
        (
            "left.php",
            "<?php namespace Left; function convert() { return 1; }",
        ),
        (
            "right.php",
            "<?php namespace Right; function convert() { return 2; }",
        ),
        ("consumer.php", source),
    ]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    assert_ne!(
        function(nodes, "Left\\convert").id,
        function(nodes, "Right\\convert").id
    );
    exact_calls(nodes, edges, "Consumer\\run", &["Left\\convert"]);
    let binding = import_binding(
        nodes,
        "consumer.php",
        source,
        "function Left\\convert as selected",
    );
    import_usage_at(
        &built,
        "consumer.php",
        source,
        "selected()",
        function(nodes, "Consumer\\run"),
        binding,
    );
    let (site_nodes, site_edges) = graph_from_call_sites(
        &built,
        "consumer.php",
        &[source.find("selected()").unwrap()],
    );
    exact_calls(
        &site_nodes,
        &site_edges,
        "Consumer\\run",
        &["Left\\convert"],
    );
}

#[test]
fn interface_multiple_inheritance_keeps_every_direct_edge_without_transitive_invention() {
    let (nodes, edges) = graph(&[(
        "contracts.php",
        r#"<?php
interface Root { public function read(): int; }
interface Left extends Root {}
interface Right extends Root {}
interface Both extends Left, Right {}
interface Extra { public function close(): void; }
class Store implements Both, Extra {
    public function read(): int { return 1; }
    public function close(): void {}
}
"#,
    )]);
    let declaration = |name: &str| {
        let found: Vec<_> = nodes
            .iter()
            .filter(|node| {
                matches!(node.node_type, NodeType::Class | NodeType::Interface)
                    && node.name.as_str() == name
            })
            .collect();
        assert_eq!(
            found.len(),
            1,
            "expected unique PHP type {name}: {nodes:#?}"
        );
        found[0].id
    };
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    let expected: BTreeSet<_> = [
        ("Left", "Root", EdgeType::Extends),
        ("Right", "Root", EdgeType::Extends),
        ("Both", "Left", EdgeType::Extends),
        ("Both", "Right", EdgeType::Extends),
        ("Store", "Both", EdgeType::Implements),
        ("Store", "Extra", EdgeType::Implements),
    ]
    .into_iter()
    .map(|(from, to, kind)| (declaration(from), declaration(to), format!("{kind:?}")))
    .collect();
    assert_eq!(actual, expected, "incorrect direct PHP interface topology");
}

#[test]
fn callback_variable_and_named_function_use_separate_php_namespaces() {
    let (nodes, edges) = graph(&[(
        "callbacks.php",
        r#"<?php
function helper() { return 1; }
function callback(callable $helper) { return $helper(); }
function direct(callable $helper) { return helper(); }
"#,
    )]);
    let callback = function(&nodes, "callback");
    let helper = function(&nodes, "helper");
    assert!(
        !edges.iter().any(|edge| {
            edge.edge_type == EdgeType::Calls && edge.from == callback.id && edge.to == helper.id
        }),
        "unknown variable-function callback captured unrelated named function"
    );
    exact_calls(&nodes, &edges, "direct", &["helper"]);
}

#[test]
fn nullsafe_member_call_uses_nullable_receiver_type_and_not_same_named_decoy() {
    let (nodes, edges) = graph(&[(
        "nullsafe.php",
        r#"<?php
class Selected { public function finish(): int { return 1; } }
class Decoy { public function finish(): int { return 2; } }
function run(?Selected $receiver): ?int { return $receiver?->finish(); }
"#,
    )]);
    assert_ne!(
        function(&nodes, "Selected.finish").id,
        function(&nodes, "Decoy.finish").id
    );
    exact_calls(&nodes, &edges, "run", &["Selected.finish"]);
}

#[test]
fn self_and_parent_static_calls_select_different_explicit_owners() {
    let source = r#"<?php
class Base {
    public static function finish(): int { return 1; }
}
class Child extends Base {
    public static function finish(): int { return 2; }
    public static function local(): int { return self::finish(); }
    public static function inherited(): int { return parent::finish(); }
}
class Decoy { public static function finish(): int { return 3; } }
"#;
    let built = graph_with_facts(&[("static_owners.php", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    function(nodes, "Decoy.finish");
    exact_calls(nodes, edges, "Child.local", &["Child.finish"]);
    exact_calls(nodes, edges, "Child.inherited", &["Base.finish"]);
    inheritance_site(
        &built,
        "static_owners.php",
        source,
        "self::finish()",
        function(nodes, "Child.local"),
        &[function(nodes, "Child.finish")],
    );
    inheritance_site(
        &built,
        "static_owners.php",
        source,
        "parent::finish()",
        function(nodes, "Child.inherited"),
        &[function(nodes, "Base.finish")],
    );
}
#[test]
fn named_argument_labels_do_not_create_calls_and_argument_values_keep_their_owner() {
    let (nodes, edges) = graph(&[(
        "arguments.php",
        r#"<?php
function first() { return 1; }
function second() { return 2; }
function left() { return 3; }
function right() { return 4; }
function target(int $first, int $second) { return $first + $second; }
function run() { return target(second: right(), first: left()); }
"#,
    )]);
    exact_calls(&nodes, &edges, "run", &["target", "left", "right"]);
    exact_calls(&nodes, &edges, "target", &[]);
}

#[test]
fn heredoc_interpolation_executes_methods_while_nowdoc_and_literal_text_do_not() {
    let (nodes, edges) = graph(&[(
        "strings.php",
        r#"<?php
class Messages {
    public function live() { return 'ok'; }
    public function ghost() { return 'unused'; }
    public function render() {
        $active = <<<TEXT
{$this->live()}
TEXT;
        $inert = <<<'TEXT'
{$this->ghost()}; function fabricated() {}
TEXT;
        // $this->ghost();
        return $active . $inert . '$this->ghost()';
    }
}
"#,
    )]);
    exact_calls(&nodes, &edges, "Messages.render", &["Messages.live"]);
    assert!(
        !nodes
            .iter()
            .any(|node| node.node_type == NodeType::Function && node.name.as_str() == "fabricated"),
        "nowdoc source text invented a declaration"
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
    let source = r#"<?php namespace Consumer; use function Vendor\convert as selected; function run() { return selected(); }"#;
    (
        graph_with_facts(&[
            ("missing_consumer.php", source),
            (
                "missing_decoys.php",
                r#"<?php namespace Decoy; function convert() { return 1; } function selected() { return 2; }"#,
            ),
        ]),
        source,
    )
}

#[test]
fn missing_import_alias_usage_links_its_source_binding_without_decoy_capture() {
    let (built, source) = missing_import_fixture();
    let file = "missing_consumer.php";
    let binding = import_binding(
        &built.nodes,
        file,
        source,
        r#"function Vendor\convert as selected"#,
    );
    let caller = function(&built.nodes, "Consumer\\run");
    let (_, edges) = graph_from_call_sites(&built, file, &[source.find("selected()").unwrap()]);
    let decoys: std::collections::BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with("missing_decoys.php"))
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
        "missing_consumer.php",
        source,
        r#"function Vendor\convert as selected"#,
    );
    assert_import_binding_search(
        &built.nodes,
        &built.edges,
        binding,
        "selected",
        r#"Vendor\convert"#,
    );
}

// Inheritance contracts select real source declarations by file and span. Names
// alone are deliberately insufficient in fixtures with unrelated same-name types.
fn inheritance_type<'a>(nodes: &'a [Node], file: &str, name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            matches!(node.node_type, NodeType::Class | NodeType::Interface)
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node.name.as_str() == name
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "unique source type {file}:{name}: {nodes:#?}"
    );
    found[0]
}
fn inheritance_method<'a>(nodes: &'a [Node], file: &str, source: &str, header: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node.start_byte.zip(node.end_byte).is_some_and(|(a, b)| {
                    source
                        .get(a as usize..b as usize)
                        .is_some_and(|text| text.trim_start().starts_with(header))
                })
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "unique source method {file}:{header}: {nodes:#?}"
    );
    found[0]
}
fn inheritance_topology(edges: &[Edge], expected: &[(&Node, &Node, EdgeType)]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    let expected: BTreeSet<_> = expected
        .iter()
        .map(|(from, to, kind)| (from.id, to.id, format!("{kind:?}")))
        .collect();
    assert_eq!(
        actual, expected,
        "exact direct source topology; no transitive, wrong-kind or decoy edges: {edges:#?}"
    );
}
fn inheritance_site(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    invocation: &str,
    caller: &Node,
    expected: &[&Node],
) {
    assert_eq!(
        source.matches(invocation).count(),
        1,
        "unique source invocation {invocation}"
    );
    let start = source.find(invocation).unwrap();
    let end = start + invocation.len();
    let facts = call_facts_for_span(built, file, start, end);
    assert_eq!(
        facts.len(),
        1,
        "retain one original native source call {invocation}: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller.qualified_name.as_deref().unwrap(),
        "actual native call owner"
    );
    assert!(
        !facts[0].indirect_call,
        "explicit declaration receiver must not become unknown callback"
    );
    let (_, edges) = graph_from_call_spans(built, file, &[(start, end)]);
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(|node| node.id).collect(),
        "resolved source declaration at {invocation}; concrete runtime targets cannot be guessed: {edges:#?}"
    );
}
fn inheritance_overrides(edges: &[Edge], method: &Node, expected: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Overrides && edge.from == method.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(|node| node.id).collect(),
        "Overrides records declaration relationships independently of Calls: {edges:#?}"
    );
}

#[test]
fn namespaced_diamond_topology_excludes_transitive_edges_and_other_file_namesakes() {
    let types = r#"<?php
namespace Contracts;
interface Root { public function read(): int; }
interface Left extends Root {}
interface Right extends Root {}
interface Both extends Left, Right {}
interface Extra { public function close(): void; }
class BaseOwner {}
"#;
    let worker = r#"<?php
namespace App;
class Worker extends \Contracts\BaseOwner implements \Contracts\Both, \Contracts\Extra {
    public function read(): int { return 1; }
    public function close(): void {}
}
"#;
    let decoy = r#"<?php
namespace Decoy;
interface Root {}
interface Left {}
interface Right {}
interface Both {}
interface Extra {}
class BaseOwner {}
class Worker {}
"#;
    let built = graph_with_facts(&[
        ("contracts/Types.php", types),
        ("app/Worker.php", worker),
        ("decoy/Types.php", decoy),
    ]);
    let nodes = &built.nodes;
    for name in ["Root", "Left", "Right", "Both", "Extra", "BaseOwner"] {
        let real = inheritance_type(nodes, "contracts/Types.php", name);
        let unrelated = inheritance_type(nodes, "decoy/Types.php", name);
        assert_ne!(
            real.id, unrelated.id,
            "different source namespaces must retain distinct declarations"
        );
    }
    assert_ne!(
        inheritance_type(nodes, "app/Worker.php", "Worker").id,
        inheritance_type(nodes, "decoy/Types.php", "Worker").id
    );
    let ty = |name| inheritance_type(nodes, "contracts/Types.php", name);
    let actual_worker = inheritance_type(nodes, "app/Worker.php", "Worker");
    inheritance_topology(
        &built.edges,
        &[
            (ty("Left"), ty("Root"), EdgeType::Extends),
            (ty("Right"), ty("Root"), EdgeType::Extends),
            (ty("Both"), ty("Left"), EdgeType::Extends),
            (ty("Both"), ty("Right"), EdgeType::Extends),
            (actual_worker, ty("BaseOwner"), EdgeType::Extends),
            (actual_worker, ty("Both"), EdgeType::Implements),
            (actual_worker, ty("Extra"), EdgeType::Implements),
        ],
    );
}

#[test]
fn interface_receiver_calls_the_contract_declaration_without_guessing_a_concrete_implementation() {
    let source = r#"<?php
interface Contract { public function value(): int; }
class First implements Contract { public function value(): int { return 1; } }
class Second implements Contract { public function value(): int { return 2; } }
class Decoy { public function value(): int { return 3; } }
class Invoke { public static function run(Contract $target): int { return $target->value(); } }
"#;
    let built = graph_with_facts(&[("interface_dispatch.php", source)]);
    let nodes = &built.nodes;
    let contract = inheritance_method(
        nodes,
        "interface_dispatch.php",
        source,
        "public function value(): int;",
    );
    let first = inheritance_method(
        nodes,
        "interface_dispatch.php",
        source,
        "public function value(): int { return 1; }",
    );
    let second = inheritance_method(
        nodes,
        "interface_dispatch.php",
        source,
        "public function value(): int { return 2; }",
    );
    let decoy = inheritance_method(
        nodes,
        "interface_dispatch.php",
        source,
        "public function value(): int { return 3; }",
    );
    let caller = inheritance_method(
        nodes,
        "interface_dispatch.php",
        source,
        "public static function run(Contract $target)",
    );
    assert_eq!(
        [contract.id, first.id, second.id, decoy.id]
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len(),
        4,
        "all four source methods must really exist"
    );
    inheritance_site(
        &built,
        "interface_dispatch.php",
        source,
        "$target->value()",
        caller,
        &[contract],
    );
    let actual: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        [contract.id].into_iter().collect(),
        "runtime concrete implementations are not proven callees"
    );
    // Graph Overrides models implementation of a declared contract as well as
    // source overrides; it does not depend on an `override` keyword being legal.
    inheritance_overrides(&built.edges, first, &[contract]);
    inheritance_overrides(&built.edges, second, &[contract]);
    inheritance_overrides(&built.edges, decoy, &[]);
}

#[test]
fn explicit_parent_chain_targets_the_inherited_source_declaration_and_self_stays_lexical() {
    let source = r#"<?php
namespace Ancestry;
class Grand { public static function finish(): int { return 1; } }
class Middle extends Grand {}
class Child extends Middle {
    public static function finish(): int { return 2; }
    public static function inherited(): int { return parent::finish(); }
    public static function local(): int { return self::finish(); }
}
class Leaf extends Child { public static function finish(): int { return 3; } }
"#;
    let decoy = r#"<?php
namespace Decoy;
class Grand { public static function finish(): int { return 8; } }
class Child extends Grand { public static function finish(): int { return 9; } }
"#;
    let built = graph_with_facts(&[("parent_chain.php", source), ("parent_decoy.php", decoy)]);
    let nodes = &built.nodes;
    let grand = inheritance_method(
        nodes,
        "parent_chain.php",
        source,
        "public static function finish(): int { return 1; }",
    );
    let child = inheritance_method(
        nodes,
        "parent_chain.php",
        source,
        "public static function finish(): int { return 2; }",
    );
    let parent_caller = inheritance_method(
        nodes,
        "parent_chain.php",
        source,
        "public static function inherited()",
    );
    let local_caller = inheritance_method(
        nodes,
        "parent_chain.php",
        source,
        "public static function local()",
    );
    let decoy_grand = inheritance_type(nodes, "parent_decoy.php", "Grand");
    assert_ne!(
        decoy_grand.id,
        inheritance_type(nodes, "parent_chain.php", "Grand").id
    );
    assert!(
        !nodes.iter().any(|node| node.node_type == NodeType::Function
            && node
                .file_path
                .as_deref()
                .is_some_and(|path| path.ends_with("parent_chain.php"))
            && node.name.as_str() == "finish"
            && node
                .qualified_name
                .as_deref()
                .is_some_and(|name| name.contains("Middle."))),
        "an inherited method is the original source declaration, not a fabricated Middle member"
    );
    inheritance_site(
        &built,
        "parent_chain.php",
        source,
        "parent::finish()",
        parent_caller,
        &[grand],
    );
    inheritance_site(
        &built,
        "parent_chain.php",
        source,
        "self::finish()",
        local_caller,
        &[child],
    );
    inheritance_overrides(&built.edges, child, &[grand]);
}

mod receiver_binding_contract {
    use super::*;

    fn inventory(built: &AcceptanceGraph, expected: &[(&str, &str)]) {
        let actual: BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| {
                (
                    node.file_path
                        .as_deref()
                        .unwrap()
                        .trim_start_matches("/repo/")
                        .to_owned(),
                    node.qualified_name.as_deref().unwrap().to_owned(),
                )
            })
            .collect();
        let expected: BTreeSet<_> = expected
            .iter()
            .map(|(file, name)| (file.to_string(), name.to_string()))
            .collect();
        assert_eq!(
            actual, expected,
            "retain exactly the source callable inventory"
        );
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Function)
                .count(),
            expected.len(),
            "no duplicate or phantom callable declarations"
        );
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        caller: &str,
        expected: &[&str],
    ) {
        assert_eq!(source.matches(invocation).count(), 1);
        let start = source.find(invocation).unwrap();
        let end = start + invocation.len();
        let facts = call_facts_for_span(built, file, start, end);
        assert_eq!(
            facts.len(),
            1,
            "retain original complete native invocation {invocation}: {facts:#?}"
        );
        assert_eq!(
            facts[0].from,
            function(&built.nodes, caller)
                .qualified_name
                .as_deref()
                .unwrap()
        );
        let (nodes, edges) = graph_from_call_spans(built, file, &[(start, end)]);
        exact_calls(&nodes, &edges, caller, expected);
    }

    #[test]
    fn unknown_member_does_not_capture_the_only_same_file_free_function() {
        let source = r#"<?php
function convert() { return 'free'; }
function run($value) { return $value->convert(); }
"#;
        let built = graph_with_facts(&[("unknown.php", source)]);
        inventory(
            &built,
            &[("unknown.php", "convert"), ("unknown.php", "run")],
        );
        exact_calls(&built.nodes, &built.edges, "run", &[]);
        exact_calls(&built.nodes, &built.edges, "convert", &[]);
        site(
            &built,
            "unknown.php",
            source,
            "$value->convert()",
            "run",
            &[],
        );
    }

    #[test]
    fn external_receiver_does_not_capture_the_only_cross_file_free_function() {
        // Vendor's valid Formatter API is supplied by an external dependency.
        let source = r#"<?php
function run(\Vendor\Formatter $value) { return $value->convert(); }
"#;
        let built = graph_with_facts(&[
            ("external.php", source),
            ("decoy.php", "<?php function convert() { return 'free'; }"),
        ]);
        inventory(&built, &[("external.php", "run"), ("decoy.php", "convert")]);
        exact_calls(&built.nodes, &built.edges, "run", &[]);
        exact_calls(&built.nodes, &built.edges, "convert", &[]);
        site(
            &built,
            "external.php",
            source,
            "$value->convert()",
            "run",
            &[],
        );
    }

    #[test]
    fn standard_member_does_not_capture_the_only_foreign_function() {
        let source = r#"<?php
function run(\DateTimeImmutable $value) { return $value->format('c'); }
"#;
        let built = graph_with_facts(&[
            ("standard.php", source),
            ("decoy.c", "int format(void) { return 1; }"),
        ]);
        inventory(
            &built,
            &[("standard.php", "run"), ("decoy.c", "decoy::format")],
        );
        exact_calls(&built.nodes, &built.edges, "run", &[]);
        exact_calls(&built.nodes, &built.edges, "decoy::format", &[]);
        site(
            &built,
            "standard.php",
            source,
            "$value->format('c')",
            "run",
            &[],
        );
    }

    #[test]
    fn unknown_member_does_not_capture_the_only_unrelated_class_method() {
        let source = r#"<?php
class Unrelated { public function convert() { return 'unrelated'; } }
function run($value) { return $value->convert(); }
"#;
        let built = graph_with_facts(&[("unrelated.php", source)]);
        inventory(
            &built,
            &[
                ("unrelated.php", "Unrelated.convert"),
                ("unrelated.php", "run"),
            ],
        );
        exact_calls(&built.nodes, &built.edges, "run", &[]);
        exact_calls(&built.nodes, &built.edges, "Unrelated.convert", &[]);
        site(
            &built,
            "unrelated.php",
            source,
            "$value->convert()",
            "run",
            &[],
        );
    }

    #[test]
    fn concrete_self_and_explicit_static_receivers_keep_proven_targets() {
        let source = r#"<?php
class Selected {
    public function convert() { return 'selected'; }
    public function local() { return $this->convert(); }
    public static function finish() { return 'static'; }
    public static function selfCall() { return self::finish(); }
}
class Unrelated {
    public function convert() { return 'decoy'; }
    public static function finish() { return 'decoy'; }
}
function run(Selected $value) { return $value->convert(); }
function explicitCall() { return Selected::finish(); }
"#;
        let built = graph_with_facts(&[("proven.php", source)]);
        inventory(
            &built,
            &[
                ("proven.php", "Selected.convert"),
                ("proven.php", "Selected.local"),
                ("proven.php", "Selected.finish"),
                ("proven.php", "Selected.selfCall"),
                ("proven.php", "Unrelated.convert"),
                ("proven.php", "Unrelated.finish"),
                ("proven.php", "run"),
                ("proven.php", "explicitCall"),
            ],
        );
        for (caller, invocation, target) in [
            ("Selected.local", "$this->convert()", "Selected.convert"),
            ("Selected.selfCall", "self::finish()", "Selected.finish"),
            ("run", "$value->convert()", "Selected.convert"),
            ("explicitCall", "Selected::finish()", "Selected.finish"),
        ] {
            exact_calls(&built.nodes, &built.edges, caller, &[target]);
            site(&built, "proven.php", source, invocation, caller, &[target]);
        }
        for caller in [
            "Selected.convert",
            "Selected.finish",
            "Unrelated.convert",
            "Unrelated.finish",
        ] {
            exact_calls(&built.nodes, &built.edges, caller, &[]);
        }
    }

    #[test]
    fn interface_contract_and_genuine_free_namespace_calls_remain_resolved() {
        let source = r#"<?php
namespace Contracts {
    interface Converter { public function convert(): string; }
}
namespace Tools {
    function convert(): string { return 'free'; }
}
namespace App {
    class Implementation implements \Contracts\Converter {
        public function convert(): string { return 'concrete'; }
    }
    class Unrelated { public function convert(): string { return 'decoy'; } }
    function run(\Contracts\Converter $value): string { return $value->convert(); }
    function helper(): string { return 'local'; }
    function freeCalls(): string { return helper( ) . \Tools\convert(); }
}
"#;
        let built = graph_with_facts(&[("contracts.php", source)]);
        inventory(
            &built,
            &[
                ("contracts.php", "Contracts\\Converter.convert"),
                ("contracts.php", "Tools\\convert"),
                ("contracts.php", "App\\Implementation.convert"),
                ("contracts.php", "App\\Unrelated.convert"),
                ("contracts.php", "App\\run"),
                ("contracts.php", "App\\helper"),
                ("contracts.php", "App\\freeCalls"),
            ],
        );
        exact_calls(
            &built.nodes,
            &built.edges,
            "App\\run",
            &["Contracts\\Converter.convert"],
        );
        site(
            &built,
            "contracts.php",
            source,
            "$value->convert()",
            "App\\run",
            &["Contracts\\Converter.convert"],
        );
        exact_calls(
            &built.nodes,
            &built.edges,
            "App\\freeCalls",
            &["App\\helper", "Tools\\convert"],
        );
        site(
            &built,
            "contracts.php",
            source,
            "helper( )",
            "App\\freeCalls",
            &["App\\helper"],
        );
        site(
            &built,
            "contracts.php",
            source,
            "\\Tools\\convert()",
            "App\\freeCalls",
            &["Tools\\convert"],
        );
        for caller in [
            "Contracts\\Converter.convert",
            "Tools\\convert",
            "App\\Implementation.convert",
            "App\\Unrelated.convert",
            "App\\helper",
        ] {
            exact_calls(&built.nodes, &built.edges, caller, &[]);
        }
    }
}
