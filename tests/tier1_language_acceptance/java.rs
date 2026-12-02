//! Audited Java depth tests (interface constants, inheritance, call presence),
//! java_langfeatures (generic/throws metadata, lambdas, class FQNs), callable
//! identity migration (overload signatures), and shared field/MRO regressions.
//! Gaps below require exact semantic endpoints: static imports, interface diamonds,
//! explicit default dispatch, receiver shadowing, generic calls, overload selection,
//! catch scope, and text-block isolation. Failures remain required.
use super::*;

fn function<'a>(nodes: &'a [Node], qualified: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|n| {
            n.node_type == NodeType::Function && n.qualified_name.as_deref() == Some(qualified)
        })
        .collect();
    assert_eq!(found.len(), 1, "expected unique {qualified}: {nodes:#?}");
    found[0]
}

fn declaration<'a>(nodes: &'a [Node], qualified: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|n| {
            n.node_type != NodeType::Function && n.qualified_name.as_deref() == Some(qualified)
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected unique type {qualified}: {nodes:#?}"
    );
    found[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &Node, expected: &[&Node]) {
    let actual: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Calls && e.from == caller.id)
        .map(|e| e.to)
        .collect();
    let expected: std::collections::BTreeSet<_> = expected.iter().map(|n| n.id).collect();
    assert_eq!(
        actual, expected,
        "wrong callees for {:?}; nodes={nodes:#?}; edges={edges:#?}",
        caller.qualified_name
    );
}

#[test]
fn explicit_static_import_selects_its_package_despite_same_named_decoy() {
    let (nodes, edges) = graph(&[
        (
            "left/Tools.java",
            "package left; public class Tools { public static void finish() {} }",
        ),
        (
            "right/Tools.java",
            "package right; public class Tools { public static void finish() {} }",
        ),
        (
            "app/Runner.java",
            "package app; import static left.Tools.finish; public class Runner { public void run() { finish(); } }",
        ),
    ]);
    let selected = function(&nodes, "left.Tools.finish");
    let decoy = function(&nodes, "right.Tools.finish");
    assert_ne!(selected.id, decoy.id);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "app.Runner.run"),
        &[selected],
    );
}

#[test]
fn interface_diamond_preserves_each_direct_inheritance_edge() {
    let (nodes, edges) = graph(&[(
        "api/Diamond.java",
        r#"
package api;
interface Root { void run(); }
interface Left extends Root {}
interface Right extends Root {}
interface Leaf extends Left, Right {}
final class Worker implements Leaf { public void run() {} }
"#,
    )]);
    let expected: std::collections::BTreeSet<_> = [
        ("api.Left", "api.Root", EdgeType::Extends),
        ("api.Right", "api.Root", EdgeType::Extends),
        ("api.Leaf", "api.Left", EdgeType::Extends),
        ("api.Leaf", "api.Right", EdgeType::Extends),
        ("api.Worker", "api.Leaf", EdgeType::Implements),
    ]
    .into_iter()
    .map(|(from, to, kind)| {
        (
            declaration(&nodes, from).id,
            declaration(&nodes, to).id,
            format!("{kind:?}"),
        )
    })
    .collect();
    let actual: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|e| matches!(e.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|e| (e.from, e.to, format!("{:?}", e.edge_type)))
        .collect();
    assert_eq!(
        actual, expected,
        "incorrect direct interface hierarchy: {nodes:#?}"
    );
}

#[test]
fn qualified_interface_super_selects_the_named_default_implementation() {
    let (nodes, edges) = graph(&[(
        "Defaults.java",
        r#"
interface Left { default int value() { return 1; } }
interface Right { default int value() { return 2; } }
class Choice implements Left, Right {
    public int value() { return Left.super.value(); }
    int rightValue() { return Right.super.value(); }
}
"#,
    )]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Choice.value"),
        &[function(&nodes, "Left.value")],
    );
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Choice.rightValue"),
        &[function(&nodes, "Right.value")],
    );
}

#[test]
fn parameter_receiver_shadowing_does_not_override_explicit_this_field() {
    let (nodes, edges) = graph(&[(
        "Shadow.java",
        r#"
class FieldTarget { void finish() {} }
class ParameterTarget { void finish() {} }
class Shadow {
    FieldTarget receiver;
    void parameter(ParameterTarget receiver) { receiver.finish(); }
    void field(ParameterTarget receiver) { this.receiver.finish(); }
}
"#,
    )]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Shadow.parameter"),
        &[function(&nodes, "ParameterTarget.finish")],
    );
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Shadow.field"),
        &[function(&nodes, "FieldTarget.finish")],
    );
}

#[test]
fn generic_method_is_one_declaration_and_keeps_explicit_type_argument_call() {
    let source = r#"
class Generic {
    static <T> T select(T first, T second) { return first; }
    String run() { return Generic.<String>select("left", "right"); }
    static <U> U forward(U value) { return Generic.select(value, value); }
}
"#;
    let built = graph_with_facts(&[("Generic.java", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let target = signature_source(
        nodes,
        "Generic.java",
        source,
        "static <T> T select(T first, T second)",
    );
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "select")
            .count(),
        1
    );
    assert_eq!(
        built
            .extractions
            .iter()
            .flat_map(|file| &file.relations)
            .filter(|relation| relation.relation_type == rgctl_plugin_api::RelationType::Calls)
            .count(),
        2,
        "both source-written generic call sites must survive extraction"
    );
    signature_site(
        &built,
        "Generic.java",
        source,
        (
            "Generic.<String>select(\"left\", \"right\")",
            "Generic.<String>select(\"left\", \"right\")",
        ),
        (function(nodes, "Generic.run"), &[target]),
    );
    signature_site(
        &built,
        "Generic.java",
        source,
        (
            "Generic.select(value, value)",
            "Generic.select(value, value)",
        ),
        (function(nodes, "Generic.forward"), &[target]),
    );
    // Java generic instantiation does not create a new source declaration.
    let select = function(nodes, "Generic.select");
    assert_eq!(select.identity_discriminator(), Some("(T,T)"));
    exact_calls(nodes, edges, function(nodes, "Generic.run"), &[select]);
    exact_calls(nodes, edges, select, &[]);
    exact_calls(nodes, edges, function(nodes, "Generic.forward"), &[select]);
}

#[test]
fn exact_arity_overload_wins_over_varargs_and_varargs_handles_extra_arguments() {
    let source = r#"
class Overloads {
    static void finish() {}
    static void finish(String... values) {}
    void empty() { finish(); }
    void many() { finish("a", "b"); }
}
"#;
    let built = graph_with_facts(&[("Overloads.java", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let variants: Vec<_> = nodes
        .iter()
        .filter(|n| {
            n.node_type == NodeType::Function
                && n.qualified_name.as_deref() == Some("Overloads.finish")
        })
        .collect();
    assert_eq!(
        variants.len(),
        2,
        "overload declarations collapsed: {nodes:#?}"
    );
    let empty = variants
        .iter()
        .find(|n| n.identity_discriminator() == Some("()"))
        .expect("zero-arity overload");
    let varargs = variants
        .iter()
        .find(|n| n.identity_discriminator() == Some("(String[])"))
        .expect("varargs overload");
    assert_ne!(empty.id, varargs.id);
    let source_empty = signature_source(nodes, "Overloads.java", source, "static void finish() {}");
    let source_varargs = signature_source(
        nodes,
        "Overloads.java",
        source,
        "static void finish(String... values)",
    );
    assert_eq!(source_empty.id, empty.id);
    assert_eq!(source_varargs.id, varargs.id);
    signature_site(
        &built,
        "Overloads.java",
        source,
        ("void empty() { finish(); }", "finish()"),
        (function(nodes, "Overloads.empty"), &[source_empty]),
    );
    signature_site(
        &built,
        "Overloads.java",
        source,
        ("finish(\"a\", \"b\")", "finish(\"a\", \"b\")"),
        (function(nodes, "Overloads.many"), &[source_varargs]),
    );
    exact_calls(nodes, edges, function(nodes, "Overloads.empty"), &[*empty]);
    exact_calls(nodes, edges, function(nodes, "Overloads.many"), &[*varargs]);
}

#[test]
fn catch_parameter_shadowing_ends_before_the_following_statement() {
    let source = r#"
class Failure extends Exception { void finish() {} }
class FieldError { void finish() {} }
class CatchScope {
    FieldError error;
    void caught() {
        try { throw new Failure(); } catch (Failure error) { error.finish(); }
    }
    void after() {
        try { throw new Failure(); } catch (Failure error) {}
        error.finish();
    }
}
"#;
    let built = graph_with_facts(&[("CatchScope.java", source)]);
    let (nodes, edges) = (built.nodes.clone(), built.edges.clone());
    // Constructor calls are independent of the receiver-shadowing contract.
    let target_ids: std::collections::BTreeSet<_> = [
        function(&nodes, "Failure.finish").id,
        function(&nodes, "FieldError.finish").id,
    ]
    .into_iter()
    .collect();
    for (caller, target) in [
        ("CatchScope.caught", "Failure.finish"),
        ("CatchScope.after", "FieldError.finish"),
    ] {
        let caller = function(&nodes, caller);
        let actual: std::collections::BTreeSet<_> = edges
            .iter()
            .filter(|e| {
                e.edge_type == EdgeType::Calls && e.from == caller.id && target_ids.contains(&e.to)
            })
            .map(|e| e.to)
            .collect();
        assert_eq!(
            actual,
            std::collections::BTreeSet::from([function(&nodes, target).id]),
            "catch receiver scope: {nodes:#?}; {edges:#?}"
        );
    }
    prove_site(
        &built,
        "CatchScope.java",
        source,
        (
            "catch (Failure error) { error.finish(); }",
            "error.finish()",
            false,
        ),
        (
            function(&nodes, "CatchScope.caught"),
            &[function(&nodes, "Failure.finish")],
        ),
    );
    prove_site(
        &built,
        "CatchScope.java",
        source,
        ("        error.finish();", "error.finish()", false),
        (
            function(&nodes, "CatchScope.after"),
            &[function(&nodes, "FieldError.finish")],
        ),
    );
}

#[test]
fn text_block_comments_and_ordinary_strings_cannot_create_calls() {
    let (nodes, edges) = graph(&[(
        "Literals.java",
        r#"class Literals {
    static void phantom() {}
    static void real() {}
    void run() {
        String ordinary = "phantom()";
        String block = """
            phantom(); class Fake { void invented() {} }
            """;
        // phantom();
        /* phantom(); */
        real();
    }
}
"#,
    )]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Literals.run"),
        &[function(&nodes, "Literals.real")],
    );
    assert!(
        !nodes
            .iter()
            .any(|n| matches!(n.name.as_str(), "Fake" | "invented")),
        "declarations invented from text block: {nodes:#?}"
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
fn catch_binding_drives_field_references_and_argument_types_without_hiding_methods() {
    let source = r#"
class Failure extends Exception { int marker; }
class FieldValue { int marker; }
class ReceiverFacts {
    FieldValue error;
    static void consume(Failure value) {}
    static void consume(FieldValue value) {}
    void error() {}
    int caught() {
        try { throw new Failure(); }
        catch (Failure error) { consume(error); error(); return error.marker; }
    }
    int after() {
        try { throw new Failure(); } catch (Failure error) {}
        consume(error); error(); return error.marker;
    }
}
"#;
    let built = graph_with_facts(&[("ReceiverFacts.java", source)]);
    let nodes = &built.nodes;
    let overload = |text: &str| {
        let matches: Vec<_> = nodes
            .iter()
            .filter(|n| {
                n.node_type == NodeType::Function
                    && n.name.as_str() == "consume"
                    && n.start_byte.zip(n.end_byte).is_some_and(|(a, b)| {
                        source
                            .get(a as usize..b as usize)
                            .is_some_and(|s| s.contains(text))
                    })
            })
            .collect();
        assert_eq!(matches.len(), 1, "missing overload {text}");
        matches[0]
    };
    let caught_consume = overload("consume(Failure");
    let after_consume = overload("consume(FieldValue");
    assert_ne!(caught_consume.id, after_consume.id);
    let bare_method = function(nodes, "ReceiverFacts.error");
    let field_ids = std::collections::BTreeSet::from([
        declaration(nodes, "Failure.marker").id,
        declaration(nodes, "FieldValue.marker").id,
    ]);
    let call_ids =
        std::collections::BTreeSet::from([caught_consume.id, after_consume.id, bare_method.id]);
    for (name, consume, field, marker) in [
        (
            "ReceiverFacts.caught",
            caught_consume,
            "Failure.marker",
            "catch (Failure error) { consume(error);",
        ),
        (
            "ReceiverFacts.after",
            after_consume,
            "FieldValue.marker",
            "        consume(error);",
        ),
    ] {
        let caller = function(nodes, name);
        // Constructor traffic is unrelated; keep both overloads in the collision set.
        let actual: std::collections::BTreeSet<_> = built
            .edges
            .iter()
            .filter(|e| {
                e.edge_type == EdgeType::Calls && e.from == caller.id && call_ids.contains(&e.to)
            })
            .map(|e| e.to)
            .collect();
        assert_eq!(
            actual,
            std::collections::BTreeSet::from([consume.id, bare_method.id])
        );
        let refs: std::collections::BTreeSet<_> = built
            .edges
            .iter()
            .filter(|e| {
                e.edge_type == EdgeType::References
                    && e.from == caller.id
                    && field_ids.contains(&e.to)
            })
            .map(|e| e.to)
            .collect();
        assert_eq!(
            refs,
            std::collections::BTreeSet::from([declaration(nodes, field).id]),
            "wrong field binding for {name}"
        );
        prove_site(
            &built,
            "ReceiverFacts.java",
            source,
            (marker, "consume(error)", false),
            (caller, &[consume]),
        );
    }
}

#[test]
fn catch_receiver_scope_survives_instance_initializer_call_buffering() {
    let source = r#"
class Failure extends Exception { void finish() {} }
class FieldError { void finish() {} }
class InitCaught {
    FieldError error;
    { try { throw new Failure(); } catch (Failure error) { error.finish(); } }
}
class InitAfter {
    FieldError error;
    { try { throw new Failure(); } catch (Failure error) {} error.finish(); }
}
"#;
    let built = graph_with_facts(&[("Initializers.java", source)]);
    let nodes = &built.nodes;
    let caught = function(nodes, "InitCaught.<instanceinit>");
    let after = function(nodes, "InitAfter.<instanceinit>");
    let failure = function(nodes, "Failure.finish");
    let field = function(nodes, "FieldError.finish");
    let targets = std::collections::BTreeSet::from([failure.id, field.id]);
    for (caller, expected) in [(caught, failure), (after, field)] {
        let actual: std::collections::BTreeSet<_> = built
            .edges
            .iter()
            .filter(|e| {
                e.edge_type == EdgeType::Calls && e.from == caller.id && targets.contains(&e.to)
            })
            .map(|e| e.to)
            .collect();
        assert_eq!(actual, std::collections::BTreeSet::from([expected.id]));
    }
    prove_site(
        &built,
        "Initializers.java",
        source,
        (
            "catch (Failure error) { error.finish(); }",
            "error.finish()",
            false,
        ),
        (caught, &[failure]),
    );
    prove_site(
        &built,
        "Initializers.java",
        source,
        (
            "catch (Failure error) {} error.finish();",
            "error.finish()",
            false,
        ),
        (after, &[field]),
    );
}

// Source spans select declarations independently of display signature spelling.
fn signature_source<'a>(nodes: &'a [Node], file: &str, source: &str, prefix: &str) -> &'a Node {
    assert_eq!(
        source.matches(prefix).count(),
        1,
        "unique declaration marker"
    );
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
                    .zip(node.end_byte)
                    .and_then(|(start, end)| source.get(start as usize..end as usize))
                    .is_some_and(|body| body.trim_start().starts_with(prefix))
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected source declaration {prefix}: {nodes:#?}"
    );
    matches[0]
}

fn signature_site(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    (marker, invocation): (&str, &str),
    (caller, expected): (&Node, &[&Node]),
) {
    assert_eq!(
        source.matches(marker).count(),
        1,
        "unique invocation marker"
    );
    assert_eq!(
        marker.matches(invocation).count(),
        1,
        "unique invocation in marker"
    );
    let at = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    let facts = call_facts_at(built, file, at);
    assert_eq!(
        facts.len(),
        1,
        "retain one original native call at {marker}: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller
            .qualified_name
            .as_deref()
            .unwrap_or(caller.name.as_str()),
        "native call owner"
    );
    assert!(
        !facts[0].indirect_call,
        "known declaration call became an unknown value"
    );
    let (_, edges) = graph_from_call_sites(built, file, &[at]);
    let actual: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(|target| target.id).collect(),
        "wrong isolated source call at {marker}: {edges:#?}"
    );
}

#[test]
fn generic_inference_preserves_declarations_and_respects_owner_and_value_arity() {
    let file = "GenericScope.java";
    let source = r#"
class GenericScope {
    static <T> T identity(T value) { return value; }
    static <T> T identity(T first, T second) { return first; }
    String text() { return identity("one"); }
    Integer number() { return identity(2); }
    Object unknownValue(Object value) { return identity(value); }
    Integer other() { return OtherScope.identity(3); }
}
class OtherScope {
    static <T> T identity(T other) { return other; }
}
"#;
    let built = graph_with_facts(&[(file, source)]);
    let target = signature_source(&built.nodes, file, source, "static <T> T identity(T value)");
    let wrong_arity = signature_source(
        &built.nodes,
        file,
        source,
        "static <T> T identity(T first, T second)",
    );
    let other = signature_source(&built.nodes, file, source, "static <T> T identity(T other)");
    let inventory: std::collections::BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name == "identity"
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
        })
        .map(|node| node.id)
        .collect();
    assert_eq!(
        inventory,
        [target.id, wrong_arity.id, other.id].into_iter().collect()
    );
    assert_eq!(inventory.len(), 3, "all owner/arity decoys must exist");
    for (owner, marker, invocation, expected) in [
        (
            "GenericScope.text",
            "identity(\"one\")",
            "identity(\"one\")",
            target,
        ),
        ("GenericScope.number", "identity(2)", "identity(2)", target),
        (
            "GenericScope.unknownValue",
            "identity(value)",
            "identity(value)",
            target,
        ),
        (
            "GenericScope.other",
            "OtherScope.identity(3)",
            "OtherScope.identity(3)",
            other,
        ),
    ] {
        let caller = function(&built.nodes, owner);
        signature_site(
            &built,
            file,
            source,
            (marker, invocation),
            (caller, &[expected]),
        );
        exact_calls(&built.nodes, &built.edges, caller, &[expected]);
    }
    // Additional inferred use sites do not instantiate a new source declaration.
    let expanded = source.replacen(
        "    String text()",
        "    Boolean flag() { return identity(true); }\n    String text()",
        1,
    );
    let (expanded_nodes, _) = graph(&[(file, expanded.as_str())]);
    for (prefix, original) in [
        ("static <T> T identity(T value)", target),
        ("static <T> T identity(T first, T second)", wrong_arity),
        ("static <T> T identity(T other)", other),
    ] {
        assert_eq!(
            signature_source(&expanded_nodes, file, &expanded, prefix).id,
            original.id,
            "inferred calls changed declaration identity"
        );
    }
    assert_eq!(
        expanded_nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "identity")
            .count(),
        3
    );
}

#[test]
fn varargs_required_prefix_and_fixed_arity_have_distinct_applicability() {
    let file = "VarargThresholds.java";
    let source = r#"
class VarargThresholds {
    static int finish(int tag, String one) { return 1; }
    static int finish(int tag, String... rest) { return 2; }
    static int finish(String... rest) { return 3; }
    int none() { return finish(); }
    int prefixOnly() { return finish(1); }
    int fixed() { return finish(1, "one"); }
    int expanded() { return finish(1, "one", "two"); }
    int array(String[] values) { return finish(1, values); }
    int strings() { return finish("one"); }
}
class ThresholdDecoy {
    static int finish(int tag, String... values) { return 4; }
}
"#;
    let built = graph_with_facts(&[(file, source)]);
    let fixed = signature_source(
        &built.nodes,
        file,
        source,
        "static int finish(int tag, String one)",
    );
    let prefix = signature_source(
        &built.nodes,
        file,
        source,
        "static int finish(int tag, String... rest)",
    );
    let strings = signature_source(
        &built.nodes,
        file,
        source,
        "static int finish(String... rest)",
    );
    let decoy = signature_source(
        &built.nodes,
        file,
        source,
        "static int finish(int tag, String... values)",
    );
    let inventory: std::collections::BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name == "finish")
        .map(|node| node.id)
        .collect();
    assert_eq!(
        inventory,
        [fixed.id, prefix.id, strings.id, decoy.id]
            .into_iter()
            .collect()
    );
    assert_eq!(inventory.len(), 4);
    for (method, invocation, expected) in [
        ("none", "finish()", strings),
        ("prefixOnly", "finish(1)", prefix),
        ("fixed", "finish(1, \"one\")", fixed),
        ("expanded", "finish(1, \"one\", \"two\")", prefix),
        ("array", "finish(1, values)", prefix),
        ("strings", "finish(\"one\")", strings),
    ] {
        let caller = function(&built.nodes, &format!("VarargThresholds.{method}"));
        signature_site(
            &built,
            file,
            source,
            (invocation, invocation),
            (caller, &[expected]),
        );
        exact_calls(&built.nodes, &built.edges, caller, &[expected]);
    }
}

#[test]
fn ordinary_arrays_do_not_expand_and_varargs_wait_for_fixed_arity_applicability() {
    let file = "ArrayApplicability.java";
    let source = r#"
class OrdinaryArray {
    static int finish(Object value) { return 1; }
    static int finish(String[] values) { return 2; }
    int singleOrdinary() { return finish("x"); }
    int arrayOrdinary(String[] values) { return finish(values); }
}
class VariableArray {
    static int finish(Object value) { return 3; }
    static int finish(String... values) { return 4; }
    int singleVariable() { return finish("x"); }
    int arrayVariable(String[] values) { return finish(values); }
    int manyVariable() { return finish("x", "y"); }
}
"#;
    let built = graph_with_facts(&[(file, source)]);
    let ordinary_object = signature_source(
        &built.nodes,
        file,
        source,
        "static int finish(Object value) { return 1; }",
    );
    let ordinary_array = signature_source(
        &built.nodes,
        file,
        source,
        "static int finish(String[] values)",
    );
    let variable_object = signature_source(
        &built.nodes,
        file,
        source,
        "static int finish(Object value) { return 3; }",
    );
    let variable_array = signature_source(
        &built.nodes,
        file,
        source,
        "static int finish(String... values)",
    );
    let inventory: std::collections::BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name == "finish")
        .map(|node| node.id)
        .collect();
    assert_eq!(
        inventory,
        [
            ordinary_object.id,
            ordinary_array.id,
            variable_object.id,
            variable_array.id
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(inventory.len(), 4);
    for (owner, marker, invocation, target) in [
        (
            "OrdinaryArray.singleOrdinary",
            "int singleOrdinary() { return finish(\"x\"); }",
            "finish(\"x\")",
            ordinary_object,
        ),
        (
            "OrdinaryArray.arrayOrdinary",
            "int arrayOrdinary(String[] values) { return finish(values); }",
            "finish(values)",
            ordinary_array,
        ),
        (
            "VariableArray.singleVariable",
            "int singleVariable() { return finish(\"x\"); }",
            "finish(\"x\")",
            variable_object,
        ),
        (
            "VariableArray.arrayVariable",
            "int arrayVariable(String[] values) { return finish(values); }",
            "finish(values)",
            variable_array,
        ),
        (
            "VariableArray.manyVariable",
            "finish(\"x\", \"y\")",
            "finish(\"x\", \"y\")",
            variable_array,
        ),
    ] {
        let caller = function(&built.nodes, owner);
        signature_site(
            &built,
            file,
            source,
            (marker, invocation),
            (caller, &[target]),
        );
        exact_calls(&built.nodes, &built.edges, caller, &[target]);
    }
}

mod receiver_binding_contract {
    use super::*;

    fn inventory(built: &AcceptanceGraph, expected: &[&str]) {
        let actual: std::collections::BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.qualified_name.as_deref().unwrap_or(node.name.as_str()))
            .collect();
        assert_eq!(
            actual,
            expected.iter().copied().collect(),
            "preserve source declarations without inventing external receiver methods"
        );
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Function)
                .count(),
            expected.len(),
            "do not hide duplicate callable nodes behind qualified-name set equality"
        );
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        caller: &Node,
        expected: &[&Node],
    ) {
        assert_eq!(source.matches(invocation).count(), 1);
        let start = source.find(invocation).unwrap();
        let span = (start, start + invocation.len());
        let facts = call_facts_for_span(built, file, span.0, span.1);
        assert_eq!(facts.len(), 1, "retain native invocation {invocation}");
        assert_eq!(
            facts[0].from,
            caller
                .qualified_name
                .as_deref()
                .unwrap_or(caller.name.as_str()),
            "retain original native caller"
        );
        let (nodes, edges) = graph_from_call_spans(built, file, &[span]);
        exact_calls(&nodes, &edges, caller, expected);
    }

    fn unresolved_string_receivers(files: &[(&str, &str)], decoy: &str) {
        let built = graph_with_facts(files);
        let (file, source) = files[0];
        let decoys: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Function
                    && node.qualified_name.as_deref().unwrap_or(node.name.as_str()) == decoy
            })
            .collect();
        assert_eq!(decoys.len(), 1, "one exact source decoy {decoy}");
        let decoy = decoys[0];
        inventory(
            &built,
            &[
                "Runner.ordinary",
                "Runner.parenthesized",
                decoy
                    .qualified_name
                    .as_deref()
                    .unwrap_or(decoy.name.as_str()),
            ],
        );
        // java.lang.String supplies length(); its dependency declarations are
        // intentionally absent. Each graph contains exactly one length decoy.
        for (owner, invocation) in [
            ("Runner.ordinary", "text.length()"),
            ("Runner.parenthesized", "(text).length()"),
        ] {
            let caller = function(&built.nodes, owner);
            site(&built, file, source, invocation, caller, &[]);
            exact_calls(&built.nodes, &built.edges, caller, &[]);
        }
    }

    #[test]
    fn external_string_receiver_does_not_call_same_file_static_helper() {
        unresolved_string_receivers(
            &[(
                "Runner.java",
                r#"
class Runner {
    static int length() { return 7; }
    int ordinary(String text) { return text.length(); }
    int parenthesized(String text) { return (text).length(); }
}
"#,
            )],
            "Runner.length",
        );
    }

    #[test]
    fn external_string_receiver_does_not_call_unrelated_same_file_method() {
        unresolved_string_receivers(
            &[(
                "Runner.java",
                r#"
class Other { int length() { return 7; } }
class Runner {
    int ordinary(String text) { return text.length(); }
    int parenthesized(String text) { return (text).length(); }
}
"#,
            )],
            "Other.length",
        );
    }

    #[test]
    fn external_string_receiver_does_not_call_cross_file_static_helper() {
        unresolved_string_receivers(
            &[
                (
                    "Runner.java",
                    r#"
class Runner {
    int ordinary(String text) { return text.length(); }
    int parenthesized(String text) { return (text).length(); }
}
"#,
                ),
                (
                    "Other.java",
                    "class Other { static int length() { return 7; } }",
                ),
            ],
            "Other.length",
        );
    }

    #[test]
    fn external_string_receiver_does_not_call_foreign_c_function() {
        unresolved_string_receivers(
            &[
                (
                    "Runner.java",
                    r#"
class Runner {
    int ordinary(String text) { return text.length(); }
    int parenthesized(String text) { return (text).length(); }
}
"#,
                ),
                ("other.c", "int length(void) { return 7; }"),
            ],
            "other::length",
        );
    }

    #[test]
    fn proven_concrete_receiver_and_real_static_calls_keep_exact_targets() {
        let file = "Concrete.java";
        let source = r#"
class Concrete { int length() { return 1; } }
class Helpers { static int length() { return 2; } }
class Runner {
    int concrete(Concrete receiver) { return receiver.length(); }
    int qualified() { return Helpers.length(); }
    static int local(int ignored) { return 3; }
    int bare() { return local(1); }
}
"#;
        let built = graph_with_facts(&[(file, source)]);
        inventory(
            &built,
            &[
                "Concrete.length",
                "Helpers.length",
                "Runner.concrete",
                "Runner.qualified",
                "Runner.local",
                "Runner.bare",
            ],
        );
        for (owner, invocation, target) in [
            ("Runner.concrete", "receiver.length()", "Concrete.length"),
            ("Runner.qualified", "Helpers.length()", "Helpers.length"),
            ("Runner.bare", "local(1)", "Runner.local"),
        ] {
            let caller = function(&built.nodes, owner);
            let target = function(&built.nodes, target);
            site(&built, file, source, invocation, caller, &[target]);
            exact_calls(&built.nodes, &built.edges, caller, &[target]);
        }
    }

    #[test]
    fn interface_and_bounded_generic_receivers_keep_source_contract_only() {
        let file = "Contract.java";
        let source = r#"
interface Contract { int length(); }
class First implements Contract { public int length() { return 1; } }
class Second implements Contract { public int length() { return 2; } }
class Helpers { static int length() { return 3; } }
class Runner {
    int contract(Contract receiver) { return receiver.length(); }
    <T extends Contract> int bounded(T value) { return value.length(); }
}
"#;
        let built = graph_with_facts(&[(file, source)]);
        inventory(
            &built,
            &[
                "Contract.length",
                "First.length",
                "Second.length",
                "Helpers.length",
                "Runner.contract",
                "Runner.bounded",
            ],
        );
        let contract = function(&built.nodes, "Contract.length");
        for (owner, invocation) in [
            ("Runner.contract", "receiver.length()"),
            ("Runner.bounded", "value.length()"),
        ] {
            let caller = function(&built.nodes, owner);
            site(&built, file, source, invocation, caller, &[contract]);
            exact_calls(&built.nodes, &built.edges, caller, &[contract]);
        }
    }
}
