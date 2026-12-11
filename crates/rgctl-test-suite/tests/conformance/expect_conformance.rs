//! In-process `expect-test` conformance examples and retired `rgctl gql` migrations.
//!
//! Run with `UPDATE_EXPECT=1 cargo test -p rgctl-test-suite --test conformance expect_conformance`
//! to refresh snapshots after an intentional resolution change.

use rgctl_extraction::{Extractor, GraphBuilder};
use rgctl_graph::schema::{EdgeType, NodeType};
use rgctl_test_suite::{expect, extract_graph, render_canonical_graph, repo_root, shared_registry};
use std::sync::Arc;
use walkdir::WalkDir;

/// Migrated from deprecated `rgctl gql`-based `tests/puppet_langfeatures.rs` (`PRACTICES.md` P15).
/// Runs completely in-process over `rgctl-tests/ecommerce-puppet` using typed graph structs.
#[test]
fn puppet_ecommerce_classes_modules_and_includes_nonzero() {
    let fixture_root = repo_root().join("rgctl-tests/ecommerce-puppet");
    assert!(
        fixture_root.is_dir(),
        "missing fixture {}",
        fixture_root.display()
    );

    let extractor = Extractor::new(Arc::clone(shared_registry())).with_repo_root(&fixture_root);
    let mut extractions = Vec::new();
    for entry in WalkDir::new(&fixture_root)
        .into_iter()
        .filter_entry(|e| e.file_name() != ".rgctl")
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
    {
        let path = entry.path();
        if matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("pp") | Some("json")
        ) && shared_registry().get_plugin_for_file(path).is_ok()
        {
            let bytes = std::fs::read(path)
                .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
            let ext = extractor
                .extract_file_with_source(path, bytes)
                .unwrap_or_else(|err| panic!("failed to extract {}: {err}", path.display()));
            extractions.push(ext);
        }
    }

    let mut builder = GraphBuilder::new();
    extractor
        .populate_graph(&extractions, &mut builder)
        .expect("populate ecommerce-puppet graph");
    let (nodes, edges) = builder.into_graph();

    let class_count = nodes
        .iter()
        .filter(|n| n.node_type == NodeType::PuppetClass)
        .count();
    let module_count = nodes
        .iter()
        .filter(|n| n.node_type == NodeType::PuppetModule)
        .count();
    let includes_count = edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::IncludesClass)
        .count();

    assert!(class_count > 0, "expected PuppetClass nodes, got 0");
    assert!(
        module_count > 0,
        "expected PuppetModule from metadata.json, got 0"
    );
    assert!(includes_count > 0, "expected IncludesClass edges, got 0");
}

/// Example `expect-test` conformance test for Puppet `include`/`inherits` and polyglot isolation.
#[test]
fn expect_puppet_class_inheritance_and_polyglot_isolation() {
    let (nodes, edges) = extract_graph(&[
        (
            "manifests/classes.pp",
            "\
class profile::base {}
class other::base {}
class profile::app inherits profile::base {
  include other::base
}
",
        ),
        (
            "app.rb",
            "\
class Child < Base
end
",
        ),
    ]);

    let actual = render_canonical_graph(&nodes, &edges);
    expect![[r#"
        NODE Class:Base @ <external>
        NODE Class:Child @ app.rb:1
        NODE Function:cfg:other::base @ manifests/classes.pp:2
        NODE Function:cfg:profile::app @ manifests/classes.pp:3
        NODE Function:cfg:profile::base @ manifests/classes.pp:1
        NODE PuppetClass:other::base @ manifests/classes.pp:2
        NODE PuppetClass:profile::app @ manifests/classes.pp:3
        NODE PuppetClass:profile::base @ manifests/classes.pp:1
        EDGE Extends Class:Child -> Class:Base
        EDGE IncludesClass PuppetClass:profile::app -> PuppetClass:other::base
        EDGE InheritsClass PuppetClass:profile::app -> PuppetClass:profile::base
    "#]]
    .assert_eq(&actual);
}

/// Example `expect-test` conformance test for Rust struct, trait impl, and call resolution.
#[test]
fn expect_rust_trait_impl_and_call_graph() {
    let (nodes, edges) = extract_graph(&[(
        "src/lib.rs",
        "\
pub trait Greeter {
    fn greet(&self);
}

pub struct Bot;

impl Greeter for Bot {
    fn greet(&self) {
        helper();
    }
}

fn helper() {}
",
    )]);

    let actual = render_canonical_graph(&nodes, &edges);
    expect![[r#"
        NODE Function:Bot::greet @ src/lib.rs:8
        NODE Function:Greeter::greet @ src/lib.rs:2
        NODE Function:helper @ src/lib.rs:13
        NODE Interface:Greeter @ src/lib.rs:1
        NODE Struct:Bot @ src/lib.rs:5
        EDGE Calls Function:Bot::greet -> Function:helper
        EDGE Implements Struct:Bot -> Interface:Greeter
        EDGE Overrides Function:Bot::greet -> Function:Greeter::greet
    "#]]
    .assert_eq(&actual);
}
