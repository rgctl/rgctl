#[path = "../../../tests/support/cfg_cache_fixture.rs"]
mod cfg_cache_fixture;

use super::*;
use crate::analysis::FunctionAnalysis;

#[test]
fn cache_rebuilds_only_methods_with_changed_identity_body_or_position() {
    use rgctl_pipeline::{PipelineConfig, ProcessingPipeline};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source_file = root.join("Library.java");
    let snapshot = root.join(".rgctl/graph.snapshot.bin");
    let storage = AnalysisStorage::new(root.join(".rgctl/analysis"));
    storage.ensure_dir().unwrap();
    let mut registry = rgctl_registry::LanguageRegistry::empty();
    rgctl_lang_java::register(&mut registry);
    let registry = Arc::new(registry);
    let pipeline = ProcessingPipeline::with_config(
        registry.clone(),
        PipelineConfig {
            materialize_fields: true,
            ..Default::default()
        },
    );
    for (case, source, expected) in cfg_cache_fixture::revisions() {
        if std::fs::read_to_string(&source_file).ok().as_ref() != Some(&source) {
            std::fs::write(&source_file, &source).unwrap();
            pipeline
                .process_files_to_snapshot(
                    root,
                    std::slice::from_ref(&source_file),
                    &snapshot,
                    None,
                )
                .unwrap();
        }
        let store = SnapshotNodeStore::open(&snapshot).unwrap();
        let result = run_cfg_analysis_batch_with_registry(
            &[],
            Some(&store),
            &storage,
            root,
            CfgAnalysisOptions {
                archive_output: Some((
                    crate::analysis::CfgPdgArchive::default_path(root),
                    store.content_digest().unwrap().to_owned(),
                )),
                with_operands: true,
                ..Default::default()
            },
            None,
            &registry,
        );
        let mut rebuilt: Vec<_> = result
            .index_entries
            .iter()
            .map(|entry| entry.source_location.unwrap().start_line)
            .collect();
        rebuilt.sort_unstable();
        assert_eq!(rebuilt, expected, "{case}");
        assert_eq!(result.recomputed, expected.len(), "{case}");
        assert_eq!(result.cache_hits, 3 - expected.len(), "{case}");
        assert_eq!(result.skipped_unchanged, result.cache_hits, "{case}");
    }
}

#[test]
fn relocated_or_unknown_source_cannot_reuse_absolute_operand_spans() {
    let mut original = Node::new(rgctl_graph::schema::NodeType::Function, "example")
        .with_file_path("example.js")
        .with_code_hash("same")
        .with_byte_spans(Some(0), Some(40), None, None, None);
    original.start_line = Some(1);
    let key = analysis_cache_key(original.id, "same");
    let cache = CfgIncrementalCache {
        index: HashMap::from([(
            key.clone(),
            AnalysisIndexEntry {
                stable_key: key,
                function_id: original.id,
                code_hash: "same".into(),
                source_location: crate::analysis::storage::AnalysisSourceLocation::from_node(
                    &original,
                ),
                flow_count: 0,
                vulnerable_count: 0,
            },
        )]),
    };
    assert!(try_fast_cache_hit(&original, "same", &cache).is_some());
    assert!(try_full_incremental_shortcut(std::slice::from_ref(&original), &cache).is_some());
    let mut moved = original.clone();
    moved.start_byte = Some(20);
    moved.end_byte = Some(60);
    moved.start_line = Some(3);
    assert!(try_fast_cache_hit(&moved, "same", &cache).is_none());
    assert!(try_full_incremental_shortcut(std::slice::from_ref(&moved), &cache).is_none());
    let mut unknown = original;
    unknown.start_byte = None;
    assert!(try_fast_cache_hit(&unknown, "same", &cache).is_none());
}

#[test]
fn identical_name_and_body_cache_cannot_remap_another_overload() {
    let mut first = Node::new(rgctl_graph::schema::NodeType::Function, "quote")
        .with_file_path("Library.java")
        .with_identity_discriminator("(int)")
        .with_code_hash("same")
        .with_byte_spans(Some(0), Some(10), None, None, None);
    let mut second = Node::new(rgctl_graph::schema::NodeType::Function, "quote")
        .with_file_path("Library.java")
        .with_identity_discriminator("(String)")
        .with_code_hash("same")
        .with_byte_spans(Some(0), Some(10), None, None, None);
    first.start_line = Some(1);
    second.start_line = Some(1);
    let key = analysis_cache_key(first.id, "same");
    let cache = CfgIncrementalCache {
        index: std::collections::HashMap::from([(
            key.clone(),
            AnalysisIndexEntry {
                stable_key: key,
                function_id: first.id,
                code_hash: "same".into(),
                source_location: crate::analysis::storage::AnalysisSourceLocation::from_node(
                    &first,
                ),
                flow_count: 0,
                vulnerable_count: 0,
            },
        )]),
    };
    assert!(try_fast_cache_hit(&first, "same", &cache).is_some());
    assert!(try_fast_cache_hit(&second, "same", &cache).is_none());
    assert!(try_full_incremental_shortcut(&[first, second], &cache).is_none());
}

#[test]
fn single_encode_matches_bincode_struct_serialization_byte_for_byte() {
    let src = "fn compute(x: i32) -> i32 { if x > 0 { x + 1 } else { x - 1 } }";
    let cfg = build_cfg_for_function("rust", src, "compute").expect("cfg");
    let pdg = ProgramDependenceGraph::build(&cfg, src.as_bytes()).expect("pdg");
    let fn_id = Uuid::new_v4();
    let cfg_arc = Arc::new(cfg.clone());
    let pdg_arc = Arc::new(pdg.clone());

    let expected_analysis = FunctionAnalysis {
        function_id: fn_id,
        function_name: "compute".to_string(),
        file_path: "src/lib.rs".to_string(),
        code_hash: Some("hash123".to_string()),
        cfg: Some(Arc::clone(&cfg_arc)),
        pdg: Some(Arc::clone(&pdg_arc)),
        dominance: None,
        taint: None,
    };
    let expected_archive = CfgPdgRecord {
        function_id: fn_id,
        code_hash: "hash123".to_string(),
        function_name: "compute".to_string(),
        file_path: Some("src/lib.rs".to_string()),
        cfg: cfg_arc,
        pdg: pdg_arc,
    };

    let (actual_analysis, actual_archive) = encode_analysis_and_archive_bytes(
        fn_id,
        "compute",
        "src/lib.rs",
        "hash123",
        &cfg,
        Some(&pdg),
        &None,
    )
    .expect("single encode");

    assert_eq!(
        actual_analysis,
        bincode::serialize(&expected_analysis).expect("expected analysis"),
    );
    assert_eq!(
        actual_archive.expect("archive bytes"),
        bincode::serialize(&expected_archive).expect("expected archive"),
    );
}

#[test]
fn bodiless_declarations_skip_without_incrementing_error_count() {
    let mut decl = Node::new(rgctl_graph::schema::NodeType::Function, "onEvent")
        .with_file_path("Listener.java")
        .with_code_hash("decl_hash");
    decl.properties
        .insert("callable_role".to_string(), "declaration".to_string());

    let mut impl_fn = Node::new(rgctl_graph::schema::NodeType::Function, "handle")
        .with_file_path("Handler.java")
        .with_code_hash("impl_hash")
        .with_byte_spans(Some(0), Some(40), None, None, None);
    impl_fn.start_line = Some(1);
    let key = analysis_cache_key(impl_fn.id, "impl_hash");
    let cache = CfgIncrementalCache {
        index: std::collections::HashMap::from([(
            key.clone(),
            AnalysisIndexEntry {
                stable_key: key,
                function_id: impl_fn.id,
                code_hash: "impl_hash".into(),
                source_location: crate::analysis::storage::AnalysisSourceLocation::from_node(
                    &impl_fn,
                ),
                flow_count: 2,
                vulnerable_count: 1,
            },
        )]),
    };

    let shortcut = try_full_incremental_shortcut(&[decl, impl_fn], &cache).expect("shortcut hits");
    assert_eq!(shortcut.error_count, 0);
    assert_eq!(shortcut.skip_bodiless_declaration, 1);
    assert_eq!(shortcut.success_count, 1);
}
