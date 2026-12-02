//! Audited ERB plugin units, depth/AST tests, correctness-matrix dependencies,
//! ordinal identity, shared writeback and metamorphic tests. Existing coverage
//! checks basic block kinds, variable/fact regex presence and stable block names.
//! Contracts below pin executable-vs-inert Ruby text, escaping, per-block and
//! cross-template dependency ownership, fact deduplication, and trimmed UTF8 spans.
//! This Puppet-oriented plugin models template blocks, not arbitrary Ruby calls
//! or Rails rendering. Native populate_graph runs every required graph stage.
//! All fixtures were compiled through Ruby's standard ERB with trim_mode "-".
use super::*;
use std::collections::BTreeSet;

fn block<'a>(nodes: &'a [Node], file: &str, name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Variable
                && node.name.as_str() == name
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
        })
        .collect();
    assert_eq!(found.len(), 1, "expected one {file}:{name}: {nodes:#?}");
    found[0]
}

fn exact_dependencies(
    nodes: &[Node],
    edges: &[Edge],
    owner: &Node,
    kind: EdgeType,
    expected: &[&str],
) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.from == owner.id && edge.edge_type == kind)
        .map(|edge| {
            let target = nodes
                .iter()
                .find(|node| node.id == edge.to)
                .expect("dependency endpoint");
            match kind {
                EdgeType::Uses => assert_eq!(target.node_type, NodeType::PuppetVariable),
                EdgeType::UsesFact => assert_eq!(target.node_type, NodeType::PuppetFact),
                _ => unreachable!("ERB acceptance helper handles variable and fact dependencies"),
            }
            target
                .qualified_name
                .as_deref()
                .unwrap_or(target.name.as_str())
                .to_owned()
        })
        .collect();
    let expected: BTreeSet<_> = expected.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(
        actual, expected,
        "wrong {kind:?} dependencies for {owner:?}; nodes={nodes:#?}; edges={edges:#?}"
    );
}

#[test]
fn erb_comments_and_html_text_do_not_create_variable_or_fact_dependencies() {
    let (nodes, edges) = graph(&[(
        "templates/comments.erb",
        "<p>@html_text @facts['text']</p>\n<%# @ghost @facts['ghost'] %>\n<%= @live %>\n",
    )]);
    let comment = block(&nodes, "comments.erb", "erb:comment#1");
    exact_dependencies(&nodes, &edges, comment, EdgeType::Uses, &[]);
    exact_dependencies(&nodes, &edges, comment, EdgeType::UsesFact, &[]);
    exact_dependencies(
        &nodes,
        &edges,
        block(&nodes, "comments.erb", "erb:output#1"),
        EdgeType::Uses,
        &["$live"],
    );
    assert!(
        !nodes.iter().any(|node| matches!(
            node.qualified_name.as_deref(),
            Some("$html_text" | "$ghost" | "@facts['text']" | "@facts['ghost']")
        )),
        "inert template text created dependency targets"
    );
}

#[test]
fn ruby_quoted_strings_and_regex_literals_are_inert_but_interpolation_reads_variables() {
    let (nodes, edges) = graph(&[(
        "templates/literals.erb",
        r##"<%= '@quoted' %>
<%= /@pattern/.source %>
<%= "#{@live}" %>
"##,
    )]);
    for name in ["erb:output#1", "erb:output#2"] {
        exact_dependencies(
            &nodes,
            &edges,
            block(&nodes, "literals.erb", name),
            EdgeType::Uses,
            &[],
        );
    }
    exact_dependencies(
        &nodes,
        &edges,
        block(&nodes, "literals.erb", "erb:output#3"),
        EdgeType::Uses,
        &["$live"],
    );
}

#[test]
fn ruby_line_comments_inside_directives_do_not_add_dependency_edges() {
    let (nodes, edges) = graph(&[(
        "templates/ruby_comments.erb",
        "<% value = @live # @ghost @facts['comment']\n%>\n<%= value %>\n",
    )]);
    let code = block(&nodes, "ruby_comments.erb", "erb:code#1");
    exact_dependencies(&nodes, &edges, code, EdgeType::Uses, &["$live"]);
    exact_dependencies(&nodes, &edges, code, EdgeType::UsesFact, &[]);
    exact_dependencies(
        &nodes,
        &edges,
        block(&nodes, "ruby_comments.erb", "erb:output#1"),
        EdgeType::Uses,
        &[],
    );
}

#[test]
fn same_named_blocks_in_different_templates_keep_their_own_dependencies() {
    let (nodes, edges) = graph(&[
        ("templates/left.erb", "<%= @left %>\n"),
        ("templates/right.erb", "<%= @right %>\n"),
    ]);
    let left = block(&nodes, "left.erb", "erb:output#1");
    let right = block(&nodes, "right.erb", "erb:output#1");
    assert_ne!(
        left.id, right.id,
        "template-local ordinals collapsed across files"
    );
    exact_dependencies(&nodes, &edges, left, EdgeType::Uses, &["$left"]);
    exact_dependencies(&nodes, &edges, right, EdgeType::Uses, &["$right"]);
}

#[test]
fn repeated_fact_reads_share_one_target_and_one_edge_per_block() {
    let built = graph_with_facts(&[(
        "templates/facts.erb",
        "<%= @facts['os']['family'] + @facts['os']['family'] %>\n<%= @facts['os']['family'] %>\n",
    )]);
    let nodes = built.nodes;
    let fact_name = "@facts['os']['family']";
    let targets: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::PuppetFact
                && node.qualified_name.as_deref() == Some(fact_name)
        })
        .collect();
    assert_eq!(
        targets.len(),
        1,
        "repeated accesses should share the same fact target"
    );
    let native_reads: Vec<_> = built
        .extractions
        .iter()
        .flat_map(|extraction| &extraction.relations)
        .filter(|relation| {
            relation.relation_type == rgctl_plugin_api::RelationType::UsesFact
                && relation.to == fact_name
        })
        .collect();
    assert_eq!(native_reads.len(), 3, "retain all native fact reads");
    for (name, expected_reads) in [("erb:output#1", 2), ("erb:output#2", 1)] {
        let source_owner = built.extractions[0]
            .symbols
            .iter()
            .find(|symbol| symbol.name == name)
            .expect("native ERB block");
        let source_name = source_owner
            .qualified_name
            .as_deref()
            .unwrap_or(&source_owner.name);
        assert_eq!(
            native_reads
                .iter()
                .filter(|relation| relation.from == source_name)
                .count(),
            expected_reads,
            "retain native read multiplicity for {name}"
        );
    }

    // Native reads retain occurrence multiplicity; the production snapshot
    // materializes one semantic edge per (source, target, relation type).
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("facts.snapshot.bin");
    rgctl_graph::write_columnar_from_nodes_edges(nodes.clone(), built.edges, &path).unwrap();
    let snapshot = rgctl_graph::SnapshotNodeStore::open(&path).unwrap();
    let mut edges = Vec::new();
    snapshot
        .for_each_edge(|from, to, kind| {
            edges.push(Edge::new(from, to, kind));
            Ok(())
        })
        .unwrap();

    for name in ["erb:output#1", "erb:output#2"] {
        let owner = block(&nodes, "facts.erb", name);
        exact_dependencies(&nodes, &edges, owner, EdgeType::UsesFact, &[fact_name]);
        exact_dependencies(&nodes, &edges, owner, EdgeType::Uses, &[]);
        assert_eq!(
            edges
                .iter()
                .filter(|edge| edge.from == owner.id
                    && edge.to == targets[0].id
                    && edge.edge_type == EdgeType::UsesFact)
                .count(),
            1,
            "duplicate source reads created duplicate graph edges"
        );
    }
}

#[test]
fn multiline_control_tags_and_outputs_keep_exact_dependency_ownership() {
    let (nodes, edges) = graph(&[(
        "templates/conditional.erb",
        "<% if @enabled %>\n<%= @title %>\n<% else %>\n<%= @fallback %>\n<% end %>\n",
    )]);
    for (name, expected) in [
        ("erb:code#1", vec!["$enabled"]),
        ("erb:output#1", vec!["$title"]),
        ("erb:code#2", vec![]),
        ("erb:output#2", vec!["$fallback"]),
        ("erb:code#3", vec![]),
    ] {
        exact_dependencies(
            &nodes,
            &edges,
            block(&nodes, "conditional.erb", name),
            EdgeType::Uses,
            &expected,
        );
    }
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Variable && node.name.starts_with("erb:"))
            .count(),
        5
    );
}

#[test]
fn trimmed_multiline_tags_keep_utf8_source_spans_and_file_containment() {
    let source = "π 😀\n<% items =\n @items\n-%>\n<%= @title -%>\n";
    let (nodes, edges) = graph(&[("templates/trimmed.erb", source)]);
    let file = nodes
        .iter()
        .find(|node| node.node_type == NodeType::File)
        .expect("template file");
    for (name, text, target) in [
        ("erb:code#1", "<% items =\n @items\n-%>", "$items"),
        ("erb:output#1", "<%= @title -%>", "$title"),
    ] {
        let owner = block(&nodes, "trimmed.erb", name);
        let (start, end) = owner
            .start_byte
            .zip(owner.end_byte)
            .expect("ERB declaration span");
        assert_eq!(&source[start as usize..end as usize], text);
        assert!(edges.iter().any(|edge| edge.edge_type == EdgeType::Contains
            && edge.from == file.id
            && edge.to == owner.id));
        exact_dependencies(&nodes, &edges, owner, EdgeType::Uses, &[target]);
    }
}

#[test]
fn escaped_output_delimiters_render_literal_text_without_an_executable_block() {
    let (nodes, edges) = graph(&[(
        "templates/escaped.erb",
        "literal <%%= @ghost %>\n<%= @live %>\n",
    )]);
    let outputs: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Variable && node.name.starts_with("erb:output#"))
        .collect();
    assert_eq!(
        outputs.len(),
        1,
        "escaped ERB delimiter created an executable output block"
    );
    exact_dependencies(&nodes, &edges, outputs[0], EdgeType::Uses, &["$live"]);
    assert!(
        !nodes
            .iter()
            .any(|node| node.qualified_name.as_deref() == Some("$ghost")),
        "escaped output text created a variable dependency"
    );
}

#[path = "erb_execution.rs"]
mod execution;
