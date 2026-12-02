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
