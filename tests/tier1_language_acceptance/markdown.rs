//! Audited Markdown extraction units, fixture_extract, depth/AST dispatch tests,
//! markdown_context_cli, correctness-matrix facts, and writeback/stable-key QE.
//! Existing coverage pins ordinary heading containment, duplicate-title suffixes,
//! fences, frontmatter, basic inline/reference links and external URL isolation.
//! New contracts cover mixed heading levels, slug collisions with literal suffixes,
//! cross-document identity, literal boundaries, reference-label normalization and
//! precedence, Unicode case folding, and UTF-8 declaration spans. Markdown names
//! are derived; no identifier-token span or executable Calls contract is imposed.
//! Link extraction and GraphBuilder resolution run in the shared production passes;
//! these fixtures need no CLI-only document-neighbor enrichment stage.
use super::*;
use std::collections::BTreeSet;

fn heading<'a>(nodes: &'a [Node], file: &str, name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Module
                && node.get_property("kind") == Some("heading")
                && node.name.as_str() == name
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected unique heading {file}:{name}: {nodes:#?}"
    );
    found[0]
}

fn exact_references(nodes: &[Node], edges: &[Edge], owner: &Node, targets: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::References && edge.from == owner.id)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = targets.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "wrong document references from {owner:?}; nodes={nodes:#?}; edges={edges:#?}"
    );
}

#[test]
fn skipped_heading_levels_and_setext_headings_have_exact_nearest_parents() {
    let (nodes, edges) = graph(&[(
        "docs/hierarchy.md",
        "# Root\n\n#### Deep\n\nSibling\n-------\n\n### Nested\n\nNext Root\n=========\n\n## Child\n",
    )]);
    let headings: Vec<_> = nodes
        .iter()
        .filter(|node| node.get_property("kind") == Some("heading"))
        .collect();
    assert_eq!(headings.len(), 6, "all ATX/setext headings must survive");
    let ids: BTreeSet<_> = headings.iter().map(|node| node.id).collect();
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| {
            edge.edge_type == EdgeType::Contains
                && ids.contains(&edge.from)
                && ids.contains(&edge.to)
        })
        .map(|edge| (edge.from, edge.to))
        .collect();
    let expected: BTreeSet<_> = [
        ("Root", "Deep"),
        ("Root", "Sibling"),
        ("Sibling", "Nested"),
        ("Next Root", "Child"),
    ]
    .into_iter()
    .map(|(from, to)| {
        (
            heading(&nodes, "hierarchy.md", from).id,
            heading(&nodes, "hierarchy.md", to).id,
        )
    })
    .collect();
    assert_eq!(
        actual, expected,
        "heading stack leaked across a sibling/root transition"
    );
}

#[test]
fn duplicate_heading_slug_cannot_collide_with_a_literal_suffixed_heading() {
    let (nodes, _) = graph(&[(
        "docs/collisions.md",
        "# Overview\n\n# Overview-2\n\n# Overview\n",
    )]);
    let headings: Vec<_> = nodes
        .iter()
        .filter(|node| node.get_property("kind") == Some("heading"))
        .collect();
    assert_eq!(
        headings.len(),
        3,
        "three source headings must not collapse during graph commit: {nodes:#?}"
    );
    assert_eq!(
        headings
            .iter()
            .map(|node| node.id)
            .collect::<BTreeSet<_>>()
            .len(),
        3
    );
    assert_eq!(
        headings
            .iter()
            .map(|node| node.qualified_name.as_deref().expect("heading identity"))
            .collect::<BTreeSet<_>>()
            .len(),
        3,
        "generated duplicate suffix must avoid an existing literal heading slug"
    );
}

#[test]
fn relative_fragment_link_selects_the_right_document_among_identical_heading_titles() {
    let (nodes, edges) = graph(&[
        ("docs/left.md", "# Landing\n"),
        ("docs/right.md", "# Landing\n"),
        (
            "docs/sub/guide.md",
            "# Guide\n\n[Jump](../left.md?revision=2#landing)\n",
        ),
    ]);
    let left = heading(&nodes, "docs/left.md", "Landing");
    let right = heading(&nodes, "docs/right.md", "Landing");
    assert_ne!(
        left.id, right.id,
        "equal slugs in distinct files share identity"
    );
    exact_references(
        &nodes,
        &edges,
        heading(&nodes, "guide.md", "Guide"),
        &[left],
    );
}

#[test]
fn code_fences_inline_code_images_and_comments_do_not_create_document_links_or_headings() {
    let (nodes, edges) = graph(&[(
        "docs/literals.md",
        r#"# Guide

```markdown
# Fabricated
[ghost](#missing)
```

    [ghost](#missing)

`[ghost](#missing)`

\[ghost](#missing)

![image](#missing)

<!-- [ghost](#missing) -->

[real](#landing)

## Landing
"#,
    )]);
    assert!(
        !nodes
            .iter()
            .any(|node| node.get_property("kind") == Some("heading") && node.name == "Fabricated"),
        "fenced Markdown is documentation text, not document structure"
    );
    let headings: Vec<_> = nodes
        .iter()
        .filter(|node| node.get_property("kind") == Some("heading"))
        .collect();
    assert_eq!(headings.len(), 2);
    exact_references(
        &nodes,
        &edges,
        heading(&nodes, "literals.md", "Guide"),
        &[heading(&nodes, "literals.md", "Landing")],
    );
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls),
        "Markdown must not invent executable calls"
    );
}

#[test]
fn forward_reference_labels_ignore_ascii_case_and_normalize_internal_whitespace() {
    // CommonMark 0.31.2 section 6.3: https://spec.commonmark.org/0.31.2/#matches
    let (nodes, edges) = graph(&[
        ("docs/target.md", "# Landing\n"),
        (
            "docs/references.md",
            "# Guide\n\n[Jump][ MiXeD   Label ]\n\n[mixed label]: ./target.md#landing\n",
        ),
    ]);
    exact_references(
        &nodes,
        &edges,
        heading(&nodes, "references.md", "Guide"),
        &[heading(&nodes, "target.md", "Landing")],
    );
}

#[test]
fn first_matching_reference_definition_wins_over_later_duplicate_definitions() {
    // CommonMark 0.31.2 section 4.7, example 204:
    // https://spec.commonmark.org/0.31.2/#example-204
    let (nodes, edges) = graph(&[
        ("docs/first.md", "# Landing\n"),
        ("docs/second.md", "# Landing\n"),
        (
            "docs/precedence.md",
            "# Guide\n\n[Jump][target]\n\n[target]: ./first.md#landing\n[TARGET]: ./second.md#landing\n",
        ),
    ]);
    let first = heading(&nodes, "first.md", "Landing");
    let second = heading(&nodes, "second.md", "Landing");
    assert_ne!(first.id, second.id);
    exact_references(
        &nodes,
        &edges,
        heading(&nodes, "precedence.md", "Guide"),
        &[first],
    );
}

#[test]
fn reference_label_matching_uses_unicode_case_folding() {
    // CommonMark 0.31.2 section 4.7, example 206:
    // https://spec.commonmark.org/0.31.2/#example-206
    let (nodes, edges) = graph(&[
        ("docs/target.md", "# Landing\n"),
        (
            "docs/unicode-label.md",
            "# Guide\n\n[Jump][αγω]\n\n[ΑΓΩ]: ./target.md#landing\n",
        ),
    ]);
    exact_references(
        &nodes,
        &edges,
        heading(&nodes, "unicode-label.md", "Guide"),
        &[heading(&nodes, "target.md", "Landing")],
    );
}

#[test]
fn utf8_heading_declaration_span_indexes_bytes_without_absorbing_its_body() {
    let source = "Intro café 🐈\n\n# Café 🐈\n\nBody mentioning Café 🐈 again.\n";
    let (nodes, _) = graph(&[("docs/utf8.md", source)]);
    let title = heading(&nodes, "utf8.md", "Café 🐈");
    let (start, end) = title
        .start_byte
        .zip(title.end_byte)
        .expect("heading declaration byte span");
    let declaration = source
        .get(start as usize..end as usize)
        .expect("span must lie on UTF-8 byte boundaries");
    assert_eq!(declaration.trim_end_matches('\n'), "# Café 🐈");
    assert_eq!(
        start as usize,
        source.find("# Café 🐈").expect("source heading")
    );
}

#[test]
fn collision_fragments_resolve_to_the_correct_source_heading() {
    let source = "# Overview\n\n# Overview-2\n\n# Overview\n";
    let (nodes, edges) = graph(&[
        ("docs/collisions.md", source),
        (
            "docs/literal.md",
            "# Literal Link\n\n[Jump](collisions.md#overview-2)\n",
        ),
        (
            "docs/generated.md",
            "# Generated Link\n\n[Jump](collisions.md#overview-3)\n",
        ),
    ]);
    let select = |start: usize| {
        let matches: Vec<_> = nodes
            .iter()
            .filter(|node| {
                node.get_property("kind") == Some("heading")
                    && node
                        .file_path
                        .as_deref()
                        .is_some_and(|file| file.ends_with("collisions.md"))
                    && node.start_byte == Some(start as u32)
            })
            .collect();
        assert_eq!(matches.len(), 1, "missing source heading at {start}");
        matches[0]
    };
    let literal = select(source.find("# Overview-2").unwrap());
    let generated = select(source.rfind("# Overview").unwrap());
    assert_ne!(literal.id, generated.id);
    exact_references(
        &nodes,
        &edges,
        heading(&nodes, "literal.md", "Literal Link"),
        &[literal],
    );
    exact_references(
        &nodes,
        &edges,
        heading(&nodes, "generated.md", "Generated Link"),
        &[generated],
    );
}
