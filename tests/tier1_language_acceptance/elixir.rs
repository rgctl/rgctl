//! Audited Elixir depth/AST tests (basic module/function/alias presence), plugin
//! units (one behaviour/use/callback), callable-clause identity, lexical callbacks,
//! MRO and correctness-matrix count/edge floors. New contracts pin alias collisions,
//! import arity, piped argument arity, capture nonexecution, comprehension callback
//! scope, multiple behaviours, nested module restoration, and sigil interpolation.
//! Elixir has no native generics; runtime protocol dispatch, macro expansion and
//! unknowable callback destinations are outside these source-graph contracts.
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
    assert_eq!(found.len(), 1, "expected unique {qualified}: {nodes:#?}");
    found[0]
}

fn definition<'a>(nodes: &'a [Node], qualified: &str, source: &str, header: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.qualified_name.as_deref() == Some(qualified)
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.starts_with(header))
                    })
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected {qualified} / {header}: {nodes:#?}"
    );
    found[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &Node, expected: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = expected.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "incorrect Elixir callees of {caller:?}; nodes={nodes:#?}; edges={edges:#?}"
    );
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

// Project only an actual native call from its unique written source site. This
// catches erased/mis-owned calls that a caller-level set could otherwise hide.
#[allow(clippy::too_many_arguments)]
fn signature_site_graph(
    graph: &AcceptanceGraph,
    file: &str,
    source: &str,
    marker: &str,
    call: &str,
    caller: &Node,
    explicit_arity: Option<usize>,
    indirect: bool,
) -> (Vec<Node>, Vec<Edge>) {
    assert_eq!(source.matches(marker).count(), 1, "unique caller marker");
    assert_eq!(marker.matches(call).count(), 1, "unique call within marker");
    let start = source.find(marker).unwrap() + marker.find(call).unwrap();
    let facts = call_facts_in_span(graph, file, start, start + call.len());
    assert_eq!(
        facts.len(),
        1,
        "source call must retain exactly one native fact: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller
            .qualified_name
            .as_deref()
            .unwrap_or(caller.name.as_str()),
        "native call has wrong source owner"
    );
    assert_eq!(
        facts[0].indirect_call, indirect,
        "named versus callback call provenance"
    );
    assert_eq!(
        facts[0].explicit_generic_arity_val(),
        explicit_arity,
        "explicit source type argument count"
    );
    let extraction = graph
        .extractions
        .iter()
        .find(|extraction| extraction.path.ends_with(file))
        .unwrap();
    let (site, _) = native_call_span(extraction, facts[0]).unwrap();
    assert_eq!(
        site, start,
        "call-site span must start at callee, not a type argument or value argument"
    );
    graph_from_call_sites(graph, file, &[site])
}

#[test]
fn alias_as_selects_the_original_module_among_same_named_functions() {
    let source = "defmodule Client do\n  alias Left.Tools, as: Chosen\n  def run(value), do: Chosen.finish(value)\nend\n";
    let result = graph_with_facts(&[
        (
            "lib/left.ex",
            "defmodule Left.Tools do\n  def finish(value), do: value\nend\n",
        ),
        (
            "lib/right.ex",
            "defmodule Right.Tools do\n  def finish(value), do: value\nend\n",
        ),
        ("lib/client.ex", source),
    ]);

    let (nodes, edges) = (&result.nodes, &result.edges);
    let selected = function(nodes, "Left.Tools.finish");
    let decoy = function(nodes, "Right.Tools.finish");
    assert_ne!(selected.id, decoy.id);
    exact_calls(nodes, edges, function(nodes, "Client.run"), &[selected]);

    let site = import_call_site(&result, "lib/client.ex", source, "Chosen.finish(value)");
    let (site_nodes, site_edges) = graph_from_call_sites(&result, "lib/client.ex", &[site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        function(&site_nodes, "Client.run"),
        &[function(&site_nodes, "Left.Tools.finish")],
    );
    let binding = import_binding_in_source(
        nodes,
        "lib/client.ex",
        source,
        "alias Left.Tools, as: Chosen",
        NodeType::Import,
    );
    assert_import_binding_use(
        edges,
        import_source_function(nodes, "lib/client.ex", "run"),
        binding,
    );
    assert_import_binding_search(nodes, edges, binding, "Chosen", "Left.Tools");
}

#[test]
fn import_only_arity_does_not_hide_a_different_arity_local_function() {
    let (nodes, edges) = graph(&[(
        "lib/imports.ex",
        r#"
defmodule Imported do
  def finish(value), do: value
end
defmodule Client do
  import Imported, only: [finish: 1]
  def finish(left, right), do: {left, right}
  def one(value), do: finish(value)
  def two(value), do: finish(value, value)
end
"#,
    )]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Client.one"),
        &[function(&nodes, "Imported.finish")],
    );
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Client.two"),
        &[function(&nodes, "Client.finish")],
    );
}

#[test]
fn pipeline_adds_its_left_operand_before_selecting_callable_arity() {
    let source = r#"
defmodule Pipeline do
  def choose(value), do: value
  def choose(value, extra), do: {value, extra}
  def choose(value, extra, third), do: {value, extra, third}
  def piped(value), do: value |> choose(2)
  def direct(value), do: choose(value)
  def explicit(value), do: choose(value, 2)
  def chained(value), do: value |> choose(2) |> choose(3, 4)
end
"#;
    let result = graph_with_facts(&[
        ("lib/pipeline.ex", source),
        (
            "lib/decoy.ex",
            "defmodule Decoy do\n def choose(value, extra), do: {value, extra}\nend\n",
        ),
    ]);
    let (nodes, edges) = (&result.nodes, &result.edges);
    let one = definition(nodes, "Pipeline.choose", source, "def choose(value),");
    let two = definition(
        nodes,
        "Pipeline.choose",
        source,
        "def choose(value, extra),",
    );
    assert_ne!(one.id, two.id);
    exact_calls(nodes, edges, function(nodes, "Pipeline.piped"), &[two]);
    exact_calls(nodes, edges, function(nodes, "Pipeline.direct"), &[one]);

    let three = definition(
        nodes,
        "Pipeline.choose",
        source,
        "def choose(value, extra, third),",
    );
    assert_eq!(BTreeSet::from([one.id, two.id, three.id]).len(), 3);
    exact_calls(nodes, edges, function(nodes, "Pipeline.explicit"), &[two]);
    exact_calls(
        nodes,
        edges,
        function(nodes, "Pipeline.chained"),
        &[two, three],
    );
    for (name, marker, call, target) in [
        (
            "piped",
            "def piped(value), do: value |> choose(2)",
            "choose(2)",
            two,
        ),
        (
            "direct",
            "def direct(value), do: choose(value)",
            "choose(value)",
            one,
        ),
        (
            "explicit",
            "def explicit(value), do: choose(value, 2)",
            "choose(value, 2)",
            two,
        ),
        (
            "chained",
            "def chained(value), do: value |> choose(2) |> choose(3, 4)",
            "choose(2)",
            two,
        ),
        (
            "chained",
            "def chained(value), do: value |> choose(2) |> choose(3, 4)",
            "choose(3, 4)",
            three,
        ),
    ] {
        let (site_nodes, site_edges) = signature_site_graph(
            &result,
            "lib/pipeline.ex",
            source,
            marker,
            call,
            function(nodes, &format!("Pipeline.{name}")),
            None,
            false,
        );
        exact_calls(
            &site_nodes,
            &site_edges,
            function(&site_nodes, &format!("Pipeline.{name}")),
            &[target],
        );
    }
}

#[test]
fn function_capture_creation_does_not_execute_the_captured_function() {
    let (nodes, edges) = graph(&[(
        "lib/capture.ex",
        r#"
defmodule Captures do
  def helper(value), do: value
  def capture(), do: &helper/1
  def remote_capture(), do: &Captures.helper/1
  def actual(value), do: helper(value)
end
"#,
    )]);
    let helper = function(&nodes, "Captures.helper");
    for owner in ["Captures.capture", "Captures.remote_capture"] {
        exact_calls(&nodes, &edges, function(&nodes, owner), &[]);
    }
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Captures.actual"),
        &[helper],
    );
}

#[test]
fn comprehension_callback_binding_cannot_capture_the_named_function() {
    let (nodes, edges) = graph(&[(
        "lib/comprehensions.ex",
        r#"
defmodule Comprehensions do
  def helper(), do: :named
  def shadowed(callbacks) do
    for helper <- callbacks, do: helper.()
  end
  def restored(callbacks) do
    for helper <- callbacks, do: helper.()
    helper()
  end
end
"#,
    )]);
    let helper = function(&nodes, "Comprehensions.helper");
    let shadowed = function(&nodes, "Comprehensions.shadowed");
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == shadowed.id
            && edge.to == helper.id),
        "unknown comprehension callback was rebound to unrelated module function"
    );
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Comprehensions.restored"),
        &[helper],
    );
}

#[test]
fn multiple_behaviours_keep_exact_module_conformance_endpoints() {
    let (nodes, edges) = graph(&[(
        "lib/behaviours.ex",
        r#"
defmodule LeftPolicy do
  @callback left() :: integer()
end
defmodule RightPolicy do
  @callback right() :: integer()
end
defmodule Worker do
  @behaviour LeftPolicy
  @behaviour RightPolicy
  def left(), do: 1
  def right(), do: 2
end
"#,
    )]);
    let module = |name: &str| {
        let found: Vec<_> = nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Module && node.qualified_name.as_deref() == Some(name)
            })
            .collect();
        assert_eq!(found.len(), 1, "module {name}: {nodes:#?}");
        found[0].id
    };
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Implements)
        .map(|edge| (edge.from, edge.to))
        .collect();
    assert_eq!(
        actual,
        BTreeSet::from([
            (module("Worker"), module("LeftPolicy")),
            (module("Worker"), module("RightPolicy")),
        ]),
        "behaviour conformance must not target a callback or unrelated module"
    );
    for name in ["Worker.left", "Worker.right"] {
        exact_calls(&nodes, &edges, function(&nodes, name), &[]);
    }
}

#[test]
fn nested_module_scope_ends_before_the_outer_module_resumes() {
    let (nodes, edges) = graph(&[(
        "lib/nested.ex",
        r#"
defmodule Outer do
  def helper(), do: 1
  defmodule Inner do
    def helper(), do: 2
    def run(), do: helper()
  end
  def run(), do: helper()
end
"#,
    )]);
    let outer = function(&nodes, "Outer.helper");
    let inner = function(&nodes, "Outer.Inner.helper");
    assert_ne!(outer.id, inner.id);
    exact_calls(&nodes, &edges, function(&nodes, "Outer.run"), &[outer]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Outer.Inner.run"),
        &[inner],
    );
}

#[test]
fn interpolated_strings_execute_but_uppercase_sigils_and_comments_do_not() {
    let (nodes, edges) = graph(&[(
        "lib/strings.ex",
        r##"
defmodule Strings do
  def live(), do: 1
  def ghost(), do: 2
  def run() do
    literal = ~S"#{ghost()}; def fabricated(), do: :fake"
    # ghost()
    {literal, "ordinary ghost()", "#{live()}"}
  end
end
"##,
    )]);
    function(&nodes, "Strings.ghost");
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Strings.run"),
        &[function(&nodes, "Strings.live")],
    );
    assert!(
        !nodes.iter().any(|node| node.name.as_str() == "fabricated"),
        "inert sigil text cannot introduce a source declaration"
    );
}

// The vendor dependency is intentionally absent from this partial source graph.
// Its import remains a real source binding; unrelated local declarations exist.
fn missing_module_alias_graph() -> (&'static str, AcceptanceGraph) {
    let source = "defmodule Client do\n  alias Vendor.Tools, as: Chosen\n  def run(value), do: Chosen.finish(value)\nend\n";
    let result = graph_with_facts(&[
        ("lib/missing.ex", source),
        (
            "lib/decoy.ex",
            "defmodule Decoy.Tools do\n  def finish(value), do: value\nend\n",
        ),
        (
            "lib/outside.ex",
            "defmodule Chosen do\n  def finish(value), do: value\nend\ndefmodule Outside do\n  def outside(value), do: Chosen.finish(value)\nend\n",
        ),
    ]);
    (source, result)
}

#[test]
fn missing_module_alias_uses_actual_binding_without_decoy_or_cross_file_capture() {
    let (source, result) = missing_module_alias_graph();
    let nodes = &result.nodes;
    let caller = import_source_function(nodes, "lib/missing.ex", "run");
    let original_name_decoy = import_source_function(nodes, "lib/decoy.ex", "finish");
    let alias_decoy = import_source_function(nodes, "lib/outside.ex", "finish");
    assert_ne!(original_name_decoy.id, alias_decoy.id);
    let site = import_call_site(&result, "lib/missing.ex", source, "Chosen.finish(value)");
    let (_, site_edges) = graph_from_call_sites(&result, "lib/missing.ex", &[site]);
    assert!(
        !site_edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls
                && [original_name_decoy.id, alias_decoy.id].contains(&edge.to)),
        "missing imported declaration captured an unrelated original-name/alias decoy: {site_edges:#?}"
    );
    // The alias is absent from this other file. Its own source declaration must
    // win even while another importer has a binding with the same local spelling.
    let outside = import_source_function(nodes, "lib/outside.ex", "outside");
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
        "lib/missing.ex",
        source,
        "alias Vendor.Tools, as: Chosen",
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
fn missing_module_alias_binding_is_findable_by_alias_and_original_name() {
    let (source, result) = missing_module_alias_graph();
    let binding = import_binding_in_source(
        &result.nodes,
        "lib/missing.ex",
        source,
        "alias Vendor.Tools, as: Chosen",
        NodeType::Import,
    );
    assert_import_binding_search(
        &result.nodes,
        &result.edges,
        binding,
        "Chosen",
        "Vendor.Tools",
    );
}

#[test]
fn anonymous_callback_does_not_acquire_a_named_arity_overload() {
    let source = r#"
defmodule CallableNamespace do
  def choose(value), do: value
  def choose(value, extra), do: {value, extra}
  def unknown(choose, value), do: choose.(value)
  def named_one(value), do: choose(value)
  def named_two(value), do: choose(value, value)
end
"#;
    let result = graph_with_facts(&[("lib/callable_namespace.ex", source)]);
    let nodes = &result.nodes;
    let one = definition(
        nodes,
        "CallableNamespace.choose",
        source,
        "def choose(value),",
    );
    let two = definition(
        nodes,
        "CallableNamespace.choose",
        source,
        "def choose(value, extra),",
    );
    assert_ne!(one.id, two.id);
    for (name, marker, call, indirect, target) in [
        (
            "unknown",
            "def unknown(choose, value), do: choose.(value)",
            "choose.(value)",
            true,
            None,
        ),
        (
            "named_one",
            "def named_one(value), do: choose(value)",
            "choose(value)",
            false,
            Some(one),
        ),
        (
            "named_two",
            "def named_two(value), do: choose(value, value)",
            "choose(value, value)",
            false,
            Some(two),
        ),
    ] {
        let caller = function(nodes, &format!("CallableNamespace.{name}"));
        let targets: Vec<_> = target.into_iter().collect();
        let (site_nodes, site_edges) = signature_site_graph(
            &result,
            "lib/callable_namespace.ex",
            source,
            marker,
            call,
            caller,
            None,
            indirect,
        );
        exact_calls(&site_nodes, &site_edges, caller, &targets);
        exact_calls(nodes, &result.edges, caller, &targets);
    }
}

mod receiver_binding_contract {
    use super::*;

    fn inventory(built: &AcceptanceGraph, expected: &[&Node]) {
        let actual: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| {
                assert!(
                    node.start_byte.is_some() && node.end_byte.is_some(),
                    "a missing module must not manufacture a callable: {node:#?}"
                );
                node.id
            })
            .collect();
        let ids: BTreeSet<_> = actual.iter().copied().collect();
        assert_eq!(actual.len(), ids.len(), "duplicate callable declarations");
        assert_eq!(
            ids,
            expected.iter().map(|node| node.id).collect(),
            "retain exactly the actual source callable declarations"
        );
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        call: &str,
        caller: &Node,
        expected: &[&Node],
    ) {
        assert_eq!(source.matches(call).count(), 1, "unique invocation");
        let start = source.find(call).unwrap();
        let facts = call_facts_for_span(built, file, start, start + call.len());
        assert_eq!(
            facts.len(),
            1,
            "retain the actual invocation's native fact: {facts:#?}"
        );
        assert_eq!(
            facts[0].from,
            caller.qualified_name.as_deref().unwrap(),
            "native call belongs to its written caller"
        );
        let (nodes, edges) = graph_from_call_spans(built, file, &[(start, start + call.len())]);
        exact_calls(&nodes, &edges, caller, expected);
    }

    #[test]
    fn dynamic_module_call_does_not_capture_a_same_file_function() {
        // `module` is a runtime module atom, not an OO object receiver.
        let source = "defmodule Client do\n  def convert(value), do: value\n  def run(module, value), do: module.convert(value)\nend\n";
        let built = graph_with_facts(&[("lib/client.ex", source)]);
        let caller = function(&built.nodes, "Client.run");
        inventory(&built, &[caller, function(&built.nodes, "Client.convert")]);
        site(
            &built,
            "lib/client.ex",
            source,
            "module.convert(value)",
            caller,
            &[],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn missing_remote_module_does_not_capture_a_cross_file_function() {
        // Vendor.Codec is a valid external dependency absent from this graph.
        let source =
            "defmodule Client do\n  def run(value), do: Vendor.Codec.convert(value)\nend\n";
        let built = graph_with_facts(&[
            ("lib/client.ex", source),
            (
                "lib/decoy.ex",
                "defmodule Decoy do\n  def convert(value), do: value\nend\n",
            ),
        ]);
        let caller = function(&built.nodes, "Client.run");
        inventory(&built, &[caller, function(&built.nodes, "Decoy.convert")]);
        site(
            &built,
            "lib/client.ex",
            source,
            "Vendor.Codec.convert(value)",
            caller,
            &[],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn dynamic_module_call_does_not_capture_a_foreign_function() {
        let source =
            "defmodule Client do\n  def run(module, value), do: module.convert(value)\nend\n";
        let built = graph_with_facts(&[
            ("lib/client.ex", source),
            ("decoy.c", "int convert(int value) { return value; }\n"),
        ]);
        let caller = function(&built.nodes, "Client.run");
        let decoys: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "convert")
            .collect();
        assert_eq!(decoys.len(), 1, "one actual foreign decoy");
        inventory(&built, &[caller, decoys[0]]);
        site(
            &built,
            "lib/client.ex",
            source,
            "module.convert(value)",
            caller,
            &[],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn map_and_struct_callable_fields_do_not_execute_a_named_function() {
        // Accessing a function-valued field and invoking it uses `.()`;
        // `record.convert(value)` would instead be a remote module invocation.
        for (file, source, qualified) in [
            (
                "lib/map.ex",
                "defmodule MapClient do\n  def convert(value), do: value\n  def run(%{convert: _} = record, value), do: record.convert.(value)\nend\n",
                "MapClient",
            ),
            (
                "lib/record.ex",
                "defmodule Record do\n  defstruct [:convert]\nend\ndefmodule StructClient do\n  def convert(value), do: value\n  def run(%Record{} = record, value), do: record.convert.(value)\nend\n",
                "StructClient",
            ),
        ] {
            let built = graph_with_facts(&[(file, source)]);
            let caller = function(&built.nodes, &format!("{qualified}.run"));
            inventory(
                &built,
                &[
                    caller,
                    function(&built.nodes, &format!("{qualified}.convert")),
                ],
            );
            site(&built, file, source, "record.convert.(value)", caller, &[]);
            exact_calls(&built.nodes, &built.edges, caller, &[]);
        }
    }

    #[test]
    fn static_module_alias_and_local_calls_keep_exact_arity_targets() {
        let source = r#"defmodule Codec do
  def convert(value), do: value
  def convert(value, extra), do: {value, extra}
end
defmodule Decoy do
  def convert(value), do: value
end
defmodule Client do
  alias Codec, as: Chosen
  def convert(value), do: value
  def aliased(value), do: Chosen.convert(value)
  def qualified(value), do: Codec.convert(value, value)
  def local(value), do: convert(value)
end
"#;
        let built = graph_with_facts(&[("lib/static.ex", source)]);
        let one = definition(&built.nodes, "Codec.convert", source, "def convert(value),");
        let two = definition(
            &built.nodes,
            "Codec.convert",
            source,
            "def convert(value, extra),",
        );
        let local = function(&built.nodes, "Client.convert");
        let aliased = function(&built.nodes, "Client.aliased");
        let qualified = function(&built.nodes, "Client.qualified");
        let local_caller = function(&built.nodes, "Client.local");
        inventory(
            &built,
            &[
                one,
                two,
                local,
                aliased,
                qualified,
                local_caller,
                function(&built.nodes, "Decoy.convert"),
            ],
        );
        for (caller, call, target) in [
            (aliased, "Chosen.convert(value)", one),
            (qualified, "Codec.convert(value, value)", two),
            (local_caller, "convert(value)", local),
        ] {
            // The local spelling also occurs inside the qualified call; derive
            // its unique written site from the complete declaration instead.
            if caller.id == local_caller.id {
                let marker = "def local(value), do: convert(value)";
                let start = source.find(marker).unwrap() + marker.find(call).unwrap();
                let facts = call_facts_for_span(&built, "lib/static.ex", start, start + call.len());
                assert_eq!(facts.len(), 1, "retain local call evidence");
                assert_eq!(facts[0].from, "Client.local");
                let (nodes, edges) =
                    graph_from_call_spans(&built, "lib/static.ex", &[(start, start + call.len())]);
                exact_calls(&nodes, &edges, caller, &[target]);
            } else {
                site(&built, "lib/static.ex", source, call, caller, &[target]);
            }
            exact_calls(&built.nodes, &built.edges, caller, &[target]);
        }
    }

    #[test]
    fn remote_capture_creation_does_not_execute_known_or_dynamic_modules() {
        let source = "defmodule Codec do\n  def convert(value), do: value\nend\ndefmodule Client do\n  def known(), do: &Codec.convert/1\n  def dynamic(module), do: &module.convert/1\n  def actual(value), do: Codec.convert(value)\nend\n";
        let built = graph_with_facts(&[("lib/capture.ex", source)]);
        let target = function(&built.nodes, "Codec.convert");
        let known = function(&built.nodes, "Client.known");
        let dynamic = function(&built.nodes, "Client.dynamic");
        let actual = function(&built.nodes, "Client.actual");
        inventory(&built, &[target, known, dynamic, actual]);
        for (caller, capture) in [(known, "&Codec.convert/1"), (dynamic, "&module.convert/1")] {
            let start = source.find(capture).unwrap();
            assert!(
                call_facts_in_span(&built, "lib/capture.ex", start, start + capture.len())
                    .is_empty(),
                "capture creation is a reference, not execution"
            );
            exact_calls(&built.nodes, &built.edges, caller, &[]);
        }
        site(
            &built,
            "lib/capture.ex",
            source,
            "Codec.convert(value)",
            actual,
            &[target],
        );
        exact_calls(&built.nodes, &built.edges, actual, &[target]);
    }
}
