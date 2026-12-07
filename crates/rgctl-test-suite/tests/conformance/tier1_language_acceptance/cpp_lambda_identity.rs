//! Lambda identity follows its logical callable owner, independent of source coordinates.
use super::*;

fn full(file: &str) -> String {
    format!("/repo/{file}")
}

type Span = (u32, u32);

fn ast_spans(file: &str, source: &str) -> (Vec<Span>, Vec<Span>) {
    let path = full(file);
    let plugin = acceptance_registry()
        .get_plugin_for_file(Path::new(&path))
        .unwrap();
    let tree = rgctl_plugin_helpers::parse_source(
        source.as_bytes(),
        Path::new(&path),
        plugin.grammar().unwrap(),
    )
    .unwrap();
    assert!(!tree.root_node().has_error(), "valid C++ fixture");
    let mut lambdas = Vec::new();
    let mut functions = Vec::new();
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        let span = (node.start_byte() as u32, node.end_byte() as u32);
        match node.kind() {
            "lambda_expression" => lambdas.push(span),
            "function_definition" => functions.push(span),
            _ => {}
        }
        for child in node.named_children(&mut node.walk()) {
            pending.push(child);
        }
    }
    lambdas.sort_unstable();
    functions.sort_unstable();
    (lambdas, functions)
}

/// Select actual original AST declarations by exact file and full source span.
/// Generated spelling is deliberately not part of the selector or expectation.
fn lambdas<'a>(built: &'a AcceptanceGraph, file: &str, source: &str) -> Vec<&'a Node> {
    let path = full(file);
    let extraction = built
        .extractions
        .iter()
        .find(|e| e.path == Path::new(&path))
        .unwrap();
    let (spans, functions) = ast_spans(file, source);
    let mut native_keys = BTreeSet::new();
    let mut result = Vec::new();
    for span in &spans {
        let native: Vec<_> = extraction
            .symbols
            .iter()
            .filter(|symbol| {
                symbol.symbol_type == rgctl_plugin_api::SymbolType::Function
                    && symbol.start_byte.zip(symbol.end_byte) == Some(*span)
            })
            .collect();
        assert_eq!(
            native.len(),
            1,
            "one native symbol for each source lambda: {span:?}"
        );
        native_keys.insert((
            native[0]
                .qualified_name
                .as_deref()
                .unwrap_or(&native[0].name)
                .to_owned(),
            native[0].identity_discriminator_str().map(str::to_owned),
        ));
        let nodes: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Function
                    && node.file_path.as_deref() == Some(path.as_str())
                    && node.start_byte.zip(node.end_byte) == Some(*span)
            })
            .collect();
        assert_eq!(
            nodes.len(),
            1,
            "one graph callable for each native lambda span: {span:?}"
        );
        assert!(nodes[0].code_hash.is_some(), "lambda body hash");
        result.push(nodes[0]);
    }
    assert_eq!(
        native_keys.len(),
        spans.len(),
        "distinct native callable identities"
    );
    assert_eq!(
        result.iter().map(|n| n.id).collect::<BTreeSet<_>>().len(),
        spans.len(),
        "distinct graph lambda IDs"
    );
    let expected: BTreeSet<_> = spans.iter().chain(&functions).copied().collect();
    let actual: Vec<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function && node.file_path.as_deref() == Some(path.as_str())
        })
        .collect();
    assert_eq!(
        actual.len(),
        expected.len(),
        "exact callable count; no duplicate or invented functions"
    );
    assert_eq!(
        actual
            .iter()
            .map(|node| node
                .start_byte
                .zip(node.end_byte)
                .expect("source callable span"))
            .collect::<BTreeSet<_>>(),
        expected,
        "all functions correspond exactly to actual source declarations",
    );
    assert!(
        !built.nodes.iter().any(|node| {
            node.properties.get("is_external_stub").map(String::as_str) == Some("true")
        }),
        "these complete fixtures need no invented declaration stubs"
    );
    result
}

fn named<'a>(built: &'a AcceptanceGraph, file: &str, name: &str) -> &'a Node {
    let path = full(file);
    let found: Vec<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name == name
                && node.file_path.as_deref() == Some(path.as_str())
        })
        .collect();
    assert_eq!(found.len(), 1, "one exact source function {file}:{name}");
    found[0]
}

fn declaration_at<'a>(
    built: &'a AcceptanceGraph,
    file: &str,
    source: &str,
    marker: &str,
) -> &'a Node {
    assert_eq!(source.matches(marker).count(), 1);
    let start = source.find(marker).unwrap() as u32;
    let path = full(file);
    let found: Vec<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.file_path.as_deref() == Some(path.as_str())
                && node.start_byte == Some(start)
        })
        .collect();
    assert_eq!(found.len(), 1, "exact declaration source marker {marker}");
    found[0]
}

fn stable(before: &Node, after: &Node) {
    assert_eq!(
        before.id, after.id,
        "layout/body/parameter spelling changed UUID"
    );
    assert_eq!(
        before.name, after.name,
        "source positions must not name the callable"
    );
    assert_eq!(
        before.qualified_name, after.qualified_name,
        "stable logical owner/name"
    );
    assert_eq!(
        before.identity_discriminator(),
        after.identity_discriminator(),
        "stable callable discriminator"
    );
}

fn site(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    marker: &str,
    invocation: &str,
    owner: &Node,
    target: Option<&Node>,
) {
    assert_eq!(source.matches(marker).count(), 1, "unique source context");
    assert_eq!(
        marker.matches(invocation).count(),
        1,
        "unique invocation in context"
    );
    let start = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    let end = start + invocation.len();
    let path = full(file);
    let extraction = built
        .extractions
        .iter()
        .find(|e| e.path == Path::new(&path))
        .unwrap();
    let facts: Vec<_> = extraction
        .relations
        .iter()
        .filter(|relation| {
            relation.relation_type == rgctl_plugin_api::RelationType::Calls
                && native_call_span(extraction, relation) == Some((start, end))
        })
        .collect();
    assert_eq!(facts.len(), 1, "exact original invocation fact");
    assert_eq!(
        facts[0].from,
        owner
            .qualified_name
            .as_deref()
            .unwrap_or(owner.name.as_str()),
        "native source owner"
    );
    if target.is_none() {
        assert!(facts[0].indirect_call, "unknown callback remains indirect");
    } else {
        assert!(!facts[0].indirect_call, "direct literal binding is proven");
    }
    let (nodes, edges) = graph_from_call_spans(built, file, &[(start, end)]);
    exact_calls(
        &nodes,
        &edges,
        owner,
        &target.into_iter().collect::<Vec<_>>(),
    );
}

const SAME_LINE: &str = "int cap_left(){return 1;} int cap_right(){return 2;} int leaf_left(int state){return state;} int leaf_right(int state){return state;} int run(){auto first=[state=cap_left()] {return leaf_left(state);}; auto second=[state=cap_right()] {return leaf_right(state);}; return first()+second();}";

#[test]
fn same_line_lambdas_keep_distinct_declarations_capture_owners_and_call_targets() {
    let file = "src/same_line.cpp";
    let built = graph_with_facts(&[(file, SAME_LINE)]);
    let closures = lambdas(&built, file, SAME_LINE);
    assert_eq!(closures.len(), 2);
    let owner = named(&built, file, "run");
    site(
        &built,
        file,
        SAME_LINE,
        "return first()+second()",
        "first()",
        owner,
        Some(closures[0]),
    );
    site(
        &built,
        file,
        SAME_LINE,
        "return first()+second()",
        "second()",
        owner,
        Some(closures[1]),
    );
    site(
        &built,
        file,
        SAME_LINE,
        "[state=cap_left()]",
        "cap_left()",
        owner,
        Some(named(&built, file, "cap_left")),
    );
    site(
        &built,
        file,
        SAME_LINE,
        "[state=cap_right()]",
        "cap_right()",
        owner,
        Some(named(&built, file, "cap_right")),
    );
    site(
        &built,
        file,
        SAME_LINE,
        "return leaf_left(state)",
        "leaf_left(state)",
        closures[0],
        Some(named(&built, file, "leaf_left")),
    );
    site(
        &built,
        file,
        SAME_LINE,
        "return leaf_right(state)",
        "leaf_right(state)",
        closures[1],
        Some(named(&built, file, "leaf_right")),
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        owner,
        &[
            closures[0],
            closures[1],
            named(&built, file, "cap_left"),
            named(&built, file, "cap_right"),
        ],
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        closures[0],
        &[named(&built, file, "leaf_left")],
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        closures[1],
        &[named(&built, file, "leaf_right")],
    );
}

const PARAMETERIZED: &str = r#"int leaf(int value) { return value + 11; }
int run(int value) {
    auto selected = [value](int item) { return leaf(value + item); };
    return selected(value);
}
"#;

#[test]
fn lambda_and_named_identities_survive_line_layout_and_parameter_spelling_changes() {
    let file = "src/layout.cpp";
    let before = graph_with_facts(&[(file, PARAMETERIZED)]);
    let original = lambdas(&before, file, PARAMETERIZED);
    assert_eq!(original.len(), 1);
    for source in [
        PARAMETERIZED
            .replace("value", "renamed")
            .replace("item", "entry"),
        format!(
            "


{PARAMETERIZED}"
        ),
        PARAMETERIZED
            .replace(
                "auto selected =",
                "auto
 selected
 =",
            )
            .replace(
                "return leaf(",
                "return
 leaf(",
            ),
    ] {
        let after = graph_with_facts(&[(file, source.as_str())]);
        let changed = lambdas(&after, file, &source);
        assert_eq!(changed.len(), 1);
        stable(original[0], changed[0]);
        for name in ["leaf", "run"] {
            stable(named(&before, file, name), named(&after, file, name));
        }
        exact_calls(
            &after.nodes,
            &after.edges,
            named(&after, file, "run"),
            &[changed[0]],
        );
        exact_calls(
            &after.nodes,
            &after.edges,
            changed[0],
            &[named(&after, file, "leaf")],
        );
    }
}

#[test]
fn adding_a_lambda_in_an_unrelated_owner_preserves_existing_owner_local_identity() {
    let file = "src/owner_local.cpp";
    let source = "int leaf(){return 1;} int unrelated(){return 0;} int run(){auto selected=[] {return leaf();};return selected();}";
    let changed = source.replace(
        "int unrelated(){return 0;}",
        "int unrelated(){auto noise=[] {return 0;};return 0;}",
    );
    let before = graph_with_facts(&[(file, source)]);
    let original = lambdas(&before, file, source);
    assert_eq!(original.len(), 1);
    let after = graph_with_facts(&[(file, changed.as_str())]);
    let changed_lambdas = lambdas(&after, file, &changed);
    assert_eq!(changed_lambdas.len(), 2);
    let target = declaration_at(&after, file, &changed, "[] {return leaf();}");
    stable(original[0], target);
    assert_eq!(original[0].code_hash, target.code_hash);
    stable(named(&before, file, "run"), named(&after, file, "run"));
    assert_eq!(
        named(&before, file, "run").code_hash,
        named(&after, file, "run").code_hash
    );
    exact_calls(
        &after.nodes,
        &after.edges,
        named(&after, file, "run"),
        &[target],
    );
    exact_calls(
        &after.nodes,
        &after.edges,
        target,
        &[named(&after, file, "leaf")],
    );
}

#[test]
fn changing_the_enclosing_named_owner_changes_lambda_identity_only_with_that_owner() {
    let file = "src/owner_rename.cpp";
    let source =
        "int leaf(){return 1;} int owner(){auto selected=[] {return leaf();};return selected();}";
    let renamed = source.replace("int owner()", "int renamed_owner()");
    let before = graph_with_facts(&[(file, source)]);
    let after = graph_with_facts(&[(file, renamed.as_str())]);
    let old = lambdas(&before, file, source);
    let new = lambdas(&after, file, &renamed);
    assert_eq!(old.len(), 1);
    assert_eq!(new.len(), 1);
    assert_ne!(
        old[0].id, new[0].id,
        "anonymous declaration identity includes its logical callable owner"
    );
    stable(named(&before, file, "leaf"), named(&after, file, "leaf"));
    assert_eq!(
        old[0].code_hash, new[0].code_hash,
        "unchanged lambda source body"
    );
    exact_calls(
        &after.nodes,
        &after.edges,
        named(&after, file, "renamed_owner"),
        &[new[0]],
    );
    exact_calls(
        &after.nodes,
        &after.edges,
        new[0],
        &[named(&after, file, "leaf")],
    );
}

#[test]
fn overloaded_same_named_owners_keep_same_signature_lambdas_distinct() {
    let file = "src/overloaded.cpp";
    let source = "int left(){return 1;} int right(){return 2;} int owner(int value){auto selected=[] {return left();};return selected()+value;} int owner(double value){auto selected=[] {return right();};return selected()+static_cast<int>(value);}";
    let built = graph_with_facts(&[(file, source)]);
    let closures = lambdas(&built, file, source);
    assert_eq!(closures.len(), 2);
    let first = declaration_at(&built, file, source, "int owner(int value)");
    let second = declaration_at(&built, file, source, "int owner(double value)");
    assert_ne!(first.id, second.id);
    assert_ne!(
        first.identity_discriminator(),
        second.identity_discriminator()
    );
    assert_ne!(
        closures[0].id, closures[1].id,
        "lambda owner includes overload identity"
    );
    exact_calls(&built.nodes, &built.edges, first, &[closures[0]]);
    exact_calls(&built.nodes, &built.edges, second, &[closures[1]]);
    exact_calls(
        &built.nodes,
        &built.edges,
        closures[0],
        &[named(&built, file, "left")],
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        closures[1],
        &[named(&built, file, "right")],
    );
}

#[test]
fn nested_lambda_invocations_keep_each_actual_callable_owner() {
    let file = "src/nested.cpp";
    let source = r#"int leaf(){return 1;}
int run(int value) {
    auto outer = [value] {
        auto inner = [value] { return leaf() + value; };
        return inner();
    };
    return outer();
}
"#;
    let built = graph_with_facts(&[(file, source)]);
    let closures = lambdas(&built, file, source);
    assert_eq!(closures.len(), 2);
    let owner = named(&built, file, "run");
    site(
        &built,
        file,
        source,
        "return outer()",
        "outer()",
        owner,
        Some(closures[0]),
    );
    site(
        &built,
        file,
        source,
        "return inner()",
        "inner()",
        closures[0],
        Some(closures[1]),
    );
    site(
        &built,
        file,
        source,
        "return leaf()",
        "leaf()",
        closures[1],
        Some(named(&built, file, "leaf")),
    );
    exact_calls(&built.nodes, &built.edges, owner, &[closures[0]]);
    exact_calls(&built.nodes, &built.edges, closures[0], &[closures[1]]);
    exact_calls(
        &built.nodes,
        &built.edges,
        closures[1],
        &[named(&built, file, "leaf")],
    );
}

#[test]
fn editing_one_lambda_body_preserves_ids_and_sibling_hashes() {
    let file = "src/hashes.cpp";
    let source = r#"int leaf(){return 1;}
int unrelated(){return 3;}
int run() {
    auto first=[] {return leaf()+11;};
    auto second=[] {return leaf()+21;};
    return first()+second();
}
"#;
    let changed = source.replace("leaf()+11", "leaf()+12");
    let before = graph_with_facts(&[(file, source)]);
    let after = graph_with_facts(&[(file, changed.as_str())]);
    let old = lambdas(&before, file, source);
    let new = lambdas(&after, file, &changed);
    assert_eq!(old.len(), 2);
    assert_eq!(new.len(), 2);
    for (old, new) in old.iter().zip(&new) {
        stable(old, new);
    }
    for name in ["leaf", "unrelated", "run"] {
        stable(named(&before, file, name), named(&after, file, name));
    }
    assert_ne!(
        old[0].code_hash, new[0].code_hash,
        "edited callable body hash changes"
    );
    assert_eq!(
        old[1].code_hash, new[1].code_hash,
        "sibling body hash remains isolated"
    );
    for name in ["leaf", "unrelated"] {
        assert_eq!(
            named(&before, file, name).code_hash,
            named(&after, file, name).code_hash
        );
    }
    // The established hash contract covers exact declaration/body source bytes;
    // the enclosing run span contains the edited lambda and legitimately changes.
    assert_ne!(
        named(&before, file, "run").code_hash,
        named(&after, file, "run").code_hash
    );
    exact_calls(
        &after.nodes,
        &after.edges,
        named(&after, file, "run"),
        &[new[0], new[1]],
    );
    for closure in new {
        exact_calls(
            &after.nodes,
            &after.edges,
            closure,
            &[named(&after, file, "leaf")],
        );
    }
}

#[test]
fn creating_a_lambda_does_not_resolve_an_unknown_callback_to_it() {
    let file = "src/unknown.cpp";
    let source = "int leaf(){return 1;} int run(int (*callback)()){auto selected=[] {return leaf();};return callback();}";
    let built = graph_with_facts(&[(file, source)]);
    let closures = lambdas(&built, file, source);
    assert_eq!(closures.len(), 1);
    let owner = named(&built, file, "run");
    site(
        &built,
        file,
        source,
        "return callback()",
        "callback()",
        owner,
        None,
    );
    exact_calls(&built.nodes, &built.edges, owner, &[]);
    exact_calls(
        &built.nodes,
        &built.edges,
        closures[0],
        &[named(&built, file, "leaf")],
    );
}

fn cached_graph(
    files: &[(&str, &str)],
    cache: Arc<rgctl_extraction::facts_cache::FactsCache>,
) -> AcceptanceGraph {
    let extractor = Extractor::new(Arc::clone(acceptance_registry()))
        .with_repo_root("/repo")
        .with_facts_cache(cache);
    let extractions: Vec<_> = files
        .iter()
        .map(|(file, source)| {
            extractor
                .extract_file_with_source(Path::new(&full(file)), source.as_bytes().to_vec())
                .unwrap()
        })
        .collect();
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    extractor
        .populate_graph(&extractions, &mut builder)
        .unwrap();
    let (nodes, edges) = builder.into_graph();
    AcceptanceGraph {
        nodes,
        edges,
        extractions,
    }
}

fn graph_identity(built: &AcceptanceGraph) -> (BTreeSet<String>, BTreeSet<String>) {
    (
        built
            .nodes
            .iter()
            .map(|node| {
                format!(
                    "{:?}:{}:{:?}:{:?}",
                    node.node_type, node.id, node.qualified_name, node.code_hash
                )
            })
            .collect(),
        built
            .edges
            .iter()
            .map(|edge| format!("{:?}:{}:{}", edge.edge_type, edge.from, edge.to))
            .collect(),
    )
}

#[test]
fn identical_lambda_source_in_distinct_files_preserves_cache_and_file_order_identity() {
    let source = "static int leaf(){return 1;} static int run(){auto selected=[] {return leaf();};return selected();}";
    let files = [("left/unit.cpp", source), ("right/unit.cpp", source)];
    let cache = Arc::new(rgctl_extraction::facts_cache::FactsCache::new());
    let before = cached_graph(&files, Arc::clone(&cache));
    assert!(
        cache.miss_count() > 0 && cache.hit_count() > 0,
        "actual same-basename duplicate-source replay"
    );
    let uncached = graph_with_facts(&files);
    assert_eq!(
        graph_identity(&uncached),
        graph_identity(&before),
        "cached facts must match independently extracted per-file identities and targets",
    );
    let mut ids = BTreeSet::new();
    for (file, source) in files {
        let closures = lambdas(&before, file, source);
        assert_eq!(closures.len(), 1);
        ids.insert(closures[0].id);
        exact_calls(
            &before.nodes,
            &before.edges,
            named(&before, file, "run"),
            &[closures[0]],
        );
        exact_calls(
            &before.nodes,
            &before.edges,
            closures[0],
            &[named(&before, file, "leaf")],
        );
    }
    assert_eq!(
        ids.len(),
        2,
        "file identity keeps identical anonymous source distinct"
    );
    let after = cached_graph(&[files[1], files[0]], Arc::clone(&cache));
    assert_eq!(
        graph_identity(&before),
        graph_identity(&after),
        "cache/reversed file order preserves exact graph"
    );
    for (file, source) in files {
        let old = lambdas(&before, file, source);
        let new = lambdas(&after, file, source);
        stable(old[0], new[0]);
    }
}

#[test]
fn distinct_same_line_lambda_identities_and_targets_survive_snapshot_roundtrip() {
    let file = "src/snapshot.cpp";
    let before = graph_with_facts(&[(file, SAME_LINE)]);
    let original = lambdas(&before, file, SAME_LINE);
    assert_eq!(original.len(), 2);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("graph.bin");
    rgctl_graph::write_columnar_from_nodes_edges(before.nodes.clone(), before.edges.clone(), &path)
        .unwrap();
    let loaded = rgctl_graph::CodeGraph::open_snapshot(&path)
        .unwrap()
        .snapshot()
        .unwrap();
    let after = AcceptanceGraph {
        nodes: loaded.nodes,
        edges: loaded.edges,
        extractions: before.extractions.clone(),
    };
    let restored = lambdas(&after, file, SAME_LINE);
    assert_eq!(restored.len(), 2);
    for (old, new) in original.iter().zip(&restored) {
        stable(old, new);
        assert_eq!(old.code_hash, new.code_hash);
    }
    assert_eq!(graph_identity(&before), graph_identity(&after));
    exact_calls(
        &after.nodes,
        &after.edges,
        named(&after, file, "run"),
        &[
            restored[0],
            restored[1],
            named(&after, file, "cap_left"),
            named(&after, file, "cap_right"),
        ],
    );
    exact_calls(
        &after.nodes,
        &after.edges,
        restored[0],
        &[named(&after, file, "leaf_left")],
    );
    exact_calls(
        &after.nodes,
        &after.edges,
        restored[1],
        &[named(&after, file, "leaf_right")],
    );
}
