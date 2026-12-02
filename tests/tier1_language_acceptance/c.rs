//! C feature contracts beyond the inspected plugin unit/depth tests, ecommerce
//! count floors, callable prototype identity, and shared lexical-target fixtures.
//! Existing tests cover include normalization, basic fields/typedefs, prototypes,
//! direct/indirect call presence, static visibility, and grammar handler dispatch.
//! These gaps assert materialized endpoints across translation units, C's separate
//! tag/label namespaces, loop-local callback bindings, member callback isolation,
//! compound literals, and pointer-return declarator spans. Preprocessor expansion
//! and unknowable callback destinations are deliberately outside these contracts.
use super::*;
use std::collections::BTreeSet;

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
    assert_eq!(matches.len(), 1, "expected one {file}:{name}: {matches:?}");
    matches[0]
}

fn exact_calls(edges: &[Edge], caller: &Node, expected: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(|node| node.id).collect(),
        "wrong call targets for {:?}",
        caller.qualified_name
    );
}

fn has_call(edges: &[Edge], caller: &Node, callee: &Node) -> bool {
    edges.iter().any(|edge| {
        edge.edge_type == EdgeType::Calls && edge.from == caller.id && edge.to == callee.id
    })
}

#[test]
fn static_same_stem_translation_units_keep_private_call_targets_separate() {
    // Same basename and same function name are both intentional collisions.
    let (nodes, edges) = graph(&[
        (
            "left/unit.c",
            "static int normalize(void) { return 1; } int left(void) { return normalize(); }",
        ),
        (
            "right/unit.c",
            "static int normalize(void) { return 2; } int right(void) { return normalize(); }",
        ),
    ]);
    let left = function(&nodes, "left/unit.c", "normalize");
    let right = function(&nodes, "right/unit.c", "normalize");
    assert_ne!(left.id, right.id, "internal-linkage functions collapsed");
    exact_calls(&edges, function(&nodes, "left/unit.c", "left"), &[left]);
    exact_calls(&edges, function(&nodes, "right/unit.c", "right"), &[right]);
}

#[test]
fn for_initializer_callback_binding_shadows_only_inside_its_loop() {
    let source = r#"
int helper(void) { return 1; }
int shadowed(int (*callback)(void)) {
    for (int (*helper)(void) = callback; helper; helper = 0) {
        helper();
    }
    return 0;
}
int restored(int (*callback)(void)) {
    for (int (*helper)(void) = callback; helper; helper = 0) {
        int value = helper();
        (void)value;
    }
    return helper();
}
"#;
    let built = graph_with_facts(&[("loop.c", source)]);
    let (nodes, edges) = (built.nodes.clone(), built.edges.clone());
    let helper = function(&nodes, "loop.c", "helper");
    assert!(
        !has_call(&edges, function(&nodes, "loop.c", "shadowed"), helper),
        "loop-local callback must not call the unrelated file-scope helper"
    );
    assert!(
        has_call(&edges, function(&nodes, "loop.c", "restored"), helper),
        "for-initializer scope must end before the following statement"
    );
    prove_site(
        &built,
        "loop.c",
        source,
        ("        helper();", "helper()", true),
        (function(&nodes, "loop.c", "shadowed"), &[]),
    );
    prove_site(
        &built,
        "loop.c",
        source,
        ("int value = helper();", "helper()", true),
        (function(&nodes, "loop.c", "restored"), &[]),
    );
    prove_site(
        &built,
        "loop.c",
        source,
        ("return helper();", "helper()", false),
        (function(&nodes, "loop.c", "restored"), &[helper]),
    );
}

#[test]
fn function_pointer_member_never_binds_a_same_named_global_function() {
    let (nodes, edges) = graph(&[(
        "callbacks.c",
        r#"
struct Operations { int (*finish)(void); };
int finish(void) { return 1; }
int dispatch(struct Operations *ops) { return ops->finish(); }
int direct(void) { return finish(); }
"#,
    )]);
    let finish = function(&nodes, "callbacks.c", "finish");
    assert!(
        !has_call(&edges, function(&nodes, "callbacks.c", "dispatch"), finish),
        "unknown callback field cannot resolve by its final identifier alone"
    );
    exact_calls(&edges, function(&nodes, "callbacks.c", "dispatch"), &[]);
    exact_calls(&edges, function(&nodes, "callbacks.c", "direct"), &[finish]);
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "finish")
            .count(),
        1,
        "callback member declarator invented a function declaration"
    );
}

#[test]
fn struct_tag_namespace_does_not_hide_an_ordinary_function_name() {
    let (nodes, edges) = graph(&[(
        "tags.c",
        r#"
struct record { int value; };
int record(void) { return 7; }
int run(void) {
    struct record item = { .value = record() };
    return item.value;
}
"#,
    )]);
    let tag = nodes
        .iter()
        .find(|node| node.name.as_str() == "record" && node.node_type == NodeType::Struct)
        .expect("struct tag record");
    let ordinary = function(&nodes, "tags.c", "record");
    assert_ne!(
        tag.id, ordinary.id,
        "C tag and ordinary namespaces collapsed"
    );
    exact_calls(&edges, function(&nodes, "tags.c", "run"), &[ordinary]);
}

#[test]
fn label_namespace_does_not_shadow_an_ordinary_function() {
    let (nodes, edges) = graph(&[(
        "labels.c",
        r#"
int finish(void) { return 1; }
int run(void) {
    goto finish;
finish:
    return finish();
}
"#,
    )]);
    exact_calls(
        &edges,
        function(&nodes, "labels.c", "run"),
        &[function(&nodes, "labels.c", "finish")],
    );
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .count(),
        2,
        "label must not become a second callable declaration"
    );
}

#[test]
fn designated_compound_literal_calls_stay_with_the_enclosing_function() {
    let (nodes, edges) = graph(&[(
        "compound.c",
        r#"
struct Point { int x; int y; };
int build(void) { return 1; }
int consume(struct Point point) { return point.x; }
int run(void) { return consume((struct Point){ .y = 0, .x = build() }); }
"#,
    )]);
    exact_calls(
        &edges,
        function(&nodes, "compound.c", "run"),
        &[
            function(&nodes, "compound.c", "consume"),
            function(&nodes, "compound.c", "build"),
        ],
    );
    exact_calls(&edges, function(&nodes, "compound.c", "consume"), &[]);
}

#[test]
fn pointer_return_declarator_keeps_identifier_and_declaration_byte_spans() {
    let source = "/* café 🐈 */\nint value;\nint *make(void) { return &value; }\nint run(void) { const char *text = \"make(); int phantom(void) {}\"; /* make(); */ (void)text; return *make(); }\n";
    let (nodes, edges) = graph(&[("pointer.c", source)]);
    let make = function(&nodes, "pointer.c", "make");
    let start = make.start_byte.expect("function declaration start") as usize;
    let end = make.end_byte.expect("function declaration end") as usize;
    assert_eq!(&source[start..end], "int *make(void) { return &value; }");
    let (relative, length) = make
        .name_span_overflow
        .map(|(relative, length)| (relative as usize, length as usize))
        .unwrap_or_else(|| {
            (
                make.name_rel_offset.expect("identifier offset") as usize,
                make.name_token_len
                    .map(usize::from)
                    .unwrap_or(make.name.len()),
            )
        });
    assert_eq!(&source[start + relative..start + relative + length], "make");
    assert!(start + relative + length <= end);
    exact_calls(&edges, function(&nodes, "pointer.c", "run"), &[make]);
    assert!(
        !nodes.iter().any(|node| node.name.as_str() == "phantom"),
        "function-looking string text cannot create declarations"
    );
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
fn computed_callback_receiver_preserves_its_known_operand_call() {
    let source = r#"
struct Operations { int (*finish)(void); };
int finish(void) { return 1; }
struct Operations *selected(struct Operations *ops) { return ops; }
int dispatch(struct Operations *ops) { return selected(ops)->finish(); }
"#;
    let built = graph_with_facts(&[("computed.c", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let caller = function(nodes, "computed.c", "dispatch");
    let selected = function(nodes, "computed.c", "selected");
    exact_calls(edges, caller, &[selected]);
    exact_calls(edges, selected, &[]);
    // The nested calls share their starting byte, so distinguish full spans.
    let start = source.find("selected(ops)->finish()").unwrap();
    for (text, indirect, targets) in [
        ("selected(ops)", false, vec![selected.id]),
        ("selected(ops)->finish()", true, vec![]),
    ] {
        let facts = call_facts_for_span(&built, "computed.c", start, start + text.len());
        assert_eq!(
            facts.len(),
            1,
            "missing native call {text}: {facts:#?}; same-start facts: {:#?}",
            call_facts_at(&built, "computed.c", start)
        );
        assert_eq!(facts[0].indirect_call, indirect);
        let (_, site_edges) =
            graph_from_call_spans(&built, "computed.c", &[(start, start + text.len())]);
        let actual: BTreeSet<_> = site_edges
            .iter()
            .filter(|e| e.edge_type == EdgeType::Calls && e.from == caller.id)
            .map(|e| e.to)
            .collect();
        assert_eq!(
            actual,
            targets.into_iter().collect(),
            "wrong computed receiver call {text}"
        );
    }
}
