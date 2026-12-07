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

mod receiver_binding_contract {
    use super::*;

    // ERB's native contract is dependency extraction, not Ruby call extraction.
    // These fixtures guard against selector-based graph invention while retaining
    // the actual block declarations and supported executable Ruby reads.
    fn template(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        blocks: &[(&str, &str, &[&str], &[&str])],
        invocations: &[&str],
    ) {
        let extraction = built
            .extractions
            .iter()
            .find(|item| item.path.ends_with(file))
            .expect("native template extraction");
        let mut expected = Vec::new();
        for &(name, markup, variables, facts) in blocks {
            assert_eq!(source.matches(markup).count(), 1);
            let start = source.find(markup).unwrap() as u32;
            let end = start + markup.len() as u32;
            expected.push((name.to_owned(), Some(start), Some(end)));
            let owner = block(&built.nodes, file, name);
            assert_eq!((owner.start_byte, owner.end_byte), (Some(start), Some(end)));
            exact_dependencies(&built.nodes, &built.edges, owner, EdgeType::Uses, variables);
            exact_dependencies(&built.nodes, &built.edges, owner, EdgeType::UsesFact, facts);
            let targets: BTreeSet<_> = built
                .edges
                .iter()
                .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == owner.id)
                .map(|edge| edge.to)
                .collect();
            assert!(
                targets.is_empty(),
                "ERB block invented call targets: {targets:?}"
            );
            let file_node = built
                .nodes
                .iter()
                .find(|node| {
                    node.node_type == NodeType::File
                        && node.file_path.as_deref() == owner.file_path.as_deref()
                })
                .expect("template file declaration");
            assert!(
                built
                    .edges
                    .iter()
                    .any(|edge| edge.edge_type == EdgeType::Contains
                        && edge.from == file_node.id
                        && edge.to == owner.id)
            );
        }
        let mut actual: Vec<_> = extraction
            .symbols
            .iter()
            .map(|symbol| {
                assert_eq!(symbol.symbol_type, rgctl_plugin_api::SymbolType::Variable);
                (symbol.name.clone(), symbol.start_byte, symbol.end_byte)
            })
            .collect();
        actual.sort();
        expected.sort();
        assert_eq!(
            actual, expected,
            "retain every native template block declaration"
        );
        let graph_blocks: BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                    && node.node_type != NodeType::File
            })
            .map(|node| (node.name.to_string(), node.start_byte, node.end_byte))
            .collect();
        assert_eq!(graph_blocks, expected.into_iter().collect());
        for invocation in invocations {
            let starts: Vec<_> = source.match_indices(invocation).map(|(at, _)| at).collect();
            assert!(!starts.is_empty(), "written embedded invocation");
            for at in starts {
                assert!(
                    call_facts_at(built, file, at).is_empty(),
                    "ERB currently emits dependencies, not native Ruby Calls at {at}"
                );
            }
        }
        assert!(
            extraction
                .relations
                .iter()
                .all(|relation| relation.relation_type != rgctl_plugin_api::RelationType::Calls)
        );
        let native: BTreeSet<_> = built
            .extractions
            .iter()
            .flat_map(|item| {
                item.symbols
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
        let graph: BTreeSet<_> = built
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
            graph, native,
            "retain all actual callables, including synthetic native declarations"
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

    fn declared(built: &AcceptanceGraph, file: &str, qualified: &str) {
        let found: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Function
                    && node
                        .file_path
                        .as_deref()
                        .is_some_and(|path| path.ends_with(file))
                    && node.qualified_name.as_deref() == Some(qualified)
            })
            .collect();
        assert_eq!(
            found.len(),
            1,
            "retain actual declaration {file}:{qualified}"
        );
    }

    #[test]
    fn unknown_instance_receiver_does_not_capture_embedded_template_helper() {
        let source = "<% def render_label; 'helper'; end %>\n<%= @input.render_label() + @facts['os']['name'] %>\n";
        let built = graph_with_facts(&[("templates/helper.erb", source)]);
        template(
            &built,
            "templates/helper.erb",
            source,
            &[
                (
                    "erb:code#1",
                    "<% def render_label; 'helper'; end %>",
                    &[],
                    &[],
                ),
                (
                    "erb:output#1",
                    "<%= @input.render_label() + @facts['os']['name'] %>",
                    &["$input"],
                    &["@facts['os']['name']"],
                ),
            ],
            &["@input.render_label()"],
        );
    }

    #[test]
    fn unknown_instance_receiver_does_not_capture_adjacent_ruby_helper() {
        let source = "<%= @input.render_label() %>\n";
        let built = graph_with_facts(&[
            ("templates/card.erb", source),
            ("templates/card.rb", "def render_label; 'unrelated'; end\n"),
        ]);
        declared(&built, "templates/card.rb", "render_label");
        template(
            &built,
            "templates/card.erb",
            source,
            &[(
                "erb:output#1",
                "<%= @input.render_label() %>",
                &["$input"],
                &[],
            )],
            &["@input.render_label()"],
        );
    }

    #[test]
    fn input_receiver_does_not_capture_cross_directory_ruby_method() {
        let source = "<% input = @input %>\n<%= input.render_label() %>\n";
        let built = graph_with_facts(&[
            ("templates/card.erb", source),
            (
                "lib/unrelated.rb",
                "class Unrelated\n  def render_label; 'decoy'; end\nend\n",
            ),
        ]);
        declared(&built, "lib/unrelated.rb", "Unrelated#render_label");
        template(
            &built,
            "templates/card.erb",
            source,
            &[
                ("erb:code#1", "<% input = @input %>", &["$input"], &[]),
                ("erb:output#1", "<%= input.render_label() %>", &[], &[]),
            ],
            &["input.render_label()"],
        );
    }

    #[test]
    fn unknown_receiver_does_not_capture_unique_foreign_c_function() {
        let source = "<%= @input.render_label() %>\n";
        let built = graph_with_facts(&[
            ("templates/card.erb", source),
            ("native/labels.c", "int render_label(void) { return 7; }\n"),
        ]);
        declared(&built, "native/labels.c", "labels::render_label");
        template(
            &built,
            "templates/card.erb",
            source,
            &[(
                "erb:output#1",
                "<%= @input.render_label() %>",
                &["$input"],
                &[],
            )],
            &["@input.render_label()"],
        );
    }

    #[test]
    fn local_receiver_and_bare_invocations_preserve_supported_template_evidence() {
        // Both invocations are valid source-proven Ruby. ERB currently retains
        // their block and dependency evidence but does not expose Ruby methods
        // or Calls. This is an extraction coverage limit, not a receiver resolver test.
        let source = "<p>@ghost.render_label()</p>\n<%# @comment.render_label() %>\n<% class LocalLabel; def render_label; 'local'; end; end; local = LocalLabel.new; def helper; 'bare'; end %>\n<%= local.render_label() + helper() + @suffix %>\n";
        let built = graph_with_facts(&[("templates/local.erb", source)]);
        template(
            &built,
            "templates/local.erb",
            source,
            &[
                ("erb:comment#1", "<%# @comment.render_label() %>", &[], &[]),
                (
                    "erb:code#1",
                    "<% class LocalLabel; def render_label; 'local'; end; end; local = LocalLabel.new; def helper; 'bare'; end %>",
                    &[],
                    &[],
                ),
                (
                    "erb:output#1",
                    "<%= local.render_label() + helper() + @suffix %>",
                    &["$suffix"],
                    &[],
                ),
            ],
            &[
                "local.render_label()",
                "helper()",
                "@ghost.render_label()",
                "@comment.render_label()",
            ],
        );
        assert!(
            !built
                .nodes
                .iter()
                .any(|node| matches!(node.qualified_name.as_deref(), Some("$ghost" | "$comment")))
        );
    }

    #[test]
    fn ruby_bare_call_positive_survives_beside_unsupported_erb_receiver() {
        let source = "<%= @input.render_label() %>\n";
        let ruby = "class Labels\n  def render_label; 'label'; end\n  def render; render_label(); end\nend\n";
        let built = graph_with_facts(&[("templates/card.erb", source), ("lib/labels.rb", ruby)]);
        declared(&built, "lib/labels.rb", "Labels#render_label");
        declared(&built, "lib/labels.rb", "Labels#render");
        template(
            &built,
            "templates/card.erb",
            source,
            &[(
                "erb:output#1",
                "<%= @input.render_label() %>",
                &["$input"],
                &[],
            )],
            &["@input.render_label()"],
        );
        let at = ruby.find("render_label()").unwrap();
        let facts = call_facts_at(&built, "lib/labels.rb", at);
        assert_eq!(
            facts.len(),
            1,
            "retain genuine native Ruby bare call evidence"
        );
        assert_eq!(facts[0].from, "Labels#render");
        assert_eq!(facts[0].to.rsplit(['#', '.']).next(), Some("render_label"));
        let extraction = built
            .extractions
            .iter()
            .find(|item| item.path.ends_with("lib/labels.rb"))
            .unwrap();
        assert_eq!(
            native_call_span(extraction, facts[0]),
            Some((at, at + "render_label()".len()))
        );
        let caller = built
            .nodes
            .iter()
            .find(|node| node.qualified_name.as_deref() == Some("Labels#render"))
            .unwrap();
        let targets: BTreeSet<_> = built
            .edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
            .map(|edge| {
                built
                    .nodes
                    .iter()
                    .find(|node| node.id == edge.to)
                    .unwrap()
                    .qualified_name
                    .as_deref()
                    .unwrap()
            })
            .collect();
        assert_eq!(targets, ["Labels#render_label"].into());
    }
}
