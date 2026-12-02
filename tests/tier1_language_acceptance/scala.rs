//! Audited Scala plugin/depth/AST tests, correctness-matrix expected facts,
//! callable identity/lexical fixtures, and shared trait MRO tests. Existing
//! coverage pins nested FQNs, basic extends/with relations, literal overloads,
//! ordinary callback shadowing, CFG operands, and inherited dispatch.
//! New exact contracts add generic calls, full trait diamonds, qualified super,
//! renamed imports, match-pattern scope, companion term/type identity, nested
//! definitions, and interpolated versus inert strings. Compiler-generated
//! implicits, macro expansion, and runtime-unknown callbacks are outside these
//! source-level contracts. Required graph failures remain visible.
use super::*;
use std::collections::BTreeSet;

fn method<'a>(nodes: &'a [Node], qualified: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.qualified_name.as_deref() == Some(qualified)
        })
        .collect();
    assert_eq!(found.len(), 1, "expected one {qualified}: {nodes:#?}");
    found[0]
}

fn type_named<'a>(nodes: &'a [Node], name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            matches!(node.node_type, NodeType::Class | NodeType::Interface)
                && node.name.as_str() == name
        })
        .collect();
    assert_eq!(found.len(), 1, "expected one type {name}: {nodes:#?}");
    found[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &Node, targets: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = targets.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "wrong Scala targets for {caller:?}; nodes={nodes:#?}; edges={edges:#?}"
    );
}

fn function_with_body<'a>(nodes: &'a [Node], source: &str, name: &str, text: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == name
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.contains(text))
                    })
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected one {name} containing {text}: {nodes:#?}"
    );
    found[0]
}

// Binding identity comes from the actual source declaration, accepting either a
// whole directive span or its grammar's individual binding/specifier span.
fn import_binding_in_source<'a>(
    nodes: &'a [Node],
    file: &str,
    source: &str,
    text: &str,
    kind: NodeType,
) -> &'a Node {
    assert_eq!(
        source.matches(text).count(),
        1,
        "unique logical import declaration"
    );
    let start = source.find(text).unwrap();
    let end = start + text.len();
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == kind
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node.start_byte.zip(node.end_byte).is_some_and(|(s, e)| {
                    let (s, e) = (s as usize, e as usize);
                    (start <= s && s < e && e <= end)
                        || (s <= start
                            && end <= e
                            && source
                                .get(s..start)
                                .is_some_and(|part| part.trim().is_empty())
                            && source
                                .get(end..e)
                                .is_some_and(|part| part.trim().is_empty()))
                })
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected actual source import binding {text:?}: {nodes:#?}"
    );
    matches[0]
}

fn import_source_function<'a>(nodes: &'a [Node], file: &str, name: &str) -> &'a Node {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == name
                && node.start_byte.is_some()
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected source function {file}:{name}: {nodes:#?}"
    );
    matches[0]
}

fn import_call_site(graph: &AcceptanceGraph, file: &str, source: &str, text: &str) -> usize {
    assert_eq!(
        source.matches(text).count(),
        1,
        "unique source import usage"
    );
    let start = source.find(text).unwrap();
    let facts = call_facts_in_span(graph, file, start, start + text.len());
    assert_eq!(
        facts.len(),
        1,
        "imported call must preserve its native source fact: {facts:#?}"
    );
    assert!(
        !facts[0].indirect_call,
        "a named import call is not an unknown callback"
    );
    let extraction = graph
        .extractions
        .iter()
        .find(|file_graph| file_graph.path.ends_with(file))
        .unwrap();
    native_call_span(extraction, facts[0]).unwrap().0
}

#[test]
fn generic_instantiations_call_one_source_definition() {
    let (nodes, edges) = graph(&[(
        "Generic.scala",
        r#"
object Generic {
  def identity[T](value: T): T = value
  def integer(): Int = identity[Int](1)
  def text(): String = identity[String]("x")
}
"#,
    )]);
    let identity = method(&nodes, "Generic.identity");
    exact_calls(
        &nodes,
        &edges,
        method(&nodes, "Generic.integer"),
        &[identity],
    );
    exact_calls(&nodes, &edges, method(&nodes, "Generic.text"), &[identity]);
    exact_calls(&nodes, &edges, identity, &[]);
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "identity")
            .count(),
        1,
        "type instantiation must not create another source declaration"
    );
}

#[test]
fn trait_diamond_preserves_all_direct_extends_and_implements_edges() {
    let (nodes, edges) = graph(&[(
        "Diamond.scala",
        r#"
trait Root { def finish(): Int }
trait Left extends Root
trait Right extends Root
trait Leaf extends Left with Right
final class Worker extends Leaf { override def finish(): Int = 1 }
"#,
    )]);
    let expected: BTreeSet<_> = [
        ("Left", "Root", "Extends"),
        ("Right", "Root", "Extends"),
        ("Leaf", "Left", "Extends"),
        ("Leaf", "Right", "Extends"),
        ("Worker", "Leaf", "Implements"),
    ]
    .into_iter()
    .map(|(from, to, kind)| {
        (
            type_named(&nodes, from).id,
            type_named(&nodes, to).id,
            kind.to_owned(),
        )
    })
    .collect();
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    assert_eq!(
        actual, expected,
        "wrong Scala direct trait hierarchy: {nodes:#?}"
    );
}

#[test]
fn qualified_super_selects_the_named_trait_default() {
    let source = r#"
trait Left { def finish(): Int = 1 }
trait Right { def finish(): Int = 2 }
final class Choice extends Left with Right {
  override def finish(): Int = super[Left].finish()
  def rightValue(): Int = super[Right].finish()
  def both(): Int = super[Left].finish() + super[Right].finish()
}
"#;
    let built = graph_with_facts(&[("Defaults.scala", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let left = method(nodes, "Left.finish");
    let right = method(nodes, "Right.finish");
    assert_ne!(
        left.id, right.id,
        "trait defaults are distinct source bodies"
    );
    for (marker, invocation, caller, target) in [
        (
            "override def finish(): Int = super[Left].finish()",
            "super[Left].finish()",
            "Choice.finish",
            left,
        ),
        (
            "def rightValue(): Int = super[Right].finish()",
            "super[Right].finish()",
            "Choice.rightValue",
            right,
        ),
        (
            "def both(): Int = super[Left].finish() + super[Right].finish()",
            "super[Left].finish()",
            "Choice.both",
            left,
        ),
        (
            "super[Left].finish() + super[Right].finish()",
            "super[Right].finish()",
            "Choice.both",
            right,
        ),
    ] {
        prove_super_site(
            &built,
            "Defaults.scala",
            source,
            (marker, invocation),
            (method(nodes, caller), target),
        );
    }
    exact_calls(nodes, edges, method(nodes, "Choice.finish"), &[left]);
    exact_calls(nodes, edges, method(nodes, "Choice.rightValue"), &[right]);
    exact_calls(nodes, edges, method(nodes, "Choice.both"), &[left, right]);
}

// A qualified-super selector chooses a source trait, not generic type arguments.
fn prove_super_site(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    (marker, invocation): (&str, &str),
    (caller, target): (&Node, &Node),
) {
    assert_eq!(
        source.matches(marker).count(),
        1,
        "unique invocation marker"
    );
    let at = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    let facts = call_facts_for_span(built, file, at, at + invocation.len());
    assert_eq!(
        facts.len(),
        1,
        "retain the full native qualified-super invocation at {marker}: {facts:#?}"
    );
    assert!(
        call_facts_for_span(built, file, at, at + invocation.len() - 2).is_empty(),
        "the qualified method selector without its argument list is not an invocation"
    );
    let selector_end = at + invocation.find('.').unwrap();
    assert!(
        call_facts_for_span(built, file, at, selector_end).is_empty(),
        "super[Trait] selects a parent and is not a standalone invocation"
    );
    assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
    assert!(
        !facts[0].indirect_call,
        "qualified super is statically selected"
    );
    assert_eq!(
        facts[0].explicit_generic_arity, None,
        "super[Trait] selects the ancestor; it is not a method type-argument list"
    );
    let (_, edges) = graph_from_call_spans(built, file, &[(at, at + invocation.len())]);
    exact_calls(&built.nodes, &edges, caller, &[target]);
}

#[test]
fn renamed_import_selects_its_original_module_without_same_name_fanout() {
    let source = "package client\nimport blue.Tools.{finish => chosen}\nobject Runner { def run(): Int = chosen() }";
    let result = graph_with_facts(&[
        (
            "blue/Tools.scala",
            "package blue\nobject Tools { def finish(): Int = 1 }",
        ),
        (
            "red/Tools.scala",
            "package red\nobject Tools { def finish(): Int = 2 }",
        ),
        ("client/Runner.scala", source),
    ]);

    let (nodes, edges) = (&result.nodes, &result.edges);
    let finishes: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "finish")
        .collect();
    assert_eq!(finishes.len(), 2, "package members collapsed: {nodes:#?}");
    let blue: Vec<_> = finishes
        .iter()
        .copied()
        .filter(|node| {
            node.file_path
                .as_deref()
                .is_some_and(|path| path.ends_with("blue/Tools.scala"))
        })
        .collect();
    assert_eq!(blue.len(), 1, "missing original blue finish");
    let callers: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "run")
        .collect();
    assert_eq!(callers.len(), 1, "missing Runner.run");
    exact_calls(nodes, edges, callers[0], &blue);

    let site = import_call_site(&result, "client/Runner.scala", source, "chosen()");
    let (site_nodes, site_edges) = graph_from_call_sites(&result, "client/Runner.scala", &[site]);
    let original = import_source_function(&site_nodes, "blue/Tools.scala", "finish");
    let caller = import_source_function(&site_nodes, "client/Runner.scala", "run");
    exact_calls(&site_nodes, &site_edges, caller, &[original]);
    let binding = import_binding_in_source(
        nodes,
        "client/Runner.scala",
        source,
        "import blue.Tools.{finish => chosen}",
        NodeType::Import,
    );
    assert_import_binding_use(
        edges,
        import_source_function(nodes, "client/Runner.scala", "run"),
        binding,
    );
    assert_import_binding_search(nodes, edges, binding, "chosen", "blue.Tools.finish");
}

#[test]
fn match_pattern_binding_shadows_only_its_case_body() {
    let source = r#"
object Patterns {
  def helper(): Int = 1
  def shadowed(callback: () => Int): Int = callback match {
    case helper => helper()
  }
  def restored(callback: () => Int): Int = {
    val value = callback match { case helper => helper() }
    helper()
  }
}
"#;
    let result = graph_with_facts(&[("Patterns.scala", source)]);
    let nodes = &result.nodes;
    let edges = &result.edges;
    let global = method(nodes, "Patterns.helper");
    let shadowed = method(nodes, "Patterns.shadowed");
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == shadowed.id
            && edge.to == global.id),
        "match callback binding must not resolve to the global helper"
    );
    exact_calls(nodes, edges, method(nodes, "Patterns.restored"), &[global]);

    // Check both native source sites independently: caller-level edge sets can
    // otherwise hide a missing restored call behind a wrongly resolved callback.
    let shadowed_site = source
        .find("val value = callback match { case helper => helper() }")
        .unwrap()
        + 44;
    let restored_site = source.rfind("helper()").unwrap();
    let facts = call_facts_at(&result, "Patterns.scala", shadowed_site);
    assert_eq!(
        facts.len(),
        1,
        "missing callback call fact at its source site"
    );
    assert!(
        facts[0].indirect_call,
        "unknown callback must remain indirect"
    );
    let restored_facts = call_facts_at(&result, "Patterns.scala", restored_site);
    assert_eq!(restored_facts.len(), 1, "missing post-scope call fact");
    assert!(!restored_facts[0].indirect_call);
    let (site_nodes, site_edges) =
        graph_from_call_sites(&result, "Patterns.scala", &[shadowed_site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        method(&site_nodes, "Patterns.restored"),
        &[],
    );
    let (site_nodes, site_edges) =
        graph_from_call_sites(&result, "Patterns.scala", &[restored_site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        method(&site_nodes, "Patterns.restored"),
        &[method(&site_nodes, "Patterns.helper")],
    );
}

#[test]
fn companion_object_and_class_methods_keep_distinct_identity_and_dispatch() {
    let source = r#"
class Worker {
  def finish(): Int = 11
  def instanceRun(): Int = finish()
}
object Worker {
  def finish(): Int = 22
  def objectRun(): Int = finish()
}
"#;
    let (nodes, edges) = graph(&[("Worker.scala", source)]);
    // Select definitions by source instead of prescribing a spelling for the
    // companion object's canonical name (e.g. a `$` suffix).
    let instance = function_with_body(&nodes, source, "finish", "= 11");
    let companion = function_with_body(&nodes, source, "finish", "= 22");
    assert_ne!(
        instance.id, companion.id,
        "Scala term/type namespaces collapsed"
    );
    let containers: Vec<_> = ["class Worker", "object Worker"]
        .into_iter()
        .map(|header| {
            let start = source.find(header).unwrap() as u32;
            let matches: Vec<_> = nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Class && node.start_byte == Some(start))
                .collect();
            assert_eq!(matches.len(), 1, "missing source container {header}");
            matches[0]
        })
        .collect();
    assert_ne!(
        containers[0].id, containers[1].id,
        "companion containers collapsed"
    );
    for (owner, child) in [(containers[0], instance), (containers[1], companion)] {
        let owners: BTreeSet<_> = edges
            .iter()
            .filter(|edge| {
                edge.edge_type == EdgeType::Contains
                    && edge.to == child.id
                    && nodes
                        .iter()
                        .any(|node| node.id == edge.from && node.node_type != NodeType::File)
            })
            .map(|edge| edge.from)
            .collect();
        assert_eq!(
            owners,
            BTreeSet::from([owner.id]),
            "method has incorrect immediate source owner"
        );
    }

    let instance_run: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "instanceRun")
        .collect();
    let object_run: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "objectRun")
        .collect();
    assert_eq!(instance_run.len(), 1);
    assert_eq!(object_run.len(), 1);
    exact_calls(&nodes, &edges, instance_run[0], &[instance]);
    exact_calls(&nodes, &edges, object_run[0], &[companion]);
}

#[test]
fn local_definitions_in_sibling_methods_keep_identity_and_call_ownership() {
    let source = r#"
object Nested {
  def first(): Int = {
    def helper(): Int = 11
    helper()
  }
  def second(): Int = {
    def helper(): Int = 22
    helper()
  }
}
"#;
    let (nodes, edges) = graph(&[("Nested.scala", source)]);
    let first = function_with_body(&nodes, source, "helper", "= 11");
    let second = function_with_body(&nodes, source, "helper", "= 22");
    assert_ne!(first.id, second.id, "sibling local definitions collapsed");
    exact_calls(&nodes, &edges, method(&nodes, "Nested.first"), &[first]);
    exact_calls(&nodes, &edges, method(&nodes, "Nested.second"), &[second]);
    exact_calls(&nodes, &edges, first, &[]);
    exact_calls(&nodes, &edges, second, &[]);
}

#[test]
fn interpolated_string_calls_execute_but_plain_triple_quoted_text_does_not() {
    let (nodes, edges) = graph(&[(
        "Strings.scala",
        r####"
object Strings {
  def live(): Int = 1
  def phantom(): Int = 2
  def render(): String = {
    val inert = """phantom(); def fabricated(): Int = 3"""
    // phantom()
    s"""phantom() ${live()} $inert"""
  }
}
"####,
    )]);
    method(&nodes, "Strings.phantom");
    exact_calls(
        &nodes,
        &edges,
        method(&nodes, "Strings.render"),
        &[method(&nodes, "Strings.live")],
    );
    assert!(
        !nodes
            .iter()
            .any(|node| node.node_type == NodeType::Function && node.name.as_str() == "fabricated"),
        "triple quoted documentation invented a declaration"
    );
}

#[test]
fn local_definitions_in_overloaded_parents_and_sibling_blocks_bind_each_call_site() {
    let source = r#"
object LocalIdentity {
  def parent(value: Int): Int = {
    def helper(): Int = 11
    /* int parent */ helper()
  }
  def parent(value: String): Int = {
    def helper(): Int = 22
    /* string parent */ helper()
  }
  def siblings(): Int = {
    val left = {
      def helper(): Int = 33
      /* left block */ helper()
    }
    val right = {
      def helper(): Int = 44
      /* right block */ helper()
    }
    left + right
  }
}
"#;
    let result = graph_with_facts(&[("LocalIdentity.scala", source)]);
    let targets: Vec<_> = ["= 11", "= 22", "= 33", "= 44"]
        .into_iter()
        .map(|body| function_with_body(&result.nodes, source, "helper", body))
        .collect();
    assert_eq!(
        targets
            .iter()
            .map(|node| node.id)
            .collect::<BTreeSet<_>>()
            .len(),
        4,
        "local declarations collapsed across overload or lexical scope"
    );
    for (marker, target) in [
        "/* int parent */ ",
        "/* string parent */ ",
        "/* left block */ ",
        "/* right block */ ",
    ]
    .into_iter()
    .zip(&targets)
    {
        let site = source.find(marker).unwrap() + marker.len();
        let facts = call_facts_at(&result, "LocalIdentity.scala", site);
        assert_eq!(facts.len(), 1, "missing call after {marker}");
        assert!(!facts[0].indirect_call);
        let (nodes, edges) = graph_from_call_sites(&result, "LocalIdentity.scala", &[site]);
        let actual: BTreeSet<_> = edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls)
            .map(|edge| edge.to)
            .collect();
        assert_eq!(
            actual,
            BTreeSet::from([target.id]),
            "wrong local binding after {marker}; nodes={nodes:#?}"
        );
    }
}

// The vendor dependency is intentionally absent from this partial source graph.
// Its import remains a real source binding; unrelated local declarations exist.
fn missing_renamed_member_graph() -> (&'static str, AcceptanceGraph) {
    let source = "package client\nimport vendor.Tools.{finish => chosen}\nobject Missing { def run(): Int = chosen() }\n";
    let result = graph_with_facts(&[
        ("client/Missing.scala", source),
        (
            "decoy/Tools.scala",
            "package decoy\nobject Tools { def finish(): Int = 1 }\n",
        ),
        (
            "other/Chosen.scala",
            "package other\nobject Local { def chosen(): Int = 2; def outside(): Int = chosen() }\n",
        ),
    ]);
    (source, result)
}

#[test]
fn missing_renamed_member_uses_actual_binding_without_decoy_or_cross_file_capture() {
    let (source, result) = missing_renamed_member_graph();
    let nodes = &result.nodes;
    let caller = import_source_function(nodes, "client/Missing.scala", "run");
    let original_name_decoy = import_source_function(nodes, "decoy/Tools.scala", "finish");
    let alias_decoy = import_source_function(nodes, "other/Chosen.scala", "chosen");
    assert_ne!(original_name_decoy.id, alias_decoy.id);
    let site = import_call_site(&result, "client/Missing.scala", source, "chosen()");
    let (_, site_edges) = graph_from_call_sites(&result, "client/Missing.scala", &[site]);
    assert!(
        !site_edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls
                && [original_name_decoy.id, alias_decoy.id].contains(&edge.to)),
        "missing imported declaration captured an unrelated original-name/alias decoy: {site_edges:#?}"
    );
    // The alias is absent from this other file. Its own source declaration must
    // win even while another importer has a binding with the same local spelling.
    let outside = import_source_function(nodes, "other/Chosen.scala", "outside");
    let outside_targets: BTreeSet<_> = result
        .edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == outside.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        outside_targets,
        BTreeSet::from([alias_decoy.id]),
        "import alias leaked into another file"
    );
    let binding = import_binding_in_source(
        nodes,
        "client/Missing.scala",
        source,
        "import vendor.Tools.{finish => chosen}",
        NodeType::Import,
    );
    assert!(
        !result
            .edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Uses
                && edge.from == outside.id
                && edge.to == binding.id),
        "foreign caller acquired import binding"
    );
    assert_import_binding_use(&result.edges, caller, binding);
}

#[test]
fn missing_renamed_member_binding_is_findable_by_alias_and_original_name() {
    let (source, result) = missing_renamed_member_graph();
    let binding = import_binding_in_source(
        &result.nodes,
        "client/Missing.scala",
        source,
        "import vendor.Tools.{finish => chosen}",
        NodeType::Import,
    );
    assert_import_binding_search(
        &result.nodes,
        &result.edges,
        binding,
        "chosen",
        "vendor.Tools.finish",
    );
}

#[test]
fn renamed_import_binding_is_shadowed_by_callback_parameter_only_in_its_function() {
    // The vendor dependency is absent; the lexical callback binding is known
    // even though its runtime destination is not. Its scope ends at this method.
    let file = "client/ImportCallback.scala";
    let source = "package client\nimport vendor.Tools.{finish => chosen}\nobject ImportCallback {\n  def shadowed(chosen: () => Int): Int = chosen()\n  def restored(): Int = chosen()\n}\n";
    let result = graph_with_facts(&[
        (file, source),
        (
            "decoy/Original.scala",
            "package decoy\nobject Tools { def finish(): Int = 1 }\n",
        ),
        (
            "other/Alias.scala",
            "package other\nobject Alias { def chosen(): Int = 2 }\n",
        ),
    ]);
    let nodes = &result.nodes;
    let shadowed = import_source_function(nodes, file, "shadowed");
    let restored = import_source_function(nodes, file, "restored");
    let binding = import_binding_in_source(
        nodes,
        file,
        source,
        "import vendor.Tools.{finish => chosen}",
        NodeType::Import,
    );
    let original_decoy = import_source_function(nodes, "decoy/Original.scala", "finish");
    let alias_decoy = import_source_function(nodes, "other/Alias.scala", "chosen");
    assert_ne!(original_decoy.id, alias_decoy.id);
    let start = source.find("= chosen()").unwrap() + "= ".len();
    let facts = call_facts_in_span(&result, file, start, start + "chosen()".len());
    assert_eq!(
        facts.len(),
        1,
        "callback invocation must remain a native source fact"
    );
    assert!(
        facts[0].indirect_call,
        "callback parameter was captured by an import or unrelated declaration: {facts:#?}"
    );
    let extraction = result
        .extractions
        .iter()
        .find(|extraction| extraction.path.ends_with(file))
        .unwrap();
    let site = native_call_span(extraction, facts[0]).unwrap().0;
    let (_, callback_edges) = graph_from_call_sites(&result, file, &[site]);
    assert!(
        !callback_edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls && edge.from == shadowed.id),
        "unknown callback acquired a direct callee"
    );
    assert!(
        !result
            .edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Uses
                && edge.from == shadowed.id
                && edge.to == binding.id),
        "callback usage incorrectly marked imported binding as used"
    );
    let start = source.rfind("= chosen()").unwrap() + "= ".len();
    let facts = call_facts_in_span(&result, file, start, start + "chosen()".len());
    assert_eq!(
        facts.len(),
        1,
        "restored import invocation must remain a native source fact"
    );
    assert!(
        !facts[0].indirect_call,
        "callback parameter scope leaked into sibling method"
    );
    let site = native_call_span(extraction, facts[0]).unwrap().0;
    let (_, restored_edges) = graph_from_call_sites(&result, file, &[site]);
    assert!(
        !restored_edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls
                && edge.from == restored.id
                && [original_decoy.id, alias_decoy.id].contains(&edge.to)),
        "restored import guessed an unrelated declaration"
    );
    assert_import_binding_use(&result.edges, restored, binding);
}

#[test]
fn qualified_super_ignores_parent_order_and_other_package_trait_bodies() {
    let source = r#"
package selected
trait Left { def finish(): Int = 1 }
trait Right { def finish(): Int = 2 }
final class Forward extends Left with Right {
  override def finish(): Int = 3
  def both(): Int = super[Left].finish() + super[Right].finish()
}
final class Reversed extends Right with Left {
  override def finish(): Int = 4
  def both(): Int = super[Left].finish() + super[Right].finish()
}
"#;
    let built = graph_with_facts(&[
        ("selected/Defaults.scala", source),
        (
            "unrelated/Defaults.scala",
            "package unrelated\ntrait Left { def finish(): Int = 91 }\ntrait Right { def finish(): Int = 92 }",
        ),
    ]);
    let source_method = |suffix: &str| {
        let found: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Function
                    && node
                        .qualified_name
                        .as_deref()
                        .is_some_and(|name| name.ends_with(suffix))
                    && node
                        .file_path
                        .as_deref()
                        .is_some_and(|file| file.ends_with("selected/Defaults.scala"))
            })
            .collect();
        assert_eq!(
            found.len(),
            1,
            "actual selected source method {suffix}: {:?}",
            built.nodes
        );
        found[0]
    };
    let finishes: Vec<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == "finish"
                && node.start_byte.is_some()
        })
        .collect();
    assert_eq!(
        finishes.len(),
        6,
        "package owners retain separate source declarations"
    );
    assert_eq!(
        finishes
            .iter()
            .map(|node| node.id)
            .collect::<BTreeSet<_>>()
            .len(),
        6
    );
    let left = source_method("Left.finish");
    let right = source_method("Right.finish");
    for owner in ["Forward", "Reversed"] {
        let caller = source_method(&format!("{owner}.both"));
        let begin = source.find(&format!("final class {owner} ")).unwrap();
        let end = begin + source[begin..].find('}').unwrap() + 1;
        let marker = &source[begin..end];
        for (invocation, target) in [
            ("super[Left].finish()", left),
            ("super[Right].finish()", right),
        ] {
            prove_super_site(
                &built,
                "selected/Defaults.scala",
                source,
                (marker, invocation),
                (caller, target),
            );
        }
        exact_calls(&built.nodes, &built.edges, caller, &[left, right]);
        exact_calls(
            &built.nodes,
            &built.edges,
            source_method(&format!("{owner}.finish")),
            &[],
        );
    }
}

mod receiver_binding_contract {
    use super::*;

    // Inventory every callable, including abstract source contracts. No external
    // dependency's missing declaration may be synthesized by a member call.
    fn inventory(built: &AcceptanceGraph, declarations: &[(&str, &str, &str)]) {
        let expected: BTreeSet<_> = declarations
            .iter()
            .map(|(file, source, declaration)| {
                let start = source.find(declaration).expect("source declaration");
                (file.to_string(), start as u32)
            })
            .collect();
        let actual: BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| {
                let path = node.file_path.as_deref().expect("callable source file");
                let file = declarations
                    .iter()
                    .find(|(file, _, _)| path.ends_with(file))
                    .map(|(file, _, _)| *file)
                    .expect("no callable outside actual fixture declarations");
                (
                    file.to_owned(),
                    node.start_byte.expect("source callable span"),
                )
            })
            .collect();
        assert_eq!(
            actual, expected,
            "actual callable inventory: {:#?}",
            built.nodes
        );
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Function)
                .count(),
            expected.len(),
            "no duplicate or phantom callable nodes"
        );
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        caller: &Node,
        allowed: &[&Node],
    ) {
        assert_eq!(source.matches(invocation).count(), 1);
        let start = source.find(invocation).unwrap();
        let facts = call_facts_at(built, file, start);
        assert_eq!(facts.len(), 1, "native member call evidence: {facts:#?}");
        let extraction = built
            .extractions
            .iter()
            .find(|item| item.path.ends_with(file))
            .unwrap();
        assert_eq!(
            native_call_span(extraction, facts[0]),
            Some((start, start + invocation.len())),
            "preserve the original invocation's exact native span"
        );
        let (nodes, edges) = graph_from_call_sites(built, file, &[start]);
        exact_calls(&nodes, &edges, caller, allowed);
        exact_calls(&built.nodes, &built.edges, caller, allowed);
    }

    #[test]
    fn external_receiver_does_not_capture_same_file_object_member() {
        // vendor.Remote is a dependency with a real finish(): Int member.
        // Local is an ordinary object, never an implicit conversion/enrichment.
        let file = "External.scala";
        let source = "object Local { def finish(): Int = 1 }\nobject Client { def run(remote: vendor.Remote): Int = remote.finish() }\n";
        let built = graph_with_facts(&[(file, source)]);
        inventory(
            &built,
            &[(file, source, "def finish"), (file, source, "def run")],
        );
        site(
            &built,
            file,
            source,
            "remote.finish()",
            method(&built.nodes, "Client.run"),
            &[],
        );
    }

    #[test]
    fn external_receiver_does_not_capture_cross_file_object_member() {
        let file = "client/Client.scala";
        let source = "package client\nobject Client { def run(remote: vendor.Remote): Int = remote.finish() }\n";
        let decoy_file = "unrelated/Local.scala";
        let decoy = "package unrelated\nobject Local { def finish(): Int = 1 }\n";
        let built = graph_with_facts(&[(file, source), (decoy_file, decoy)]);
        inventory(
            &built,
            &[(file, source, "def run"), (decoy_file, decoy, "def finish")],
        );
        site(
            &built,
            file,
            source,
            "remote.finish()",
            import_source_function(&built.nodes, file, "run"),
            &[],
        );
    }

    #[test]
    fn external_receiver_does_not_capture_foreign_language_function() {
        let file = "Client.scala";
        let source = "object Client { def run(remote: vendor.Remote): Int = remote.finish() }\n";
        let foreign = "def finish():\n    return 1\n";
        let built = graph_with_facts(&[(file, source), ("decoy.py", foreign)]);
        inventory(
            &built,
            &[
                (file, source, "def run"),
                ("decoy.py", foreign, "def finish"),
            ],
        );
        site(
            &built,
            file,
            source,
            "remote.finish()",
            method(&built.nodes, "Client.run"),
            &[],
        );
    }

    #[test]
    fn standard_library_receiver_does_not_capture_unrelated_object_member() {
        // java.util.List.size() is a real standard-library instance method.
        let file = "Standard.scala";
        let source = "object Local { def size(): Int = 1 }\nobject Client { def run(values: java.util.List[Int]): Int = values.size() }\n";
        let built = graph_with_facts(&[(file, source)]);
        inventory(
            &built,
            &[(file, source, "def size"), (file, source, "def run")],
        );
        site(
            &built,
            file,
            source,
            "values.size()",
            method(&built.nodes, "Client.run"),
            &[],
        );
    }

    #[test]
    fn concrete_receiver_and_true_object_calls_keep_exact_source_targets() {
        let file = "Concrete.scala";
        let source = "final class Worker { def finish(): Int = 1 }\nobject Local { def finish(): Int = 2 }\nobject Client {\n  def member(worker: Worker): Int = worker.finish()\n  def qualified(): Int = Local.finish()\n}\n";
        let built = graph_with_facts(&[(file, source)]);
        inventory(
            &built,
            &[
                (file, source, "def finish(): Int = 1"),
                (file, source, "def finish(): Int = 2"),
                (file, source, "def member"),
                (file, source, "def qualified"),
            ],
        );
        site(
            &built,
            file,
            source,
            "worker.finish()",
            method(&built.nodes, "Client.member"),
            &[method(&built.nodes, "Worker.finish")],
        );
        site(
            &built,
            file,
            source,
            "Local.finish()",
            method(&built.nodes, "Client.qualified"),
            &[method(&built.nodes, "Local.finish")],
        );
    }

    #[test]
    fn trait_and_generic_receivers_keep_static_contract_without_runtime_fanout() {
        let file = "Contracts.scala";
        let source = "trait Contract { def finish(): Int }\nfinal class Worker extends Contract { override def finish(): Int = 1 }\nobject Local { def finish(): Int = 2 }\nobject Client {\n  def ordinary(value: Contract): Int = value.finish()\n  def generic[T <: Contract](item: T): Int = item.finish()\n}\n";
        let built = graph_with_facts(&[(file, source)]);
        inventory(
            &built,
            &[
                (file, source, "def finish(): Int }"),
                (file, source, "override def finish(): Int = 1"),
                (file, source, "def finish(): Int = 2"),
                (file, source, "def ordinary"),
                (file, source, "def generic"),
            ],
        );
        let contract = method(&built.nodes, "Contract.finish");
        site(
            &built,
            file,
            source,
            "value.finish()",
            method(&built.nodes, "Client.ordinary"),
            &[contract],
        );
        site(
            &built,
            file,
            source,
            "item.finish()",
            method(&built.nodes, "Client.generic"),
            &[contract],
        );
    }
}
