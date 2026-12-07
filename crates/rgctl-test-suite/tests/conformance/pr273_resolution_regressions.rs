use rgctl_extraction::{Extractor, GraphBuilder};
use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
use std::{collections::BTreeSet, path::Path, sync::Arc};

fn source_graph(path: &str, source: &str) -> (Vec<Node>, Vec<Edge>) {
    let extractor =
        Extractor::new(Arc::new(rgctl_languages::default_registry())).with_repo_root("/repo");
    let file = extractor
        .extract_file_with_source(&Path::new("/repo").join(path), source.as_bytes().to_vec())
        .unwrap();
    let mut builder = GraphBuilder::new();
    extractor.populate_graph(&[file], &mut builder).unwrap();
    builder.into_graph()
}

fn step_targets(nodes: &[Node], edges: &[Edge], caller: &str) -> BTreeSet<String> {
    let callers: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function && node.qualified_name.as_deref() == Some(caller)
        })
        .collect();
    assert_eq!(callers.len(), 1, "missing or ambiguous caller {caller}");
    edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == callers[0].id)
        .filter_map(|edge| nodes.iter().find(|node| node.id == edge.to))
        .filter(|node| node.name.as_str() == "step")
        .map(|node| node.qualified_name.as_deref().unwrap().to_owned())
        .collect()
}

#[test]
fn ruby_read_only_guards_preserve_receivers_but_mutating_joins_do_not() {
    let (nodes, edges) = source_graph(
        "guards.rb",
        r#"
class W
  def step; 1; end
end
class X
  def step; 2; end
end
class Use
  def stable(flag)
    value = W.new
    puts "probe" if flag
    value.step
  end
  def rebound(flag)
    value = W.new
    value = X.new if flag
    value.step
  end
  def loop_binding(items)
    value = W.new
    for value in items
      puts value
    end
    value.step
  end
end
"#,
    );
    assert_eq!(
        step_targets(&nodes, &edges, "Use#stable"),
        BTreeSet::from(["W#step".to_owned()])
    );
    assert!(step_targets(&nodes, &edges, "Use#rebound").is_empty());
    assert!(step_targets(&nodes, &edges, "Use#loop_binding").is_empty());
}

#[test]
fn scala_constructor_receivers_follow_exact_immutable_bindings() {
    let (nodes, edges) = source_graph(
        "Receivers.scala",
        r#"
class W { def step(): Int = 1 }
class X extends W { override def step(): Int = 2 }
class Use {
  def stable(): Int = { val value = new W(); value.step() }
  def masked(): Int = { val value = new W(); { val value = unknown(); value.step() } }
  def mutable(): Int = { var value = new W(); value = new X(); value.step() }
  def factory(): Int = { val value = unknown(); value.step() }
  def declared(): Int = { val value: W = new X(); value.step() }
  def anonymous(): Int = { val value = new W() { override def step(): Int = 3 }; value.step() }
}
"#,
    );
    assert_eq!(
        step_targets(&nodes, &edges, "Use.stable"),
        BTreeSet::from(["W.step".to_owned()])
    );
    assert_eq!(
        step_targets(&nodes, &edges, "Use.declared"),
        BTreeSet::from(["W.step".to_owned()])
    );
    for caller in ["Use.masked", "Use.mutable", "Use.factory", "Use.anonymous"] {
        assert!(
            step_targets(&nodes, &edges, caller).is_empty(),
            "speculative receiver for {caller}"
        );
    }
}

#[test]
fn kotlin_singleton_owner_is_qualified_without_capturing_shadowing_values() {
    let (nodes, edges) = source_graph(
        "Singleton.kt",
        r#"
package sample
object Singleton { fun step(): Int = 1 }
class Decoy { fun step(): Int = 2 }
fun stable(): Int = Singleton.step()
fun masked(Singleton: Decoy): Int = Singleton.step()
"#,
    );
    assert_eq!(
        step_targets(&nodes, &edges, "sample.stable"),
        BTreeSet::from(["sample.Singleton.step".to_owned()])
    );
    assert_eq!(
        step_targets(&nodes, &edges, "sample.masked"),
        BTreeSet::from(["sample.Decoy.step".to_owned()])
    );
}

#[test]
fn typescript_lexical_receiver_targets_stay_in_the_proving_file() {
    let extractor =
        Extractor::new(Arc::new(rgctl_languages::default_registry())).with_repo_root("/repo");
    let source = b"class W { step(){} run(){this.step();} }";
    let files: Vec<_> = ["first/app.ts", "second/app.ts"]
        .iter()
        .map(|path| {
            extractor
                .extract_file_with_source(&Path::new("/repo").join(path), source.to_vec())
                .unwrap()
        })
        .collect();
    let mut builder = GraphBuilder::new();
    extractor.populate_graph(&files, &mut builder).unwrap();
    let (nodes, edges) = builder.into_graph();
    let calls: Vec<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls)
        .filter_map(|edge| {
            let from = nodes.iter().find(|node| node.id == edge.from)?;
            let to = nodes.iter().find(|node| node.id == edge.to)?;
            (from.name.as_str() == "run" && to.name.as_str() == "step").then_some((from, to))
        })
        .collect();
    assert_eq!(calls.len(), 2, "both local receiver proofs must resolve");
    for (from, to) in calls {
        assert_eq!(
            from.file_path, to.file_path,
            "receiver proof crossed modules"
        );
    }
}
