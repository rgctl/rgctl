//! Audited HCL plugin/depth/AST-dispatch tests (block kinds, merge call presence,
//! conditional complexity), correctness-matrix symbol presence, and shared stable
//! key/writeback/metamorphic fixtures. Existing tests largely exercise one block
//! per canonical name. These contracts cover Terraform namespaces, repeated valid
//! block declarations, nested containment, traversal references, instance-vs-source
//! identity, literal isolation, and UTF-8 declaration spans. HCL is structural:
//! no OO dispatch, CFG, runtime provider expansion, or module loading is assumed.
use super::*;
use std::collections::BTreeSet;

fn declaration<'a>(nodes: &'a [Node], name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.name.as_str() == name
                && node.start_byte.is_some()
                && node.node_type != NodeType::File
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected unique HCL declaration {name}: {nodes:#?}"
    );
    found[0]
}

fn source_block<'a>(nodes: &'a [Node], source: &str, text: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type != NodeType::File
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.trim() == text)
                    })
        })
        .collect();
    assert_eq!(found.len(), 1, "expected source block {text:?}: {nodes:#?}");
    found[0]
}

#[test]
fn resource_data_variable_module_and_output_namespaces_do_not_collapse() {
    let (nodes, _) = graph(&[(
        "namespaces.tf",
        r#"
resource "aws_s3_bucket" "shared" {
  bucket = "left-example"
}
data "aws_s3_bucket" "shared" {
  bucket = "right-example"
}
variable "shared" {}
module "shared" {
  source = "./child"
}
output "shared" {
  value = var.shared
}
"#,
    )]);
    let expected = [
        ("resource.aws_s3_bucket.shared", NodeType::Struct),
        ("data.aws_s3_bucket.shared", NodeType::Struct),
        ("variable.shared", NodeType::Variable),
        ("module.shared", NodeType::Module),
        ("output.shared", NodeType::Variable),
    ];
    let ids: BTreeSet<_> = expected
        .iter()
        .map(|(name, kind)| {
            let node = declaration(&nodes, name);
            assert_eq!(node.node_type, *kind, "{name}");
            node.id
        })
        .collect();
    assert_eq!(
        ids.len(),
        expected.len(),
        "independent Terraform namespaces collapsed"
    );
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type != NodeType::File && node.start_byte.is_some())
            .count(),
        expected.len()
    );
}

#[test]
fn provider_alias_configurations_keep_both_source_declarations() {
    let source = r#"
provider "aws" {
  alias = "east"
  region = "us-east-1"
}
provider "aws" {
  alias = "west"
  region = "us-west-2"
}
"#;
    let (nodes, _) = graph(&[("providers.tf", source)]);
    // Different aliases configure distinct providers; the repeated block labels
    // must not merge declaration spans. No particular FQN suffix is prescribed.
    let providers: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Module
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|text| text.starts_with("provider \"aws\""))
                    })
        })
        .collect();
    assert_eq!(
        providers.len(),
        2,
        "provider configurations collapsed: {nodes:#?}"
    );
    assert_ne!(providers[0].id, providers[1].id);
    let spans: BTreeSet<_> = providers
        .iter()
        .map(|node| {
            source[node.start_byte.unwrap() as usize..node.end_byte.unwrap() as usize].trim()
        })
        .collect();
    assert_eq!(
        spans,
        BTreeSet::from([
            "provider \"aws\" {\n  alias = \"east\"\n  region = \"us-east-1\"\n}",
            "provider \"aws\" {\n  alias = \"west\"\n  region = \"us-west-2\"\n}",
        ])
    );
}

#[test]
fn repeated_locals_blocks_keep_both_contributing_source_spans() {
    let source = "locals {\n  first = 1\n}\nlocals {\n  second = 2\n}\n";
    let (nodes, _) = graph(&[("locals.tf", source)]);
    // Terraform merges these into one local-value namespace, but both source
    // blocks are declarations. A graph must preserve their distinct locations.
    let first = source_block(&nodes, source, "locals {\n  first = 1\n}");
    let second = source_block(&nodes, source, "locals {\n  second = 2\n}");
    assert_ne!(first.id, second.id);
    assert_eq!(first.node_type, NodeType::Module);
    assert_eq!(second.node_type, NodeType::Module);
}

#[test]
fn identical_nested_block_labels_keep_their_resource_owner_and_distinct_spans() {
    let source = r#"
resource "null_resource" "first" {
  provisioner "local-exec" {
    command = "echo first"
  }
}
resource "null_resource" "second" {
  provisioner "local-exec" {
    command = "echo second"
  }
}
"#;
    let (nodes, edges) = graph(&[("nested.tf", source)]);
    let first = source_block(
        &nodes,
        source,
        "provisioner \"local-exec\" {\n    command = \"echo first\"\n  }",
    );
    let second = source_block(
        &nodes,
        source,
        "provisioner \"local-exec\" {\n    command = \"echo second\"\n  }",
    );
    assert_ne!(
        first.id, second.id,
        "nested blocks in different resources collapsed"
    );
    for (owner, child, other) in [
        ("resource.null_resource.first", first, second),
        ("resource.null_resource.second", second, first),
    ] {
        let owner = declaration(&nodes, owner);
        let source_owners: BTreeSet<_> = edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Contains && edge.to == child.id)
            .filter(|edge| {
                nodes.iter().any(|node| {
                    node.id == edge.from
                        && node.node_type != NodeType::File
                        && node.start_byte.is_some()
                })
            })
            .map(|edge| edge.from)
            .collect();
        assert_eq!(
            source_owners,
            BTreeSet::from([owner.id]),
            "nested declaration has an extra or incorrect source owner"
        );
        assert!(
            edges.iter().any(|edge| edge.edge_type == EdgeType::Contains
                && edge.from == owner.id
                && edge.to == child.id),
            "resource does not contain its own nested block: {owner:?}"
        );
        assert!(
            !edges.iter().any(|edge| edge.edge_type == EdgeType::Contains
                && edge.from == owner.id
                && edge.to == other.id),
            "nested block attached to sibling resource"
        );
    }
}

#[test]
fn traversals_reference_the_declared_variable_data_and_module_namespaces() {
    let (nodes, edges) = graph(&[(
        "references.tf",
        r#"
variable "selected" {
  default = "input"
}
data "null_data_source" "selected" {
  inputs = { id = "data" }
}
module "selected" {
  source = "./child"
}
resource "null_resource" "selected" {
  triggers = {
    input = var.selected
    data = data.null_data_source.selected.outputs["id"]
    module = module.selected.endpoint
  }
}
"#,
    )]);
    let resource = declaration(&nodes, "resource.null_resource.selected");
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.from == resource.id && edge.edge_type == EdgeType::References)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = [
        "variable.selected",
        "data.null_data_source.selected",
        "module.selected",
    ]
    .iter()
    .map(|name| declaration(&nodes, name).id)
    .collect();
    assert_eq!(
        actual, expected,
        "traversal prefixes must select their own declaration namespaces"
    );
}

#[test]
fn for_each_and_count_do_not_invent_runtime_instance_declarations() {
    let (nodes, edges) = graph(&[(
        "instances.tf",
        r#"
resource "null_resource" "mapped" {
  for_each = { first = "a", second = "b" }
  triggers = { value = each.value }
}
resource "null_resource" "counted" {
  count = 2
  triggers = { value = tostring(count.index) }
}
"#,
    )]);
    let resources: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Struct)
        .collect();
    assert_eq!(
        resources.len(),
        2,
        "runtime instances are not separate source declarations: {nodes:#?}"
    );
    declaration(&nodes, "resource.null_resource.mapped");
    declaration(&nodes, "resource.null_resource.counted");
    assert!(
        !nodes
            .iter()
            .any(|node| matches!(node.name.as_str(), "each" | "count" | "first" | "second")),
        "iteration values/object keys became declarations"
    );
    assert!(
        !edges
            .iter()
            .any(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements)),
        "HCL expressions cannot create OO relationships"
    );
}

#[test]
fn comments_literal_heredocs_and_escaped_templates_cannot_create_blocks_or_calls() {
    let (nodes, edges) = graph(&[(
        "literals.tf",
        r##"
# resource "null_resource" "phantom_comment" {}
resource "null_resource" "real" {
  triggers = {
    ordinary = "merge(local.fake, {}) resource null_resource phantom_text"
    escaped = "$${upper(phantom())}"
    heredoc = <<-EOT
      resource "null_resource" "phantom_heredoc" {}
      merge(local.fake, {})
    EOT
  }
}
"##,
    )]);
    let source_symbols: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type != NodeType::File && node.start_byte.is_some())
        .collect();
    assert_eq!(
        source_symbols.len(),
        1,
        "literal/comment text invented blocks: {nodes:#?}"
    );
    declaration(&nodes, "resource.null_resource.real");
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls),
        "only template interpolation expressions execute; escaped templates and bare heredoc text do not"
    );
}

#[test]
fn block_byte_spans_survive_utf8_prefixes_and_file_containment_is_exact() {
    let source = "# café 🐈\nresource \"null_resource\" \"first\" {\n}\noutput \"second\" {\n  value = \"ok\"\n}\n";
    let (nodes, edges) = graph(&[("spans.tf", source)]);
    let first = declaration(&nodes, "resource.null_resource.first");
    let second = declaration(&nodes, "output.second");
    assert_eq!(
        &source[first.start_byte.unwrap() as usize..first.end_byte.unwrap() as usize],
        "resource \"null_resource\" \"first\" {\n}"
    );
    assert_eq!(
        &source[second.start_byte.unwrap() as usize..second.end_byte.unwrap() as usize],
        "output \"second\" {\n  value = \"ok\"\n}"
    );
    let file = nodes
        .iter()
        .find(|node| node.node_type == NodeType::File)
        .expect("fixture file");
    let contained: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Contains && edge.from == file.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(contained, BTreeSet::from([first.id, second.id]));
}

#[test]
fn provider_alias_ids_follow_aliases_across_reordering_and_body_edits() {
    let original = "provider \"aws\" {\n alias = \"east\"\n region = \"us-east-1\"\n}\nprovider \"aws\" {\n alias = \"west\"\n region = \"us-west-2\"\n}\n";
    let edited = "# unrelated source change\nvariable \"extra\" {}\nprovider \"aws\" {\n alias = \"west\"\n region = \"eu-west-1\"\n}\n\nprovider \"aws\" {\n alias = \"east\"\n region = \"us-east-2\"\n}\n";
    let (before, _) = graph(&[("stable.tf", original)]);
    let (after, _) = graph(&[("stable.tf", edited)]);
    for alias in ["east", "west"] {
        let select = |nodes: &[Node], source: &str| {
            let marker = format!("alias = \"{alias}\"");
            let matches: Vec<_> = nodes
                .iter()
                .filter(|node| {
                    node.node_type == NodeType::Module
                        && node
                            .start_byte
                            .zip(node.end_byte)
                            .is_some_and(|(s, e)| source[s as usize..e as usize].contains(&marker))
                })
                .collect();
            assert_eq!(matches.len(), 1);
            matches[0].id
        };
        assert_eq!(
            select(&before, original),
            select(&after, edited),
            "alias {alias} identity depends on source order/body"
        );
    }
}

#[test]
fn repeated_locals_ids_survive_body_trivia_and_unrelated_block_edits() {
    let original = "locals {\n first = 1\n}\nlocals {\n second = 2\n}\n";
    let edited = "# leading trivia\nvariable \"extra\" {}\nlocals {\n first = 101 # changed value\n}\n\nlocals {\n second = 202\n}\n";
    let (before, _) = graph(&[("stable.tf", original)]);
    let (after, _) = graph(&[("stable.tf", edited)]);
    for name in ["first", "second"] {
        let select = |nodes: &[Node], source: &str| {
            let matches: Vec<_> = nodes
                .iter()
                .filter(|node| {
                    node.node_type == NodeType::Module
                        && node.start_byte.zip(node.end_byte).is_some_and(|(s, e)| {
                            source[s as usize..e as usize].contains(&format!("{name} ="))
                        })
                })
                .collect();
            assert_eq!(matches.len(), 1);
            matches[0].id
        };
        assert_eq!(
            select(&before, original),
            select(&after, edited),
            "source block {name} identity depends on position/body"
        );
    }
    // Inserting an earlier matching unnamed locals block is deliberately excluded:
    // source occurrences have an owner-local ordinal identity, not a value identity.
}
