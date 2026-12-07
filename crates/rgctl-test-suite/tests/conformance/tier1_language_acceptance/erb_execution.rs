//! Executable Ruby reads retain source block ownership; literal text adds no facts.
use super::*;

struct ExpectedBlock<'a> {
    name: &'a str,
    markup: &'a str,
    variables: &'a [&'a str],
    facts: &'a [&'a str],
}

fn output<'a>(
    name: &'a str,
    markup: &'a str,
    variables: &'a [&'a str],
    facts: &'a [&'a str],
) -> ExpectedBlock<'a> {
    ExpectedBlock {
        name,
        markup,
        variables,
        facts,
    }
}

fn contract(files: &[(&str, &str, &[ExpectedBlock<'_>])]) {
    let inputs: Vec<_> = files
        .iter()
        .map(|(file, source, _)| (*file, *source))
        .collect();
    let built = graph_with_facts(&inputs);
    let mut expected_native = Vec::new();
    let mut actual_native = Vec::new();
    let mut expected_nodes = Vec::new();
    let mut expected_graph = Vec::new();
    let mut expected_dependencies = BTreeSet::new();
    let mut errors = Vec::new();

    for (file, source, blocks) in files {
        let path = format!("/repo/{file}");
        expected_nodes.push((format!("{:?}", NodeType::File), path.clone()));
        let extraction = built
            .extractions
            .iter()
            .find(|item| item.path == Path::new(&path))
            .expect("exact source extraction");
        let mut expected_symbols = Vec::new();
        let mut owners = BTreeSet::new();
        for block in *blocks {
            let starts: Vec<_> = source
                .match_indices(block.markup)
                .map(|(start, _)| start)
                .collect();
            assert_eq!(
                starts.len(),
                1,
                "fixture block must have an unambiguous source span"
            );
            let start = starts[0];
            let end = start + block.markup.len();
            expected_symbols.push((block.name.to_owned(), start as u32, end as u32));
            expected_nodes.push((format!("{:?}", NodeType::Variable), block.name.to_owned()));
            owners.insert((block.name.to_owned(), start, end));
            for (kind, targets, node_type) in [
                ("variable", block.variables, NodeType::PuppetVariable),
                ("fact", block.facts, NodeType::PuppetFact),
            ] {
                for target in targets {
                    expected_native.push((
                        path.clone(),
                        block.name.to_owned(),
                        kind.to_owned(),
                        (*target).to_owned(),
                    ));
                    expected_graph.push((
                        path.clone(),
                        block.name.to_owned(),
                        kind.to_owned(),
                        (*target).to_owned(),
                    ));
                    expected_dependencies.insert((format!("{node_type:?}"), (*target).to_owned()));
                }
            }

            let native_owners: Vec<_> = extraction
                .symbols
                .iter()
                .filter(|symbol| {
                    symbol.name == block.name
                        && symbol.start_byte == Some(start as u32)
                        && symbol.end_byte == Some(end as u32)
                        && symbol.symbol_type == rgctl_plugin_api::SymbolType::Variable
                })
                .collect();
            if native_owners.len() != 1 {
                errors.push(format!(
                    "{file}: expected one native declaration for {} at {start}..{end}",
                    block.name
                ));
            }
            let graph_owners: Vec<_> = built
                .nodes
                .iter()
                .filter(|node| {
                    node.node_type == NodeType::Variable
                        && node.name == block.name
                        && node.file_path.as_deref() == Some(path.as_str())
                        && node.start_byte == Some(start as u32)
                        && node.end_byte == Some(end as u32)
                })
                .collect();
            if graph_owners.len() != 1 {
                errors.push(format!(
                    "{file}: expected one graph declaration for {} at {start}..{end}",
                    block.name
                ));
            }
        }
        let mut actual_symbols: Vec<_> = extraction
            .symbols
            .iter()
            .map(|symbol| {
                (
                    symbol.name.clone(),
                    symbol.start_byte.unwrap_or(u32::MAX),
                    symbol.end_byte.unwrap_or(u32::MAX),
                )
            })
            .collect();
        actual_symbols.sort();
        expected_symbols.sort();
        if actual_symbols != expected_symbols {
            errors.push(format!(
                "{file}: native declaration inventory {actual_symbols:?} != {expected_symbols:?}"
            ));
        }

        for relation in &extraction.relations {
            let kind = match relation.relation_type {
                rgctl_plugin_api::RelationType::UsesVariable => "variable".to_owned(),
                rgctl_plugin_api::RelationType::UsesFact => "fact".to_owned(),
                other => format!("unexpected {other:?}"),
            };
            let span = native_call_span(extraction, relation);
            if relation.location.file != path
                || !span.is_some_and(|(start, end)| {
                    owners.contains(&(relation.from.clone(), start, end))
                })
            {
                errors.push(format!(
                    "{file}: relation has wrong source block owner/span: {relation:?}"
                ));
            }
            actual_native.push((
                relation.location.file.clone(),
                relation.from.clone(),
                kind,
                relation.to.clone(),
            ));
        }
    }

    expected_nodes.extend(expected_dependencies.iter().cloned());
    if !expected_dependencies.is_empty() {
        // Real Puppet dependencies lack declarations in these partial templates;
        // their established graph representation includes one external file.
        expected_nodes.push((format!("{:?}", NodeType::File), "<external>".to_owned()));
    }
    let mut actual_nodes: Vec<_> = built
        .nodes
        .iter()
        .map(|node| {
            (
                format!("{:?}", node.node_type),
                node.qualified_name
                    .as_deref()
                    .unwrap_or(node.name.as_str())
                    .to_owned(),
            )
        })
        .collect();
    let mut actual_graph = Vec::new();
    for edge in &built.edges {
        if !matches!(edge.edge_type, EdgeType::Uses | EdgeType::UsesFact) {
            continue;
        }
        let from = built
            .nodes
            .iter()
            .find(|node| node.id == edge.from)
            .expect("dependency owner");
        let to = built
            .nodes
            .iter()
            .find(|node| node.id == edge.to)
            .expect("dependency target");
        let kind = if edge.edge_type == EdgeType::Uses {
            "variable"
        } else {
            "fact"
        };
        let expected_type = if kind == "variable" {
            NodeType::PuppetVariable
        } else {
            NodeType::PuppetFact
        };
        if from.node_type != NodeType::Variable || to.node_type != expected_type {
            errors.push(format!(
                "wrong dependency endpoint kinds: {from:?} -> {to:?}"
            ));
        }
        actual_graph.push((
            from.file_path.as_deref().unwrap_or("").to_owned(),
            from.name.to_string(),
            kind.to_owned(),
            to.qualified_name
                .as_deref()
                .unwrap_or(to.name.as_str())
                .to_owned(),
        ));
    }
    actual_native.sort();
    expected_native.sort();
    actual_graph.sort();
    expected_graph.sort();
    actual_nodes.sort();
    expected_nodes.sort();
    if actual_native != expected_native {
        errors.push(format!(
            "native dependencies {actual_native:?} != {expected_native:?}"
        ));
    }
    if actual_graph != expected_graph {
        errors.push(format!(
            "graph dependencies {actual_graph:?} != {expected_graph:?}"
        ));
    }
    if actual_nodes != expected_nodes {
        errors.push(format!(
            "complete graph node inventory {actual_nodes:?} != {expected_nodes:?}"
        ));
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn inert_template_content_does_not_create_any_dependency_target() {
    let source = r##"<p>@html @facts['html'] class Fake</p>
<%# @comment @facts['comment'] %>
<%= '@single @facts["single"]' %>
<%= /@pattern/.source %>
"##;
    contract(&[(
        "templates/inert.erb",
        source,
        &[
            output(
                "erb:comment#1",
                "<%# @comment @facts['comment'] %>",
                &[],
                &[],
            ),
            output(
                "erb:output#1",
                r#"<%= '@single @facts["single"]' %>"#,
                &[],
                &[],
            ),
            output("erb:output#2", "<%= /@pattern/.source %>", &[], &[]),
        ],
    )]);
}

#[test]
fn template_text_and_comments_do_not_hide_real_directives() {
    let source = r#"<div title="@attribute">@html @facts['html']</div>
<%# @comment @facts['comment'] class Fake { def invented; end } %>
<%%= @escaped %>
<!-- <%= @html_live %> -->
<%= @actual + @facts['os']['family'] %>
"#;
    contract(&[(
        "templates/mixed.erb",
        source,
        &[
            output(
                "erb:comment#1",
                "<%# @comment @facts['comment'] class Fake { def invented; end } %>",
                &[],
                &[],
            ),
            output("erb:output#1", "<%= @html_live %>", &["$html_live"], &[]),
            output(
                "erb:output#2",
                "<%= @actual + @facts['os']['family'] %>",
                &["$actual"],
                &["@facts['os']['family']"],
            ),
        ],
    )]);
}

#[test]
fn ruby_line_comments_end_at_newline_and_keep_adjacent_live_reads() {
    let code = "<% first = @before # @comment @facts['comment']\nsecond = @after # @hidden\n%>";
    let source = format!("{code}\n<%= @next %>\n");
    contract(&[(
        "templates/line_comments.erb",
        &source,
        &[
            output("erb:code#1", code, &["$before", "$after"], &[]),
            output("erb:output#1", "<%= @next %>", &["$next"], &[]),
        ],
    )]);
}

#[test]
fn escaped_quotes_and_interpolation_keep_only_actual_ruby_reads() {
    let source = r##"<%= '@single @facts["single"]' %>
<%= "literal @double \" @still_literal" %>
<%= "\#{@escaped} and #{@live}" %>
"##;
    contract(&[(
        "templates/escaped_literals.erb",
        source,
        &[
            output(
                "erb:output#1",
                r#"<%= '@single @facts["single"]' %>"#,
                &[],
                &[],
            ),
            output(
                "erb:output#2",
                r#"<%= "literal @double \" @still_literal" %>"#,
                &[],
                &[],
            ),
            output(
                "erb:output#3",
                r##"<%= "\#{@escaped} and #{@live}" %>"##,
                &["$live"],
                &[],
            ),
        ],
    )]);
}

#[test]
fn nested_interpolation_reads_variables_and_fact_paths_without_literal_decoys() {
    let source = r##"<%= "literal @outer #{ { key: @live }.fetch(:key) } #{ "inside @nested_text #{@deep}" } #{@facts['os']['name']}" %>"##;
    contract(&[(
        "templates/nested.erb",
        source,
        &[output(
            "erb:output#1",
            source,
            &["$live", "$deep"],
            &["@facts['os']['name']"],
        )],
    )]);
}

#[test]
fn regex_interpolation_and_division_preserve_executable_reads() {
    let source = r##"<%= /@plain # @commentlike/.source %>
<%= /@pattern#{@live}#{@facts['os']['family']}/.source %>
<%= @numerator / @denominator %>
"##;
    contract(&[(
        "templates/regex.erb",
        source,
        &[
            output(
                "erb:output#1",
                "<%= /@plain # @commentlike/.source %>",
                &[],
                &[],
            ),
            output(
                "erb:output#2",
                "<%= /@pattern#{@live}#{@facts['os']['family']}/.source %>",
                &["$live"],
                &["@facts['os']['family']"],
            ),
            output(
                "erb:output#3",
                "<%= @numerator / @denominator %>",
                &["$numerator", "$denominator"],
                &[],
            ),
        ],
    )]);
}

#[test]
fn percent_literals_distinguish_quoted_text_from_interpolation() {
    let source = r##"<%= %q{ @single #{@inert} @facts['quoted'] } %>
<%= %Q{ @text #{@live} #{@facts['os']['name']} } %>
<%= %r{ @pattern #{@pattern_live} }.source %>
"##;
    contract(&[(
        "templates/percent.erb",
        source,
        &[
            output(
                "erb:output#1",
                "<%= %q{ @single #{@inert} @facts['quoted'] } %>",
                &[],
                &[],
            ),
            output(
                "erb:output#2",
                "<%= %Q{ @text #{@live} #{@facts['os']['name']} } %>",
                &["$live"],
                &["@facts['os']['name']"],
            ),
            output(
                "erb:output#3",
                "<%= %r{ @pattern #{@pattern_live} }.source %>",
                &["$pattern_live"],
                &[],
            ),
        ],
    )]);
}

#[test]
fn multiline_heredocs_preserve_quoted_and_interpolated_modes() {
    let code = r##"<% text = <<~'INERT'
@heredoc_literal #{@heredoc_interpolation} @facts['inert']
INERT
live = <<~LIVE
literal @heredoc_text #{@heredoc_live} #{@facts['os']['name']}
LIVE
%>"##;
    let source = format!("{code}\n<%= @after %>\n");
    contract(&[(
        "templates/heredocs.erb",
        &source,
        &[
            output(
                "erb:code#1",
                code,
                &["$heredoc_live"],
                &["@facts['os']['name']"],
            ),
            output("erb:output#1", "<%= @after %>", &["$after"], &[]),
        ],
    )]);
}

#[test]
fn control_tags_preserve_fragment_and_interpolation_ownership() {
    let source = r##"<% if @enabled %>
<%= "#{@left}" %>
<% else # @comment @facts['comment']
%>
<%= /@pattern#{@right}/.source %>
<% end %>
"##;
    contract(&[(
        "templates/control.erb",
        source,
        &[
            output("erb:code#1", "<% if @enabled %>", &["$enabled"], &[]),
            output("erb:output#1", r##"<%= "#{@left}" %>"##, &["$left"], &[]),
            output(
                "erb:code#2",
                "<% else # @comment @facts['comment']\n%>",
                &[],
                &[],
            ),
            output(
                "erb:output#2",
                "<%= /@pattern#{@right}/.source %>",
                &["$right"],
                &[],
            ),
            output("erb:code#3", "<% end %>", &[], &[]),
        ],
    )]);
}

#[test]
fn same_basename_templates_keep_native_and_graph_dependencies_separate() {
    let left = "<%= @left + @facts['left'] %>";
    let right = "<%= @right + @facts['right'] %>";
    contract(&[
        (
            "templates/left/card.erb",
            left,
            &[output(
                "erb:output#1",
                left,
                &["$left"],
                &["@facts['left']"],
            )],
        ),
        (
            "templates/right/card.erb",
            right,
            &[output(
                "erb:output#1",
                right,
                &["$right"],
                &["@facts['right']"],
            )],
        ),
    ]);
}

#[test]
fn ruby_block_comments_preserve_reads_after_the_closing_marker() {
    let code = "<%\n=begin\n@block_comment @facts['block_comment'] class Fake\n=end\nlive = @after_comment\n%>";
    let source = format!("{code}\n<%= @neighbor %>\n");
    contract(&[(
        "templates/block_comment.erb",
        &source,
        &[
            output("erb:code#1", code, &["$after_comment"], &[]),
            output("erb:output#1", "<%= @neighbor %>", &["$neighbor"], &[]),
        ],
    )]);
}
