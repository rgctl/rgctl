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

mod receiver_binding_contract {
    use super::*;
    use rgctl_plugin_api::RelationType;

    // HCL has traversals and host-provided functions, not OO methods or
    // Terraform user-defined function declarations. Same-language callable
    // collisions are N/A: the closest native declarations are block namespaces.
    // Resource/local traversal References are not emitted by the current native
    // surface; these cases cover their non-call boundary, not reference support.
    const TRAVERSALS: &str = r#"
variable "selected" {
  default = "input"
}
data "null_data_source" "selected" {
  inputs = { value = "data" }
}
resource "null_resource" "selected" {}
locals {
  selected = "local"
}
output "observed" {
  value = {
    input = var.selected
    data = data.null_data_source.selected.outputs
    resource = null_resource.selected.id
    local = local.selected
  }
}
"#;

    fn inventory(graph: &AcceptanceGraph, expected: &[&str]) {
        let actual: BTreeSet<_> = graph
            .nodes
            .iter()
            .filter(|node| node.node_type != NodeType::File)
            .map(|node| node.name.as_str())
            .collect();
        assert_eq!(
            actual,
            expected.iter().copied().collect(),
            "source declarations must survive without phantom builtin/traversal nodes"
        );
        assert_eq!(
            graph
                .nodes
                .iter()
                .filter(|node| node.node_type != NodeType::File)
                .count(),
            expected.len()
        );
        for file in graph
            .extractions
            .iter()
            .filter(|file| file.path.extension().is_some_and(|ext| ext == "tf"))
        {
            assert!(
                file.symbols.iter().all(|symbol| !matches!(
                    symbol.symbol_type,
                    rgctl_plugin_api::SymbolType::Function | rgctl_plugin_api::SymbolType::Method
                )),
                "Terraform blocks must not become invented callable declarations"
            );
        }
    }

    fn traversal_contract(files: &[(&str, &str)], expected: &[&str]) {
        let graph = graph_with_facts(files);
        inventory(&graph, expected);
        let source = &graph
            .extractions
            .iter()
            .find(|file| file.path.ends_with("main.tf"))
            .unwrap();
        let native_refs: BTreeSet<_> = source
            .relations
            .iter()
            .filter(|relation| relation.relation_type == RelationType::References)
            .map(|relation| relation.to.as_str())
            .collect();
        assert_eq!(
            native_refs,
            BTreeSet::from(["variable.selected", "data.null_data_source.selected"])
        );
        assert!(
            source
                .relations
                .iter()
                .all(|relation| relation.relation_type != RelationType::Calls),
            "dotted value traversals are not invocation evidence"
        );
        let owner = declaration(&graph.nodes, "output.observed");
        let refs: BTreeSet<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.from == owner.id && edge.edge_type == EdgeType::References)
            .map(|edge| edge.to)
            .collect();
        assert_eq!(
            refs,
            BTreeSet::from([
                declaration(&graph.nodes, "variable.selected").id,
                declaration(&graph.nodes, "data.null_data_source.selected").id,
            ]),
            "namespace references must keep their exact declarations despite selected decoys"
        );
        let calls: BTreeSet<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls)
            .map(|edge| (edge.from, edge.to))
            .collect();
        assert!(
            calls.is_empty(),
            "traversals captured unrelated declarations: {calls:?}"
        );
    }

    const TRAVERSAL_DECLARATIONS: &[&str] = &[
        "variable.selected",
        "data.null_data_source.selected",
        "resource.null_resource.selected",
        "locals",
        "output.observed",
        "selected",
    ];

    #[test]
    fn dotted_traversals_do_not_call_same_file_block_decoys() {
        let source = format!("{TRAVERSALS}\noutput \"selected\" {{\n  value = \"decoy\"\n}}\n");
        let mut expected = TRAVERSAL_DECLARATIONS[..5].to_vec();
        expected.push("output.selected");
        traversal_contract(&[("main.tf", &source)], &expected);
    }

    #[test]
    fn dotted_traversals_do_not_call_cross_file_block_decoys() {
        let mut expected = TRAVERSAL_DECLARATIONS[..5].to_vec();
        expected.push("output.selected");
        traversal_contract(
            &[
                ("main.tf", TRAVERSALS),
                (
                    "decoy.tf",
                    "output \"selected\" {\n  value = \"decoy\"\n}\n",
                ),
            ],
            &expected,
        );
    }

    #[test]
    fn dotted_traversals_do_not_call_foreign_function_decoys() {
        traversal_contract(
            &[
                ("main.tf", TRAVERSALS),
                ("decoy.c", "int selected(void) { return 0; }\n"),
            ],
            TRAVERSAL_DECLARATIONS,
        );
    }

    fn builtin_contract(files: &[(&str, &str)], expected: &[&str]) {
        let graph = graph_with_facts(files);
        inventory(&graph, expected);
        let source = files[0].1;
        let site = source.find("merge(").unwrap();
        let facts = call_facts_at(&graph, "main.tf", site);
        assert_eq!(
            facts.len(),
            1,
            "host builtin call must retain native evidence"
        );
        assert_eq!(facts[0].to, "merge");
        let owner = declaration(&graph.nodes, "output.observed");
        assert_eq!(facts[0].from, owner.qualified_name.as_deref().unwrap());
        assert_eq!(
            native_call_span(&graph.extractions[0], facts[0]),
            Some((site, site + "merge({}, {})".len()))
        );
        let all_native_calls: Vec<_> = graph.extractions[0]
            .relations
            .iter()
            .filter(|relation| relation.relation_type == RelationType::Calls)
            .collect();
        assert_eq!(all_native_calls.len(), 1);
        let calls: BTreeSet<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls)
            .map(|edge| (edge.from, edge.to))
            .collect();
        assert!(
            calls.is_empty(),
            "external builtin has no in-graph callee: {calls:?}"
        );
    }

    #[test]
    fn builtin_call_evidence_does_not_invent_a_host_declaration() {
        builtin_contract(
            &[(
                "main.tf",
                "output \"observed\" {\n  value = merge({}, {})\n}\n",
            )],
            &["output.observed"],
        );
    }

    #[test]
    fn builtin_call_does_not_capture_a_foreign_function_with_the_same_name() {
        builtin_contract(
            &[
                (
                    "main.tf",
                    "output \"observed\" {\n  value = merge({}, {})\n}\n",
                ),
                ("decoy.c", "int merge(void) { return 0; }\n"),
            ],
            &["output.observed", "merge"],
        );
    }

    #[test]
    fn declared_namespace_references_retain_exact_targets_among_homonyms() {
        let source = r#"
variable "selected" {
  default = "input"
}
data "null_data_source" "selected" {
  inputs = { value = "data" }
}
module "selected" {
  source = "./child"
}
output "selected" {
  value = [var.selected, data.null_data_source.selected.outputs, module.selected.value]
}
"#;
        let graph = graph_with_facts(&[
            ("main.tf", source),
            ("decoy.c", "int selected(void) { return 0; }\n"),
        ]);
        inventory(
            &graph,
            &[
                "variable.selected",
                "data.null_data_source.selected",
                "module.selected",
                "output.selected",
                "selected",
            ],
        );
        let owner = declaration(&graph.nodes, "output.selected");
        let expected_names = BTreeSet::from([
            "variable.selected",
            "data.null_data_source.selected",
            "module.selected",
        ]);
        let native: BTreeSet<_> = graph.extractions[0]
            .relations
            .iter()
            .filter(|relation| relation.relation_type == RelationType::References)
            .map(|relation| relation.to.as_str())
            .collect();
        assert_eq!(native, expected_names);
        for (text, target) in [
            ("var.selected", "variable.selected"),
            (
                "data.null_data_source.selected",
                "data.null_data_source.selected",
            ),
            ("module.selected", "module.selected"),
        ] {
            let site = source.find(text).unwrap();
            let facts: Vec<_> = graph.extractions[0]
                .relations
                .iter()
                .filter(|relation| {
                    relation.relation_type == RelationType::References
                        && native_call_span(&graph.extractions[0], relation)
                            == Some((site, site + text.len()))
                })
                .collect();
            assert_eq!(
                facts.len(),
                1,
                "missing exact traversal evidence for {text}"
            );
            assert_eq!(facts[0].to, target);
            assert_eq!(facts[0].from, owner.qualified_name.as_deref().unwrap());
        }
        let expected: BTreeSet<_> = expected_names
            .iter()
            .map(|name| declaration(&graph.nodes, name).id)
            .collect();
        let actual: BTreeSet<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.from == owner.id && edge.edge_type == EdgeType::References)
            .map(|edge| edge.to)
            .collect();
        assert_eq!(actual, expected);
        assert!(
            graph
                .edges
                .iter()
                .all(|edge| edge.edge_type != EdgeType::Calls)
        );
        // A positive Calls target is N/A: Terraform builtins are supplied by the
        // host, and their declarations are absent. Exact real References above
        // guard against "fixing" false calls by dropping all source relations.
    }
}
