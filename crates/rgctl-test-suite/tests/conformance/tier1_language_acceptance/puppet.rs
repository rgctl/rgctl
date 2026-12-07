//! Audited Puppet plugin units, depth/AST coverage, ecommerce language count
//! floors, shared callable/lexical fixtures, and field-span regressions. Existing
//! coverage checks basic include/inherit presence, resources, parameters, CFG
//! hosts and ordinary calls. New contracts pin namespace-qualified endpoints,
//! separate variable/function names, lambda ownership, multi-title resources,
//! resource-reference normalization, parameter ownership, and inert text/spans.
//! Fixtures use Puppet DSL declarations directly: no autoload metadata, runtime
//! catalog compilation, exported-resource realization or unknown callbacks.
//! Native populate_graph runs all graph indexing/resolution stages these need.
use super::*;
use std::collections::BTreeSet;

fn named<'a>(nodes: &'a [Node], kind: NodeType, name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == kind && node.name.as_str() == name)
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected unique {kind:?} {name}: {nodes:#?}"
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
        "wrong Puppet callees for {caller:?}; nodes={nodes:#?}; edges={edges:#?}"
    );
}

#[test]
fn namespaced_class_inclusion_and_inheritance_keep_exact_direct_endpoints() {
    let (nodes, edges) = graph(&[(
        "manifests/classes.pp",
        r#"
class profile::base {}
class other::base {}
class profile::app inherits profile::base {
  include other::base
}
"#,
    )]);
    let app = named(&nodes, NodeType::PuppetClass, "profile::app");
    let base = named(&nodes, NodeType::PuppetClass, "profile::base");
    let other = named(&nodes, NodeType::PuppetClass, "other::base");
    assert_ne!(base.id, other.id);
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| {
            matches!(
                edge.edge_type,
                EdgeType::IncludesClass | EdgeType::InheritsClass
            )
        })
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    assert_eq!(
        actual,
        BTreeSet::from([
            (app.id, base.id, "InheritsClass".to_owned()),
            (app.id, other.id, "IncludesClass".to_owned()),
        ]),
        "wrong direct Puppet class graph: {nodes:#?}; {edges:#?}"
    );
}

#[test]
fn fully_qualified_function_call_selects_its_module_across_files() {
    let (nodes, edges) = graph(&[
        (
            "functions/left.pp",
            "function left::normalize(Integer $value) >> Integer { $value }",
        ),
        (
            "functions/right.pp",
            "function right::normalize(Integer $value) >> Integer { $value }",
        ),
        (
            "functions/run.pp",
            "function app::run() >> Integer { left::normalize(1) }",
        ),
    ]);
    let left = named(&nodes, NodeType::Function, "left::normalize");
    let right = named(&nodes, NodeType::Function, "right::normalize");
    assert_ne!(left.id, right.id);
    exact_calls(
        &nodes,
        &edges,
        named(&nodes, NodeType::Function, "app::run"),
        &[left],
    );
}

#[test]
fn parameter_variable_does_not_shadow_a_named_function_in_puppet() {
    let (nodes, edges) = graph(&[(
        "functions/namespaces.pp",
        r#"
function helper() >> Integer { $result = 1
  $result }
function run(String $helper) >> Integer { helper() }
"#,
    )]);
    // `$helper` is a variable. `helper()` still names the declared Puppet
    // function; this does not demand resolution of a variable callback value.
    exact_calls(
        &nodes,
        &edges,
        named(&nodes, NodeType::Function, "run"),
        &[named(&nodes, NodeType::Function, "helper")],
    );
}

#[test]
fn calls_inside_a_lambda_belong_to_the_lambda_and_resume_after_it() {
    let source = r#"
function demo::inside(Integer $value) >> Integer { $value }
function demo::after() >> Integer { $result = 2
  $result }
function demo::run() >> Integer {
  $result = with(1) |$value| { demo::inside($value) }
  demo::after()
}
"#;
    let file = "functions/lambdas.pp";
    let graph = graph_with_facts(&[(file, source)]);
    let (nodes, edges) = (&graph.nodes, &graph.edges);
    let inside = named(nodes, NodeType::Function, "demo::inside");
    let after = named(nodes, NodeType::Function, "demo::after");
    let run = named(nodes, NodeType::Function, "demo::run");
    let lambdas: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.starts_with("|$value|"))
                    })
        })
        .collect();
    assert_eq!(lambdas.len(), 1, "expected lambda declaration: {nodes:#?}");
    // `with` is an external standard function; its callback-invocation model is
    // independent of which declaration owns each explicit call in the source.
    for (caller, expected) in [(run, after), (lambdas[0], inside)] {
        let actual: BTreeSet<_> = edges
            .iter()
            .filter(|edge| {
                edge.edge_type == EdgeType::Calls
                    && edge.from == caller.id
                    && (edge.to == inside.id || edge.to == after.id)
            })
            .map(|edge| edge.to)
            .collect();
        assert_eq!(
            actual,
            BTreeSet::from([expected.id]),
            "lambda call ownership: {nodes:#?}; {edges:#?}"
        );
    }
    let lambda = lambdas[0];
    let run_start = source.find("function demo::run(").unwrap();
    let body = &source[run_start..];
    let with_site = run_start + body.find("with(1)").unwrap();
    let inside_site = run_start + body.find("demo::inside($value)").unwrap();
    let after_site = run_start + body.find("demo::after()").unwrap();
    let all_calls: Vec<_> = graph
        .extractions
        .iter()
        .flat_map(|file| &file.relations)
        .filter(|relation| relation.relation_type == rgctl_plugin_api::RelationType::Calls)
        .collect();
    assert_eq!(
        all_calls.len(),
        3,
        "every explicit call has exactly one native owner: {all_calls:#?}"
    );
    for (site, caller) in [(with_site, run), (inside_site, lambda), (after_site, run)] {
        let facts = call_facts_at(&graph, file, site);
        assert_eq!(
            facts.len(),
            1,
            "missing or duplicated source call at {site}: {facts:#?}"
        );
        assert_eq!(
            facts[0].from,
            caller.qualified_name.as_deref().unwrap(),
            "source call has wrong owner: {facts:#?}"
        );
        assert!(
            !facts[0].indirect_call,
            "named Puppet function call became an unknown callback: {facts:#?}"
        );
    }
    for (site, caller, callee) in [(inside_site, lambda, inside), (after_site, run, after)] {
        let (site_nodes, site_edges) = graph_from_call_sites(&graph, file, &[site]);
        exact_calls(&site_nodes, &site_edges, caller, &[callee]);
    }
    // The explicit standard-function call belongs to run independently of any
    // model of how `with` invokes its callback. No foreign caller may acquire it.
    let (_, with_edges) = graph_from_call_sites(&graph, file, &[with_site]);
    assert!(
        with_edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls)
            .all(|edge| edge.from == run.id),
        "with(1) was materialized under the callback: {with_edges:#?}"
    );
}

#[test]
fn every_title_in_a_multi_resource_declaration_has_its_own_identity() {
    let source = r#"
class profile::files {
  file {
    '/tmp/first': ensure => present;
    '/tmp/second': ensure => absent;
  }
}
"#;
    let (nodes, _) = graph(&[("manifests/files.pp", source)]);
    let first = named(&nodes, NodeType::PuppetResource, "file[/tmp/first]");
    let second = named(&nodes, NodeType::PuppetResource, "file[/tmp/second]");
    assert_ne!(first.id, second.id, "resource titles collapsed");
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::PuppetResource)
            .count(),
        2
    );
    let mut spans = Vec::new();
    for (resource, title, ensure, sibling) in [
        (first, "'/tmp/first'", "present", "'/tmp/second'"),
        (second, "'/tmp/second'", "absent", "'/tmp/first'"),
    ] {
        let start = resource.start_byte.expect("resource source start") as usize;
        let end = resource.end_byte.expect("resource source end") as usize;
        let body = source
            .get(start..end)
            .expect("valid UTF-8 resource declaration span");
        assert!(
            body.contains(title),
            "resource span lost its own title: {body:?}"
        );
        assert!(
            body.contains(ensure),
            "resource span lost its own ensure value: {body:?}"
        );
        assert!(
            !body.contains(sibling),
            "resource span absorbed a sibling declaration: {body:?}"
        );
        let (relative, length) = resource
            .name_span_overflow
            .map(|(relative, length)| (relative as usize, length as usize))
            .unwrap_or_else(|| {
                (
                    resource
                        .name_rel_offset
                        .expect("resource title identifier offset") as usize,
                    resource
                        .name_token_len
                        .map(usize::from)
                        .unwrap_or(resource.name.len()),
                )
            });
        let name_start = start + relative;
        let name_end = name_start + length;
        assert!(
            start <= name_start && name_end <= end,
            "title identifier lies outside its resource"
        );
        assert_eq!(
            source.get(name_start..name_end),
            Some(title),
            "resource name span must select its own quoted title token"
        );
        spans.push((start, end));
    }
    assert_ne!(
        spans[0], spans[1],
        "source titles share a whole-statement span"
    );
    assert!(
        spans[0].1 <= spans[1].0,
        "resource declaration spans overlap: {spans:?}"
    );
}

#[test]
fn resource_references_resolve_type_case_and_quoted_titles_without_sibling_capture() {
    let (nodes, edges) = graph(&[(
        "manifests/references.pp",
        r#"
class profile::references {
  package { 'shared': ensure => installed }
  service { 'shared': ensure => running }
  $selected = Package['shared']
}
"#,
    )]);
    let owner = named(&nodes, NodeType::PuppetClass, "profile::references");
    let package = named(&nodes, NodeType::PuppetResource, "package[shared]");
    let service = named(&nodes, NodeType::PuppetResource, "service[shared]");
    assert_ne!(package.id, service.id, "resource type is part of identity");
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| {
            edge.edge_type == EdgeType::References
                && edge.from == owner.id
                && (edge.to == package.id || edge.to == service.id)
        })
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        BTreeSet::from([package.id]),
        "reference must bind declared Package only: {nodes:#?}; {edges:#?}"
    );
}

#[test]
fn same_named_class_parameters_have_distinct_members_and_exact_owners() {
    let source = "class profile::left(String $value = 'left') {}\nclass profile::right(String $value = 'right') {}\n";
    let (nodes, edges) = graph(&[("manifests/parameters.pp", source)]);
    let fields: Vec<_> = nodes
        .iter()
        .filter(|node| node.has_label("field") && node.name == "value")
        .collect();
    assert_eq!(
        fields.len(),
        2,
        "both class parameters must materialize: {nodes:#?}"
    );
    assert_ne!(fields[0].id, fields[1].id);
    for (owner_name, default) in [("profile::left", "'left'"), ("profile::right", "'right'")] {
        let owner = named(&nodes, NodeType::PuppetClass, owner_name);
        let selected: Vec<_> = fields
            .iter()
            .copied()
            .filter(|node| {
                node.start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|declaration| declaration.contains(default))
                    })
            })
            .collect();
        assert_eq!(
            selected.len(),
            1,
            "source parameter {owner_name}: {fields:#?}"
        );
        let contained: BTreeSet<_> = edges
            .iter()
            .filter(|edge| {
                edge.edge_type == EdgeType::Contains
                    && edge.from == owner.id
                    && fields.iter().any(|field| field.id == edge.to)
            })
            .map(|edge| edge.to)
            .collect();
        assert_eq!(
            contained,
            BTreeSet::from([selected[0].id]),
            "class parameter ownership: {nodes:#?}; {edges:#?}"
        );
    }
}

#[test]
fn literal_and_comment_text_cannot_create_calls_or_declarations_after_unicode() {
    let source = r#"# café 🐈
function demo::real() >> Integer { $result = 1
  $result }
function demo::phantom() >> Integer { $result = 2
  $result }
function demo::run() >> Integer {
  $quoted = 'demo::phantom(); function demo::fabricated() {}'
  $double = "demo::phantom()"
  # demo::phantom()
  demo::real()
}
"#;
    let (nodes, edges) = graph(&[("functions/literals.pp", source)]);
    exact_calls(
        &nodes,
        &edges,
        named(&nodes, NodeType::Function, "demo::run"),
        &[named(&nodes, NodeType::Function, "demo::real")],
    );
    assert!(
        !nodes.iter().any(|node| node.name == "demo::fabricated"),
        "literal text invented declaration"
    );
    let real = named(&nodes, NodeType::Function, "demo::real");
    let (start, end) = real
        .start_byte
        .zip(real.end_byte)
        .expect("function declaration span");
    assert_eq!(
        &source[start as usize..end as usize],
        "function demo::real() >> Integer { $result = 1
  $result }"
    );
}

// A Puppet function returns its final expression, including a literal number.
// The current tree-sitter grammar accepts variables as standalone statements,
// but omits numbers. Other fixtures use a final variable so this parser gap
// cannot mask namespace, ownership, and literal-text graph assertions.
// https://help.puppet.com/core/current/content/puppetcore/lang_write_functions_in_puppet.htm
#[test]
fn numeric_final_expression_in_a_function_body_is_valid_puppet() {
    let (nodes, edges) = graph(&[(
        "functions/final_expression.pp",
        "function demo::constant() >> Integer { 1 }\nfunction demo::run() >> Integer { demo::constant() }\n",
    )]);
    exact_calls(
        &nodes,
        &edges,
        named(&nodes, NodeType::Function, "demo::run"),
        &[named(&nodes, NodeType::Function, "demo::constant")],
    );
}

mod receiver_binding_contract {
    use super::*;

    // Puppet dot syntax supplies the first argument to a named function:
    // `$value.convert()` is `convert($value)`, not an OO method lookup.
    // Namespace identity and language boundaries still constrain that lookup.
    fn functions_are(nodes: &[Node], expected: &[&str]) {
        let actual: BTreeSet<_> = nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.name.as_str())
            .collect();
        assert_eq!(actual, expected.iter().copied().collect());
        assert_eq!(
            nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Function)
                .count(),
            expected.len(),
            "only source function declarations may materialize: {nodes:#?}"
        );
    }

    fn call_at(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        expression: &str,
        target: &str,
        caller: &Node,
        expected: &[&Node],
    ) {
        let site = source.find(expression).expect("unique call expression");
        let facts = call_facts_at(built, file, site);
        assert_eq!(
            facts.len(),
            1,
            "retain named function call evidence: {facts:#?}"
        );
        assert_eq!(facts[0].to, target);
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        let (nodes, edges) = graph_from_call_sites(built, file, &[site]);
        exact_calls(&nodes, &edges, caller, expected);
    }

    #[test]
    fn unresolved_qualified_function_rejects_one_same_file_namespace_decoy() {
        // vendor::convert is provided by an external module absent from this graph.
        let file = "functions/namespace_collision.pp";
        let source = "function unrelated::convert(String $value) >> String { $value }\nfunction app::run(String $value) >> String { vendor::convert($value) }\n";
        let built = graph_with_facts(&[(file, source)]);
        functions_are(&built.nodes, &["unrelated::convert", "app::run"]);
        let run = named(&built.nodes, NodeType::Function, "app::run");
        exact_calls(&built.nodes, &built.edges, run, &[]);
        call_at(
            &built,
            file,
            source,
            "vendor::convert($value)",
            "vendor::convert",
            run,
            &[],
        );
    }

    #[test]
    fn unresolved_namespaced_chain_rejects_one_cross_file_namespace_decoy() {
        let file = "functions/cross_file.pp";
        let source = "function app::run(String $value) >> String { $value.vendor::convert() }\n";
        let built = graph_with_facts(&[
            (file, source),
            (
                "functions/unrelated.pp",
                "function unrelated::convert(String $value) >> String { $value }\n",
            ),
        ]);
        functions_are(&built.nodes, &["app::run", "unrelated::convert"]);
        let run = named(&built.nodes, NodeType::Function, "app::run");
        exact_calls(&built.nodes, &built.edges, run, &[]);
        call_at(
            &built,
            file,
            source,
            "$value.vendor::convert()",
            "vendor::convert",
            run,
            &[],
        );
    }

    #[test]
    fn unresolved_chained_function_rejects_one_foreign_language_decoy() {
        // An external Puppet function named convert is assumed available; the C
        // declaration is not an implementation of that Puppet function.
        let file = "functions/foreign.pp";
        let source = "function app::run(String $value) >> String { $value.convert() }\n";
        let built = graph_with_facts(&[
            (file, source),
            (
                "native/convert.c",
                "int convert(int value) { return value; }\n",
            ),
        ]);
        functions_are(&built.nodes, &["app::run", "convert"]);
        let run = named(&built.nodes, NodeType::Function, "app::run");
        exact_calls(&built.nodes, &built.edges, run, &[]);
        call_at(
            &built,
            file,
            source,
            "$value.convert()",
            "convert",
            run,
            &[],
        );
    }

    #[test]
    fn chained_and_ordinary_calls_select_the_real_global_puppet_function() {
        let file = "functions/global.pp";
        let source = "function convert(String $value) >> String { $value }\nfunction unrelated::convert(String $value) >> String { $value }\nfunction app::chained(String $value) >> String { $value.convert() }\nfunction app::ordinary(String $value) >> String { convert($value) }\n";
        let built = graph_with_facts(&[(file, source)]);
        functions_are(
            &built.nodes,
            &[
                "convert",
                "unrelated::convert",
                "app::chained",
                "app::ordinary",
            ],
        );
        let selected = named(&built.nodes, NodeType::Function, "convert");
        for (caller, expression) in [
            ("app::chained", "$value.convert()"),
            ("app::ordinary", "convert($value)"),
        ] {
            let run = named(&built.nodes, NodeType::Function, caller);
            exact_calls(&built.nodes, &built.edges, run, &[selected]);
            call_at(
                &built,
                file,
                source,
                expression,
                "convert",
                run,
                &[selected],
            );
        }
    }

    #[test]
    fn explicit_and_chained_qualified_calls_select_the_exact_puppet_namespace() {
        let file = "functions/qualified.pp";
        let source = "function app::chained(String $value) >> String { $value.selected::convert() }\nfunction app::ordinary(String $value) >> String { selected::convert($value) }\n";
        let built = graph_with_facts(&[
            (file, source),
            (
                "functions/selected.pp",
                "function selected::convert(String $value) >> String { $value }\n",
            ),
            (
                "functions/unrelated.pp",
                "function unrelated::convert(String $value) >> String { $value }\n",
            ),
        ]);
        functions_are(
            &built.nodes,
            &[
                "selected::convert",
                "unrelated::convert",
                "app::chained",
                "app::ordinary",
            ],
        );
        let selected = named(&built.nodes, NodeType::Function, "selected::convert");
        for (caller, expression) in [
            ("app::chained", "$value.selected::convert()"),
            ("app::ordinary", "selected::convert($value)"),
        ] {
            let run = named(&built.nodes, NodeType::Function, caller);
            exact_calls(&built.nodes, &built.edges, run, &[selected]);
            call_at(
                &built,
                file,
                source,
                expression,
                "selected::convert",
                run,
                &[selected],
            );
        }
    }

    #[test]
    fn resource_references_and_fact_traversals_do_not_invoke_matching_functions() {
        let file = "manifests/reference_collision.pp";
        let source = "function os() >> String { $value = 'decoy'\n $value }\nclass profile::references {\n package { 'shared': ensure => installed }\n $selected = Package['shared']\n $family = $facts['os']\n}\n";
        let built = graph_with_facts(&[(file, source)]);
        // Class bodies legitimately have a parallel callable CFG host.
        functions_are(&built.nodes, &["os", "profile::references"]);
        let owner = named(&built.nodes, NodeType::PuppetClass, "profile::references");
        let package = named(&built.nodes, NodeType::PuppetResource, "package[shared]");
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::PuppetResource)
                .count(),
            1
        );
        exact_calls(&built.nodes, &built.edges, owner, &[]);
        assert!(
            !built
                .edges
                .iter()
                .any(|edge| edge.edge_type == EdgeType::Calls)
        );
        assert!(
            built
                .edges
                .iter()
                .any(|edge| edge.edge_type == EdgeType::References
                    && edge.from == owner.id
                    && edge.to == package.id)
        );
        let native = &built.extractions[0].relations;
        assert!(
            !native
                .iter()
                .any(|relation| relation.relation_type == rgctl_plugin_api::RelationType::Calls)
        );
        assert!(native.iter().any(|relation| relation.relation_type
            == rgctl_plugin_api::RelationType::References
            && relation.to == "package[shared]"));
        assert!(
            native
                .iter()
                .any(|relation| relation.relation_type == rgctl_plugin_api::RelationType::UsesFact)
        );
    }
}
