//! JavaScript feature contracts after auditing javascript_langfeatures (arrow
//! identity and count floors), javascript_depth_extraction (exports/generators,
//! constructors/decorators and grammar dispatch), plugin call/import/field units,
//! module_qualified_names, and Tier 1 lexical/callable identity regression suites.
//! Remaining gaps pinned here: re-export alias chains, catch and var/let scope,
//! private-name receiver identity, named-expression recursion, tagged templates.
//! Required failures intentionally expose graph gaps without changing producers.
use super::*;

fn function<'a>(nodes: &'a [Node], file: &str, name: &str) -> &'a Node {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == name
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected one {file}:{name}; matches={matches:#?}"
    );
    matches[0]
}

// Select expressions and private methods by their source declaration, without
// imposing whether a producer displays an assignment name or source name, or
// includes the private-name `#` sigil in its display name.
fn declaration<'a>(nodes: &'a [Node], file: &str, source: &str, text: &str) -> &'a Node {
    let start = source.find(text).expect("declaration text in fixture") as u32;
    let end = start + text.len() as u32;
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node
                    .start_byte
                    .is_some_and(|node_start| node_start <= start)
                && node.end_byte.is_some_and(|node_end| end <= node_end)
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected one source-written callable for {file}:{text}; nodes={nodes:#?}"
    );
    matches[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &Node, expected: &[&Node]) {
    let actual: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: std::collections::BTreeSet<_> = expected.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "wrong JavaScript callees for {:?}; nodes={nodes:#?}; edges={edges:#?}",
        caller.qualified_name
    );
}

fn assert_private_class_identity(
    nodes: &[Node],
    method: &Node,
    file: &str,
    source: &str,
    class: &str,
    declaration_text: &str,
) {
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Class && node.name == class)
            .count(),
        1
    );
    // Native method names may legitimately stay `Class.method` while the class
    // itself gets a file prefix. Ownership must still affect stable identity.
    let renamed_class = format!("Renamed{class}");
    let renamed = source.replacen(
        &format!("class {class}"),
        &format!("class {renamed_class}"),
        1,
    );
    assert_ne!(renamed, source, "class rename must change the fixture");
    let (renamed_nodes, _) = graph(&[(file, renamed.as_str())]);
    assert_eq!(
        renamed_nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Class && node.name == renamed_class)
            .count(),
        1
    );
    assert_ne!(
        method.id,
        declaration(&renamed_nodes, file, &renamed, declaration_text).id,
        "private method identity ignored its declaring class"
    );

    let shifted = format!("// 🐈 unrelated trivia\n\n{source}");
    let (shifted_nodes, _) = graph(&[(file, shifted.as_str())]);
    assert_eq!(
        method.id,
        declaration(&shifted_nodes, file, &shifted, declaration_text).id,
        "private method identity depends on source positions"
    );

    let edited_declaration = declaration_text.replacen("return ", "return 10 + ", 1);
    assert_ne!(
        edited_declaration, declaration_text,
        "method body edit must be meaningful"
    );
    let edited = source.replacen(declaration_text, &edited_declaration, 1);
    let (edited_nodes, _) = graph(&[(file, edited.as_str())]);
    assert_eq!(
        method.id,
        declaration(&edited_nodes, file, &edited, &edited_declaration).id,
        "private method identity depends on its body"
    );
}

#[test]
fn named_reexport_alias_resolves_through_a_barrel_without_sibling_capture() {
    let source = "import { selected as invoke } from './index.js'; export function run() { return invoke(); }";
    let built = graph_with_facts(&[
        ("js/left.js", "export function finish() { return 1; }"),
        ("js/right.js", "export function finish() { return 2; }"),
        (
            "js/index.js",
            "export { finish as selected } from './left.js';",
        ),
        ("js/client.js", source),
    ]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let left = function(nodes, "js/left.js", "finish");
    let right = function(nodes, "js/right.js", "finish");
    assert_ne!(left.id, right.id, "different modules collapsed");
    exact_calls(
        nodes,
        edges,
        function(nodes, "js/client.js", "run"),
        &[left],
    );
    let binding = import_binding(nodes, "js/client.js", source, "selected as invoke");
    import_usage_at(
        &built,
        "js/client.js",
        source,
        "invoke()",
        function(nodes, "js/client.js", "run"),
        binding,
    );
    let site = source.find("invoke()").unwrap();
    let (site_nodes, site_edges) = graph_from_call_sites(&built, "js/client.js", &[site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        function(&site_nodes, "js/client.js", "run"),
        &[function(&site_nodes, "js/left.js", "finish")],
    );
}

#[test]
fn catch_parameter_shadows_a_global_only_within_the_catch_scope() {
    let file = "js/catch.js";
    let source = r#"
function helper() { return 1; }
function shadowed(value) {
    try { throw value; } catch (helper) { return helper(); }
}
function restored(value) {
    try { throw value; } catch (helper) { void helper; }
    return helper();
}
"#;
    let graph = graph_with_facts(&[(file, source)]);
    let (nodes, edges) = (&graph.nodes, &graph.edges);
    let helper = function(nodes, "js/catch.js", "helper");
    // The callback supplied as the thrown value is unknown. Do not bind it to
    // the unrelated global function just because the identifier has that name.
    let shadowed = function(nodes, "js/catch.js", "shadowed");
    assert!(!edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
        && edge.from == shadowed.id
        && edge.to == helper.id));
    exact_calls(
        nodes,
        edges,
        function(nodes, "js/catch.js", "restored"),
        &[helper],
    );
    let owner = source.find("function shadowed(").unwrap();
    let site = owner + source[owner..].find("return helper()").unwrap() + "return ".len();
    let facts = call_facts_at(&graph, file, site);
    assert_eq!(
        facts.len(),
        1,
        "caught callback call must remain a native fact: {facts:#?}"
    );
    assert!(
        facts[0].indirect_call,
        "unknown caught callback became a direct declaration call: {facts:#?}"
    );
    assert_eq!(facts[0].from, shadowed.qualified_name.as_deref().unwrap());
    assert!(facts[0].to_qualified_hint.is_none());
    assert!(facts[0].to_identity_discriminator.is_none());
    let (site_nodes, site_edges) = graph_from_call_sites(&graph, file, &[site]);
    exact_calls(&site_nodes, &site_edges, shadowed, &[]);
    let owner = source.find("function restored(").unwrap();
    let site = owner + source[owner..].find("return helper()").unwrap() + "return ".len();
    assert_eq!(
        call_facts_at(&graph, file, site).len(),
        1,
        "post-catch direct call was dropped"
    );
    let (site_nodes, site_edges) = graph_from_call_sites(&graph, file, &[site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        function(nodes, file, "restored"),
        &[helper],
    );
}

#[test]
fn var_binding_is_function_scoped_while_let_binding_is_block_scoped() {
    let (nodes, edges) = graph(&[(
        "js/bindings.js",
        r#"
function helper() { return 1; }
function uses_var(callback) {
    { var helper = callback; }
    return helper();
}
function uses_let(callback) {
    { let helper = callback; void helper; }
    return helper();
}
"#,
    )]);
    let helper = function(&nodes, "js/bindings.js", "helper");
    let uses_var = function(&nodes, "js/bindings.js", "uses_var");
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == uses_var.id
            && edge.to == helper.id),
        "var callback must not be rebound to the module helper"
    );
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "js/bindings.js", "uses_let"),
        &[helper],
    );
}

#[test]
fn private_methods_are_owned_by_the_declaring_class_and_are_real_call_targets() {
    let left_source =
        "export class Left { #finish() { return 1; } run() { return this.#finish(); } }";
    let right_source =
        "export class Right { #finish() { return 2; } run() { return this.#finish(); } }";
    let (nodes, edges) = graph(&[
        ("js/left_private.js", left_source),
        ("js/right_private.js", right_source),
    ]);
    let left = declaration(
        &nodes,
        "js/left_private.js",
        left_source,
        "#finish() { return 1; }",
    );
    let right = declaration(
        &nodes,
        "js/right_private.js",
        right_source,
        "#finish() { return 2; }",
    );
    assert_ne!(left.id, right.id, "class-private names collapsed");
    assert_private_class_identity(
        &nodes,
        left,
        "js/left_private.js",
        left_source,
        "Left",
        "#finish() { return 1; }",
    );
    assert_private_class_identity(
        &nodes,
        right,
        "js/right_private.js",
        right_source,
        "Right",
        "#finish() { return 2; }",
    );
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "js/left_private.js", "run"),
        &[left],
    );
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "js/right_private.js", "run"),
        &[right],
    );
}

#[test]
fn named_function_expression_recursion_uses_its_private_name_binding() {
    let source = r#"
function inner() { return 7; }
const outer = function inner(count) { return count ? inner(count - 1) : 0; };
function run() { return outer(2); }
"#;
    let (nodes, edges) = graph(&[("js/recursive.js", source)]);
    let outer = declaration(
        &nodes,
        "js/recursive.js",
        source,
        "function inner(count) { return count ? inner(count - 1) : 0; }",
    );
    let global = declaration(
        &nodes,
        "js/recursive.js",
        source,
        "function inner() { return 7; }",
    );
    assert_ne!(outer.id, global.id);
    exact_calls(&nodes, &edges, outer, &[outer]);
    exact_calls(&nodes, &edges, global, &[]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "js/recursive.js", "run"),
        &[outer],
    );
}

#[test]
fn tagged_templates_call_the_tag_and_substitutions_but_not_text_or_regex() {
    let (nodes, edges) = graph(&[(
        "js/templates.js",
        r#"
function tag(strings, value) { return value; }
function value() { return 1; }
function phantom() { return 2; }
function run() {
    const inert = "phantom()";
    const pattern = /phantom\(\)/;
    // phantom()
    return tag`phantom() ${value()}`;
}
"#,
    )]);
    function(&nodes, "js/templates.js", "phantom");
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "js/templates.js", "run"),
        &[
            function(&nodes, "js/templates.js", "tag"),
            function(&nodes, "js/templates.js", "value"),
        ],
    );
}

#[test]
fn same_file_private_methods_keep_their_class_owner_and_public_name_separate() {
    let file = "js/private_collisions.js";
    let source = r#"
class Left {
    #finish() { return 1; }
    finish() { return 3; }
    runLeft() { return this.#finish(); }
    runPublic() { return this.finish(); }
}
class Right {
    #finish() { return 2; }
    runRight() { return this.#finish(); }
}
"#;
    let (nodes, edges) = graph(&[(file, source)]);
    let left = declaration(&nodes, file, source, "#finish() { return 1; }");
    let right = declaration(&nodes, file, source, "#finish() { return 2; }");
    let public = declaration(&nodes, file, source, "finish() { return 3; }");
    assert_private_class_identity(
        &nodes,
        left,
        file,
        source,
        "Left",
        "#finish() { return 1; }",
    );
    assert_private_class_identity(
        &nodes,
        right,
        file,
        source,
        "Right",
        "#finish() { return 2; }",
    );
    assert_ne!(left.id, right.id);
    assert_ne!(left.id, public.id);
    exact_calls(&nodes, &edges, function(&nodes, file, "runLeft"), &[left]);
    exact_calls(&nodes, &edges, function(&nodes, file, "runRight"), &[right]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, file, "runPublic"),
        &[public],
    );
}

#[test]
fn nested_named_function_expression_self_name_does_not_leak_to_its_enclosing_body() {
    let file = "js/nested_private_name.js";
    let source = r#"
function inner() { return 7; }
function host() {
    const outer = function inner(count) { return count ? inner(count - 1) : 0; };
    return inner();
}
"#;
    let (nodes, edges) = graph(&[(file, source)]);
    let global = declaration(&nodes, file, source, "function inner() { return 7; }");
    let text = "function inner(count) { return count ? inner(count - 1) : 0; }";
    let start = source.find(text).unwrap() as u32;
    let expressions: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.start_byte == Some(start)
                && node.end_byte == Some(start + text.len() as u32)
        })
        .collect();
    assert_eq!(
        expressions.len(),
        1,
        "expected the exact nested expression declaration: {nodes:#?}"
    );
    let expression = expressions[0];
    assert_ne!(global.id, expression.id);
    exact_calls(&nodes, &edges, expression, &[expression]);
    exact_calls(&nodes, &edges, function(&nodes, file, "host"), &[global]);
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
    let source = r#"import { convert as selected } from 'vendor'; export function run() { return selected(); }"#;
    (
        graph_with_facts(&[
            ("missing_consumer.js", source),
            (
                "missing_decoys.js",
                r#"export function convert() { return 1; } export function selected() { return 2; }"#,
            ),
        ]),
        source,
    )
}

#[test]
fn missing_import_alias_usage_links_its_source_binding_without_decoy_capture() {
    let (built, source) = missing_import_fixture();
    let file = "missing_consumer.js";
    let binding = import_binding(&built.nodes, file, source, r#"convert as selected"#);
    let caller = function(&built.nodes, file, "run");
    let (_, edges) = graph_from_call_sites(&built, file, &[source.find("selected()").unwrap()]);
    let decoys: std::collections::BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with("missing_decoys.js"))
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
        "missing_consumer.js",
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
    let file = "alias_shadow.js";
    let source = r#"import { convert as selected } from 'vendor'; function shadowed(selected) { return selected(1); } function restored() { return selected(2); }"#;
    let built = graph_with_facts(&[(file, source)]);
    let binding = import_binding(&built.nodes, file, source, "convert as selected");
    let shadowed = function(&built.nodes, file, "shadowed");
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
        function(&built.nodes, file, "restored"),
        binding,
    );
}

#[test]
fn original_declaration_survives_two_reexport_aliases_and_a_local_alias() {
    let file = "chain/client.js";
    let source =
        "import { routed as invoke } from './index.js'; function run() { return invoke(); }";
    let built = graph_with_facts(&[
        ("chain/leaf.js", "export function finish() { return 1; }"),
        (
            "chain/middle.js",
            "export { finish as selected } from './leaf.js';",
        ),
        (
            "chain/index.js",
            "export { selected as routed } from './middle.js';",
        ),
        (
            "chain/decoys.js",
            "export function finish() { return 2; } export function selected() { return 3; } export function routed() { return 4; } export function invoke() { return 5; }",
        ),
        (file, source),
    ]);
    let decoys: std::collections::BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with("chain/decoys.js"))
        })
        .map(|node| node.id)
        .collect();
    assert_eq!(
        decoys.len(),
        4,
        "original and every intermediate/local alias decoy must exist"
    );
    let target = declaration(
        &built.nodes,
        "chain/leaf.js",
        "export function finish() { return 1; }",
        "function finish() { return 1; }",
    );
    let site = source.find("invoke()").unwrap();
    let (nodes, edges) = graph_from_call_sites(&built, file, &[site]);
    exact_calls(&nodes, &edges, function(&nodes, file, "run"), &[target]);
    let binding = import_binding(&built.nodes, file, source, "routed as invoke");
    import_usage_at(
        &built,
        file,
        source,
        "invoke()",
        function(&built.nodes, file, "run"),
        binding,
    );
}

fn unresolved_barrel_must_not_capture_decoys(files: &[(&str, &str)]) {
    let file = "barrel/client.js";
    let source =
        "import { selected as invoke } from './index.js'; function run() { return invoke(); }";
    let decoy = "export function convert() { return 1; } export function selected() { return 2; } export function invoke() { return 3; }";
    let mut inputs = files.to_vec();
    inputs.extend([(file, source), ("barrel/decoys.js", decoy)]);
    let built = graph_with_facts(&inputs);
    let caller = function(&built.nodes, file, "run");
    let binding = import_binding(&built.nodes, file, source, "selected as invoke");
    let site = source.find("invoke()").unwrap();
    let facts = call_facts_at(&built, file, site);
    assert_eq!(facts.len(), 1);
    assert!(!facts[0].indirect_call);
    assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
    let (_, edges) = graph_from_call_sites(&built, file, &[site]);
    let decoys: std::collections::BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with("barrel/decoys.js"))
        })
        .map(|node| node.id)
        .collect();
    assert_eq!(decoys.len(), 3);
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == caller.id
            && decoys.contains(&edge.to)),
        "unresolved reexport captured an unrelated original/alias declaration: {edges:#?}"
    );
    import_usage_at(&built, file, source, "invoke()", caller, binding);
}

#[test]
fn missing_reexport_destination_keeps_import_usage_without_sibling_capture() {
    unresolved_barrel_must_not_capture_decoys(&[(
        "barrel/index.js",
        "export { convert as selected } from './absent.js';",
    )]);
}

#[test]
fn cyclic_reexports_without_a_terminal_declaration_do_not_capture_siblings() {
    // Intentionally unresolved at module linking: this cycle provides no actual
    // declaration. Syntax acceptance does not claim the modules can execute.
    unresolved_barrel_must_not_capture_decoys(&[
        (
            "barrel/index.js",
            "export { convert as selected } from './cycle.js';",
        ),
        (
            "barrel/cycle.js",
            "export { selected as convert } from './index.js';",
        ),
    ]);
}

mod receiver_binding_contract {
    use super::*;

    fn exact_declarations(built: &AcceptanceGraph, functions: &[&Node], classes: usize) {
        let actual: std::collections::BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.id)
            .collect();
        let expected: std::collections::BTreeSet<_> =
            functions.iter().map(|node| node.id).collect();
        assert_eq!(
            actual, expected,
            "retain exactly the source callable inventory"
        );
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Class)
                .count(),
            classes,
            "retain exactly the source class inventory"
        );
    }

    fn source_call(built: &AcceptanceGraph, file: &str, source: &str, text: &str, caller: &Node) {
        let start = source.rfind(text).expect("source call expression");
        let facts = call_facts_for_span(built, file, start, start + text.len());
        assert_eq!(
            facts.len(),
            1,
            "retain the original member/free call: {facts:#?}"
        );
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        assert_eq!(call_facts_at(built, file, start).len(), 1);
    }

    #[test]
    fn unknown_receiver_does_not_call_same_file_free_function() {
        let file = "receiver/same_file.js";
        let source = "function convert() { return 1; } function run(receiver) { return receiver.convert(); }";
        let built = graph_with_facts(&[(file, source)]);
        let caller = function(&built.nodes, file, "run");
        let decoy = function(&built.nodes, file, "convert");
        exact_declarations(&built, &[caller, decoy], 0);
        source_call(&built, file, source, "receiver.convert()", caller);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn unknown_receiver_does_not_call_cross_file_free_function() {
        let file = "receiver/cross_file.js";
        let source = "export function run(receiver) { return receiver.convert(); }";
        let built = graph_with_facts(&[
            (file, source),
            (
                "receiver/unrelated.js",
                "export function convert() { return 1; }",
            ),
        ]);
        let caller = function(&built.nodes, file, "run");
        let decoy = function(&built.nodes, "receiver/unrelated.js", "convert");
        exact_declarations(&built, &[caller, decoy], 0);
        source_call(&built, file, source, "receiver.convert()", caller);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn unknown_receiver_does_not_call_foreign_language_function() {
        let file = "receiver/foreign.js";
        let source = "export function run(receiver) { return receiver.convert(); }";
        let built = graph_with_facts(&[
            (file, source),
            ("receiver/unrelated.py", "def convert():\n    return 1\n"),
        ]);
        let caller = function(&built.nodes, file, "run");
        let decoy = function(&built.nodes, "receiver/unrelated.py", "convert");
        exact_declarations(&built, &[caller, decoy], 0);
        source_call(&built, file, source, "receiver.convert()", caller);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn unknown_receiver_does_not_call_unrelated_class_method() {
        let file = "receiver/unrelated_class.js";
        let source = "class Unrelated { convert() { return 1; } } function run(receiver) { return receiver.convert(); }";
        let built = graph_with_facts(&[(file, source)]);
        let caller = function(&built.nodes, file, "run");
        let decoy = declaration(&built.nodes, file, source, "convert() { return 1; }");
        exact_declarations(&built, &[caller, decoy], 1);
        source_call(&built, file, source, "receiver.convert()", caller);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn concrete_class_receiver_keeps_only_its_method_with_free_function_decoy() {
        let file = "receiver/concrete.js";
        let source = "class Concrete { convert() { return 1; } } function convert() { return 2; } function run() { const receiver = new Concrete(); return receiver.convert(); }";
        let built = graph_with_facts(&[(file, source)]);
        let caller = function(&built.nodes, file, "run");
        let target = declaration(&built.nodes, file, source, "convert() { return 1; }");
        let decoy = declaration(
            &built.nodes,
            file,
            source,
            "function convert() { return 2; }",
        );
        exact_declarations(&built, &[caller, target, decoy], 1);
        source_call(&built, file, source, "receiver.convert()", caller);
        exact_calls(&built.nodes, &built.edges, caller, &[target]);
    }

    #[test]
    fn genuine_free_and_namespace_import_calls_keep_exact_targets() {
        let file = "receiver/qualified.js";
        let source = "import * as operations from './operations.js'; function convert() { return 2; } function helper() { return 3; } export function run() { return helper() + operations.convert(); }";
        let built = graph_with_facts(&[
            (file, source),
            (
                "receiver/operations.js",
                "export function convert() { return 1; }",
            ),
        ]);
        let caller = function(&built.nodes, file, "run");
        let helper = function(&built.nodes, file, "helper");
        let target = function(&built.nodes, "receiver/operations.js", "convert");
        let decoy = function(&built.nodes, file, "convert");
        exact_declarations(&built, &[caller, helper, target, decoy], 0);
        source_call(&built, file, source, "helper()", caller);
        source_call(&built, file, source, "operations.convert()", caller);
        exact_calls(&built.nodes, &built.edges, caller, &[helper, target]);
        for (text, expected) in [("helper()", helper), ("operations.convert()", target)] {
            let (nodes, edges) =
                graph_from_call_sites(&built, file, &[source.rfind(text).unwrap()]);
            exact_calls(&nodes, &edges, caller, &[expected]);
        }
    }
}
