//! Ruby-specific graph acceptance gaps beyond the existing depth smoke tests,
//! ecommerce count floors, basic constructor/field tests, and include-order MRO.
//! These tests use native extraction and graph materialization; required failures
//! deliberately remain failures until a separately authorized implementation fix.
use super::*;

fn method<'a>(nodes: &'a [Node], qualified: &str) -> &'a Node {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|n| {
            n.node_type == NodeType::Function && n.qualified_name.as_deref() == Some(qualified)
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected one Ruby method {qualified}; nodes={nodes:#?}"
    );
    matches[0]
}

fn callees(nodes: &[Node], edges: &[Edge], caller: &str) -> std::collections::BTreeSet<String> {
    let caller = method(nodes, caller);
    edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Calls && e.from == caller.id)
        .map(|e| {
            let target = nodes
                .iter()
                .find(|n| n.id == e.to)
                .expect("call endpoint exists");
            target
                .qualified_name
                .as_deref()
                .unwrap_or(target.name.as_str())
                .to_owned()
        })
        .collect()
}

#[test]
fn instance_and_class_methods_with_the_same_name_have_separate_dispatch() {
    let (nodes, edges) = graph(&[(
        "lib/account.rb",
        r#"
class Account
  def balance; 1; end
  def self.balance; 2; end
  def run; balance(); end
  def self.run; balance(); end
end
"#,
    )]);
    assert_ne!(
        method(&nodes, "Account#balance").id,
        method(&nodes, "Account.balance").id
    );
    assert_eq!(
        callees(&nodes, &edges, "Account#run"),
        ["Account#balance".to_owned()].into()
    );
    assert_eq!(
        callees(&nodes, &edges, "Account.run"),
        ["Account.balance".to_owned()].into()
    );
}

#[test]
fn reopened_class_links_calls_to_a_method_declared_in_another_file() {
    let (nodes, edges) = graph(&[
        (
            "lib/billing/base.rb",
            "module Billing\n  class Ledger\n    def normalize; 1; end\n  end\nend\n",
        ),
        (
            "lib/billing/reopened.rb",
            "module Billing\n  class Ledger\n    def submit; normalize(); end\n  end\nend\n",
        ),
        (
            "lib/unrelated.rb",
            "class Other\n  def normalize; 2; end\nend\n",
        ),
    ]);
    method(&nodes, "Other#normalize");
    assert_eq!(
        callees(&nodes, &edges, "Billing::Ledger#submit"),
        ["Billing::Ledger#normalize".to_owned()].into()
    );
}

#[test]
fn explicit_namespace_receivers_do_not_bind_to_sibling_constants() {
    let (nodes, edges) = graph(&[(
        "lib/services.rb",
        r#"
module PublicApi
  class Service
    def self.fetch; 1; end
  end
end
module PrivateApi
  class Service
    def self.fetch; 2; end
  end
  class Client
    def call; PublicApi::Service.fetch(); end
  end
end
"#,
    )]);
    method(&nodes, "PrivateApi::Service.fetch");
    assert_eq!(
        callees(&nodes, &edges, "PrivateApi::Client#call"),
        ["PublicApi::Service.fetch".to_owned()].into()
    );
}

#[test]
fn interpolating_heredocs_execute_calls_but_quoted_heredocs_do_not() {
    let (nodes, edges) = graph(&[(
        "lib/messages.rb",
        r##"
class Messages
  def live; "ok"; end
  def ghost; "never called"; end
  def render
    active = <<~TEXT
      #{live()}
    TEXT
    inert = <<~'TEXT'
      #{ghost()}
    TEXT
    # ghost()
    [active, inert, 'ghost()']
  end
end
"##,
    )]);
    method(&nodes, "Messages#ghost");
    assert_eq!(
        callees(&nodes, &edges, "Messages#render"),
        ["Messages#live".to_owned()].into()
    );
}

#[test]
fn rescue_and_ensure_calls_belong_to_the_enclosing_method() {
    let (nodes, edges) = graph(&[(
        "lib/worker.rb",
        r#"
class Worker
  def perform; 1; end
  def recover; 2; end
  def cleanup; 3; end
  def run
    begin
      perform()
    rescue StandardError
      recover()
    ensure
      cleanup()
    end
  end
  def idle; nil; end
end
"#,
    )]);
    assert_eq!(
        callees(&nodes, &edges, "Worker#run"),
        [
            "Worker#perform".to_owned(),
            "Worker#recover".to_owned(),
            "Worker#cleanup".to_owned()
        ]
        .into()
    );
    assert!(callees(&nodes, &edges, "Worker#idle").is_empty());
}

#[test]
fn singleton_class_syntax_preserves_class_side_identity_and_source_spans() {
    let source = "# café 🐈\nclass Registry\n  class << self\n    def lookup; 1; end\n    def run; lookup(); end\n  end\n  def lookup; 2; end\nend\n";
    let (nodes, edges) = graph(&[("lib/registry.rb", source)]);
    let class_lookup = method(&nodes, "Registry.lookup");
    assert_ne!(class_lookup.id, method(&nodes, "Registry#lookup").id);
    let (start, end) = (
        class_lookup.start_byte.expect("method start") as usize,
        class_lookup.end_byte.expect("method end") as usize,
    );
    assert_eq!(&source[start..end], "def lookup; 1; end");
    assert_eq!(
        callees(&nodes, &edges, "Registry.run"),
        ["Registry.lookup".to_owned()].into()
    );
}

mod receiver_binding_contract {
    use super::*;
    use std::collections::BTreeSet;

    fn function<'a>(built: &'a AcceptanceGraph, file: &str, name: &str) -> &'a Node {
        let found: Vec<_> = built
            .nodes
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
        assert_eq!(found.len(), 1, "expected one {file}:{name}: {found:#?}");
        found[0]
    }

    fn inventory(built: &AcceptanceGraph) {
        // File/module executable callables are genuine native declarations too.
        // Preserve them together with all source methods, without filtering any
        // callable role or guessing that an unfamiliar name is a phantom.
        let native: BTreeSet<_> = built
            .extractions
            .iter()
            .flat_map(|extraction| {
                extraction
                    .symbols
                    .iter()
                    .filter(|symbol| {
                        matches!(
                            symbol.symbol_type,
                            rgctl_plugin_api::SymbolType::Function
                                | rgctl_plugin_api::SymbolType::Method
                        )
                    })
                    .map(|symbol| (symbol.name.clone(), symbol.qualified_name.clone()))
            })
            .collect();
        let actual: BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| {
                (
                    node.name.to_string(),
                    node.qualified_name.as_deref().map(str::to_owned),
                )
            })
            .collect();
        assert_eq!(
            actual, native,
            "retain native callables without invented callees"
        );
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Function)
                .count(),
            native.len()
        );
    }

    fn targets(edges: &[Edge], caller: &Node, expected: &[&Node]) {
        let actual: BTreeSet<_> = edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
            .map(|edge| edge.to)
            .collect();
        assert_eq!(
            actual,
            expected.iter().map(|node| node.id).collect(),
            "receiver calls must retain exactly the source-supported declaration targets"
        );
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        selector: &str,
        caller: &Node,
        expected: &[&Node],
    ) {
        assert_eq!(source.matches(invocation).count(), 1);
        let at = source.find(invocation).expect("written call");
        let facts = call_facts_at(built, file, at);
        assert_eq!(
            facts.len(),
            1,
            "retain original native call evidence: {facts:#?}"
        );
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        assert_eq!(
            facts[0].to.rsplit(['#', '.']).next(),
            Some(selector),
            "retain the source selector, including a canonical target if supplied"
        );
        let extraction = built
            .extractions
            .iter()
            .find(|extraction| extraction.path.ends_with(file))
            .unwrap();
        assert_eq!(
            native_call_span(extraction, facts[0]),
            Some((at, at + invocation.len()))
        );
        let (nodes, edges) = graph_from_call_sites(built, file, &[at]);
        assert_eq!(
            nodes.iter().map(|node| node.id).collect::<BTreeSet<_>>(),
            built
                .nodes
                .iter()
                .map(|node| node.id)
                .collect::<BTreeSet<_>>(),
            "selecting native calls must preserve every declaration"
        );
        targets(&edges, caller, expected);
    }

    #[test]
    fn unknown_parameter_receiver_does_not_capture_same_file_top_level_method() {
        let source = "def convert(value); value; end\ndef run(value); value.convert(1); end\n";
        let built = graph_with_facts(&[("receiver_same.rb", source)]);
        let run = function(&built, "receiver_same.rb", "run");
        function(&built, "receiver_same.rb", "convert");
        inventory(&built);
        site(
            &built,
            "receiver_same.rb",
            source,
            "value.convert(1)",
            "convert",
            run,
            &[],
        );
        targets(&built.edges, run, &[]);
    }

    #[test]
    fn unknown_parameter_receiver_does_not_capture_cross_file_method() {
        let source = "def run(value); value.convert(1); end\n";
        let built = graph_with_facts(&[
            ("receiver_cross.rb", source),
            (
                "unrelated.rb",
                "class Unrelated\n  def convert(value); value; end\nend\n",
            ),
        ]);
        let run = function(&built, "receiver_cross.rb", "run");
        method(&built.nodes, "Unrelated#convert");
        inventory(&built);
        site(
            &built,
            "receiver_cross.rb",
            source,
            "value.convert(1)",
            "convert",
            run,
            &[],
        );
        targets(&built.edges, run, &[]);
    }

    #[test]
    fn unknown_parameter_receiver_does_not_capture_foreign_function() {
        let source = "def run(value); value.convert(1); end\n";
        let built = graph_with_facts(&[
            ("receiver_foreign.rb", source),
            ("foreign.c", "int convert(int value) { return value; }\n"),
        ]);
        let run = function(&built, "receiver_foreign.rb", "run");
        function(&built, "foreign.c", "convert");
        inventory(&built);
        site(
            &built,
            "receiver_foreign.rb",
            source,
            "value.convert(1)",
            "convert",
            run,
            &[],
        );
        targets(&built.edges, run, &[]);
    }

    #[test]
    fn unknown_parameter_does_not_infer_the_only_matching_class() {
        // Ruby permits external objects and monkeypatching. A lone matching
        // declaration supplies no source proof of this parameter's class.
        let source = "class Unrelated\n  def convert(value); value; end\nend\ndef run(value); value.convert(1); end\n";
        let built = graph_with_facts(&[("receiver_dynamic.rb", source)]);
        let run = function(&built, "receiver_dynamic.rb", "run");
        method(&built.nodes, "Unrelated#convert");
        inventory(&built);
        site(
            &built,
            "receiver_dynamic.rb",
            source,
            "value.convert(1)",
            "convert",
            run,
            &[],
        );
        targets(&built.edges, run, &[]);
    }

    #[test]
    fn self_bare_and_explicit_class_calls_retain_exact_source_contracts() {
        let source = "def helper(value); value; end\ndef free_run; helper(1); end\nclass Converter\n  def convert(value); value; end\n  def self.convert(value); value; end\n  def run; self.convert(1); convert(2); Converter.convert(3); end\nend\nclass Unrelated\n  def convert(value); value; end\nend\n";
        let built = graph_with_facts(&[("receiver_known.rb", source)]);
        let run = method(&built.nodes, "Converter#run");
        let instance = method(&built.nodes, "Converter#convert");
        let class_side = method(&built.nodes, "Converter.convert");
        method(&built.nodes, "Unrelated#convert");
        let free_run = function(&built, "receiver_known.rb", "free_run");
        let helper = function(&built, "receiver_known.rb", "helper");
        inventory(&built);
        site(
            &built,
            "receiver_known.rb",
            source,
            "self.convert(1)",
            "convert",
            run,
            &[instance],
        );
        site(
            &built,
            "receiver_known.rb",
            source,
            "convert(2)",
            "convert",
            run,
            &[instance],
        );
        site(
            &built,
            "receiver_known.rb",
            source,
            "Converter.convert(3)",
            "convert",
            run,
            &[class_side],
        );
        site(
            &built,
            "receiver_known.rb",
            source,
            "helper(1)",
            "helper",
            free_run,
            &[helper],
        );
        targets(&built.edges, run, &[instance, class_side]);
        targets(&built.edges, free_run, &[helper]);
    }

    #[test]
    fn constructor_proven_receiver_retains_its_concrete_method() {
        let source = "class Converter\n  def initialize; end\n  def convert(value); value; end\nend\nclass Unrelated\n  def convert(value); value; end\nend\ndef run\n  value = Converter.new()\n  value.convert(1)\nend\n";
        let built = graph_with_facts(&[("receiver_constructed.rb", source)]);
        let run = function(&built, "receiver_constructed.rb", "run");
        let convert = method(&built.nodes, "Converter#convert");
        method(&built.nodes, "Converter.<init>");
        method(&built.nodes, "Unrelated#convert");
        inventory(&built);
        site(
            &built,
            "receiver_constructed.rb",
            source,
            "value.convert(1)",
            "convert",
            run,
            &[convert],
        );
        // The selected original member-call evidence isolates this contract
        // from Ruby's separate Class#new/initialize construction semantics.
    }
}
