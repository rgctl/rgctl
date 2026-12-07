//! Language-specific acceptance contracts for native Tier 1 graph construction.
//! Run: cargo test --test tier1_language_acceptance -- --nocapture
//! Required failures intentionally remain visible; this suite never patches producers.

use rgctl_extraction::{Extractor, GraphBuilder};
use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
use std::{
    path::Path,
    sync::{Arc, OnceLock},
};

struct AcceptanceGraph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub extractions: Vec<rgctl_extraction::FileExtraction>,
}

fn graph(files: &[(&str, &str)]) -> (Vec<Node>, Vec<Edge>) {
    let result = graph_with_facts(files);
    (result.nodes, result.edges)
}

fn acceptance_registry() -> &'static Arc<rgctl_registry::LanguageRegistry> {
    static REGISTRY: OnceLock<Arc<rgctl_registry::LanguageRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Arc::new(rgctl_languages::default_registry()))
}

fn acceptance_extractor() -> &'static Extractor {
    static EXTRACTOR: OnceLock<Extractor> = OnceLock::new();
    EXTRACTOR
        .get_or_init(|| Extractor::new(Arc::clone(acceptance_registry())).with_repo_root("/repo"))
}

/// Preserve the exact qualified native facts used for the materialized graph.
fn graph_with_facts(files: &[(&str, &str)]) -> AcceptanceGraph {
    let registry = acceptance_registry();
    let extractor = acceptance_extractor();
    let extractions: Vec<_> = files
        .iter()
        .map(|(file, source)| {
            let path = Path::new("/repo").join(file);
            let plugin = registry
                .get_plugin_for_file(&path)
                .expect("fixture language");
            if let Some(grammar) = plugin.grammar() {
                let tree = rgctl_plugin_helpers::parse_source(source.as_bytes(), &path, grammar)
                    .expect("parse acceptance fixture");
                assert!(
                    !tree.root_node().has_error(),
                    "{file}: fixture has invalid or unsupported syntax: {}",
                    tree.root_node().to_sexp()
                );
            }
            extractor
                .extract_file_with_source(&path, source.as_bytes().to_vec())
                .unwrap_or_else(|error| panic!("{file}: extraction failed: {error}"))
        })
        .collect();
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    extractor
        .populate_graph(&extractions, &mut builder)
        .expect("populate acceptance graph");
    let (nodes, edges) = builder.into_graph();
    AcceptanceGraph {
        nodes,
        edges,
        extractions,
    }
}

fn source_point_byte(source: &[u8], line: usize, column: usize) -> Option<usize> {
    let prior_lines = line.checked_sub(1)?;
    let mut start = 0;
    for _ in 0..prior_lines {
        start += source
            .get(start..)?
            .iter()
            .position(|&byte| byte == b'\n')?
            + 1;
    }
    let byte = start.checked_add(column)?;
    (byte <= source.len()).then_some(byte)
}

fn native_call_span(
    extraction: &rgctl_extraction::FileExtraction,
    relation: &rgctl_plugin_api::Relation,
) -> Option<(usize, usize)> {
    // The dedicated call_site_* fields describe the callee/reference token,
    // not necessarily the whole invocation (e.g. selected versus selected(ops)).
    // SourceLocation is emitted for the native call node and distinguishes
    // nested invocations sharing the same start.
    let start = source_point_byte(
        &extraction.source,
        relation.location.start_line,
        relation.location.start_column,
    )?;
    let end = source_point_byte(
        &extraction.source,
        relation.location.end_line,
        relation.location.end_column,
    )?;
    (start <= end && end <= extraction.source.len()).then_some((start, end))
}

/// Exact source starts, never a broad enclosing declaration/line interval.
fn call_facts_at<'a>(
    graph: &'a AcceptanceGraph,
    file: &str,
    start_byte: usize,
) -> Vec<&'a rgctl_plugin_api::Relation> {
    graph
        .extractions
        .iter()
        .filter(|extraction| extraction.path.ends_with(file))
        .flat_map(|extraction| {
            extraction.relations.iter().filter(move |relation| {
                relation.relation_type == rgctl_plugin_api::RelationType::Calls
                    && native_call_span(extraction, relation)
                        .is_some_and(|(start, _)| start == start_byte)
            })
        })
        .collect()
}

/// A full span distinguishes nested invocations that share a starting byte.
fn call_facts_for_span<'a>(
    graph: &'a AcceptanceGraph,
    file: &str,
    start_byte: usize,
    end_byte: usize,
) -> Vec<&'a rgctl_plugin_api::Relation> {
    graph
        .extractions
        .iter()
        .filter(|extraction| extraction.path.ends_with(file))
        .flat_map(|extraction| {
            extraction.relations.iter().filter(move |relation| {
                relation.relation_type == rgctl_plugin_api::RelationType::Calls
                    && native_call_span(extraction, relation) == Some((start_byte, end_byte))
            })
        })
        .collect()
}

fn graph_from_selected_calls(
    graph: &AcceptanceGraph,
    keep: impl Fn(&rgctl_extraction::FileExtraction, &rgctl_plugin_api::Relation) -> bool,
) -> (Vec<Node>, Vec<Edge>) {
    let mut extractions = graph.extractions.clone();
    for extraction in &mut extractions {
        // All symbol inventory and non-call facts remain unchanged. The subset
        // contains only actual original Calls; no target hints are manufactured.
        let selected: Vec<_> = extraction
            .relations
            .iter()
            .filter(|relation| {
                relation.relation_type != rgctl_plugin_api::RelationType::Calls
                    || keep(extraction, relation)
            })
            .cloned()
            .collect();
        extraction.relations = selected;
    }
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    acceptance_extractor()
        .populate_graph(&extractions, &mut builder)
        .expect("populate call-site acceptance graph");
    builder.into_graph()
}

fn graph_from_call_sites(
    graph: &AcceptanceGraph,
    file: &str,
    sites: &[usize],
) -> (Vec<Node>, Vec<Edge>) {
    graph_from_selected_calls(graph, |extraction, relation| {
        extraction.path.ends_with(file)
            && native_call_span(extraction, relation)
                .is_some_and(|(start, _)| sites.contains(&start))
    })
}

fn graph_from_call_spans(
    graph: &AcceptanceGraph,
    file: &str,
    sites: &[(usize, usize)],
) -> (Vec<Node>, Vec<Edge>) {
    graph_from_selected_calls(graph, |extraction, relation| {
        extraction.path.ends_with(file)
            && native_call_span(extraction, relation).is_some_and(|span| sites.contains(&span))
    })
}

#[path = "acceptance_support/import_contracts.rs"]
mod import_contracts;
use import_contracts::{
    assert_import_binding_search, assert_import_binding_use, call_facts_in_span,
};

#[path = "acceptance_support/native_environment.rs"]
mod native_environment;

macro_rules! language_contracts {
    ($($language:ident => $path:literal),+ $(,)?) => {
        $(#[path = $path] mod $language;)+
        const LANGUAGES: &[&str] = &[$(stringify!($language)),+];
    };
}

language_contracts! {
    bash => "tier1_language_acceptance/bash.rs",
    c => "tier1_language_acceptance/c.rs",
    cpp => "tier1_language_acceptance/cpp.rs",
    csharp => "tier1_language_acceptance/csharp.rs",
    dart => "tier1_language_acceptance/dart.rs",
    elixir => "tier1_language_acceptance/elixir.rs",
    erb => "tier1_language_acceptance/erb.rs",
    go => "tier1_language_acceptance/go.rs",
    groovy => "tier1_language_acceptance/groovy.rs",
    hcl => "tier1_language_acceptance/hcl.rs",
    java => "tier1_language_acceptance/java.rs",
    javascript => "tier1_language_acceptance/javascript.rs",
    kotlin => "tier1_language_acceptance/kotlin.rs",
    lua => "tier1_language_acceptance/lua.rs",
    markdown => "tier1_language_acceptance/markdown.rs",
    php => "tier1_language_acceptance/php.rs",
    puppet => "tier1_language_acceptance/puppet.rs",
    python => "tier1_language_acceptance/python.rs",
    ruby => "tier1_language_acceptance/ruby.rs",
    rust => "tier1_language_acceptance/rust.rs",
    scala => "tier1_language_acceptance/scala.rs",
    sql => "tier1_language_acceptance/sql.rs",
    swift => "tier1_language_acceptance/swift.rs",
    typescript => "tier1_language_acceptance/typescript.rs",
}

#[path = "tier1_language_acceptance/ecmascript_default_imports.rs"]
mod ecmascript_default_imports;

#[path = "tier1_language_acceptance/ecmascript_default_persistence.rs"]
mod ecmascript_default_persistence;

#[test]
fn acceptance_inventory_matches_every_tier1_language() {
    let expected: std::collections::BTreeSet<_> = rgctl_ast_coverage::bundled_specs()
        .iter()
        .map(|spec| spec.id)
        .collect();
    let actual: std::collections::BTreeSet<_> = LANGUAGES.iter().copied().collect();
    assert_eq!(
        LANGUAGES.len(),
        actual.len(),
        "duplicate acceptance language"
    );
    assert_eq!(
        actual, expected,
        "every Tier 1 language needs acceptance contracts"
    );
}
