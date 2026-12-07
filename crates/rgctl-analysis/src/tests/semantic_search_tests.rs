use super::*;
use rgctl_graph::backend::GraphBackend;
use rgctl_graph::schema::Node;
use std::collections::HashSet;

#[test]
fn quantize_round_trip_sign() {
    let floats = vec![1.0, -2.0, 0.0, 3.0];
    let bits = quantize_binary(&floats);
    assert_eq!(bits, vec![0b00001101]);
}

#[test]
fn hamming_distance_counts_bit_flips() {
    assert_eq!(hamming_distance(&[0b1111_0000], &[0b1010_0000]), 2);
}

#[test]
fn hamming_distance_matches_byte_wise_reference() {
    fn byte_wise(a: &[u8], b: &[u8]) -> u32 {
        a.iter()
            .zip(b.iter())
            .map(|(left, right)| (left ^ right).count_ones())
            .sum()
    }

    let a: Vec<u8> = (0..37).map(|i| (i * 17) as u8).collect();
    let b: Vec<u8> = (0..37).map(|i| (i * 31) as u8).collect();
    assert_eq!(hamming_distance(&a, &b), byte_wise(&a, &b));

    let packed = vec![0u8; packed_bytes(1024)];
    let mut flipped = packed.clone();
    flipped[0] = 0xFF;
    flipped[31] = 0x0F;
    assert_eq!(
        hamming_distance(&packed, &flipped),
        byte_wise(&packed, &flipped)
    );
}

#[test]
fn hamming_top_k_returns_smallest_distances() {
    let index = SemanticIndex {
        schema_version: SEMANTIC_INDEX_SCHEMA_VERSION,
        model_id: SIGN_HASH_MODEL_ID.into(),
        dimensions: 8,
        graph_digest: None,
        model_path: None,
        tokenizer_path: None,
        entries: (0..4)
            .map(|i| SemanticEntry {
                node_id: Uuid::new_v4(),
                name: format!("f{i}"),
                qualified_name: None,
                file_path: None,
                code_hash: None,
                node_type: None,
                kind: None,
                semantic_tags: None,
            })
            .collect(),
        binary_embeddings: vec![
            0b0000_0000, // dist 0
            0b0000_0001, // dist 1
            0b0000_0011, // dist 2
            0b1111_1111, // dist 8
        ],
    };
    let query = vec![0b0000_0000];
    let top = hamming_top_k(&index, &query, 2);
    assert_eq!(top, vec![(0, 0), (1, 1)]);
}

#[test]
fn sign_hash_embed_is_deterministic() {
    let a = sign_hash_embed("authenticate user token", 64);
    let b = sign_hash_embed("authenticate user token", 64);
    assert_eq!(a, b);
    assert_ne!(a, sign_hash_embed("revoke user token", 64));
}

#[test]
fn embed_text_for_function_includes_signature() {
    let node = Node::new(NodeType::Function, "run")
        .with_qualified_name("auth::run")
        .with_signature("async fn run(token: &str) -> bool");
    let text = embed_text_for_node(&node).unwrap();
    assert!(text.contains("auth::run"));
    assert!(text.contains("async fn run"));
}

#[test]
fn embed_text_skips_markup_heading_modules() {
    let heading = Node::new(NodeType::Module, "Checkout Flow")
        .with_property("kind".to_string(), "heading".to_string())
        .with_file_path("docs/guide.md");
    assert!(embed_text_for_function(&heading, None).is_none());
    assert!(embed_text_for_node(&heading).is_none());
}

#[test]
fn build_and_query_from_backend() {
    let mut backend = MemoryBackend::new();
    let n1 = Node::new(NodeType::Function, "authenticate")
        .with_qualified_name("auth::authenticate")
        .with_signature("fn authenticate(token: &str) -> bool");
    let n2 = Node::new(NodeType::Function, "revoke")
        .with_qualified_name("auth::revoke")
        .with_signature("fn revoke(token: &str)");
    let class = Node::new(NodeType::Class, "AuthService");
    backend.insert_node(n1.clone()).unwrap();
    backend.insert_node(n2.clone()).unwrap();
    backend.insert_node(class).unwrap();

    let index = build_from_backend(&backend, 128, None).unwrap();
    assert_eq!(index.len(), 2);

    // Prefer the distinctive name token — filler/synonym normalization in
    // `sign_hash_embed` can flatten weak overlaps like shared `token` args.
    let hits = query_index(&index, "authenticate", 2);
    assert_eq!(hits.len(), 2);
    let auth_hit = hits
        .iter()
        .find(|h| h.entry.node_id == n1.id)
        .expect("authenticate should be retrieved");
    let revoke_hit = hits
        .iter()
        .find(|h| h.entry.node_id == n2.id)
        .expect("revoke should be retrieved");
    assert!(
        auth_hit.distance <= revoke_hit.distance,
        "authenticate distance {} should be <= revoke {}",
        auth_hit.distance,
        revoke_hit.distance
    );
}

#[test]
fn persist_model_id_marks_embed_bodies() {
    assert_eq!(
        persist_semantic_model_id(SIGN_HASH_MODEL_ID, false),
        SIGN_HASH_MODEL_ID
    );
    let stored = persist_semantic_model_id(SIGN_HASH_MODEL_ID, true);
    assert_eq!(
        stored,
        format!("{SIGN_HASH_MODEL_ID}{EMBED_BODIES_MODEL_SUFFIX}")
    );
    assert_eq!(embedder_model_id(&stored), SIGN_HASH_MODEL_ID);
}

#[test]
fn save_load_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SEMANTIC_INDEX_FILE);
    let index = SemanticIndex {
        schema_version: SEMANTIC_INDEX_SCHEMA_VERSION,
        model_id: SIGN_HASH_MODEL_ID.into(),
        dimensions: 16,
        graph_digest: Some("abc".into()),
        model_path: None,
        tokenizer_path: None,
        entries: vec![SemanticEntry {
            node_id: Uuid::new_v4(),
            name: "main".into(),
            qualified_name: None,
            file_path: Some("src/main.rs".into()),
            code_hash: Some("abc".into()),
            node_type: None,
            kind: None,
            semantic_tags: None,
        }],
        binary_embeddings: vec![0b1010_1010, 0b0101_0101],
    };
    index.save(&path).unwrap();
    let loaded = SemanticIndex::load(&path).unwrap();
    assert_eq!(loaded, index);
}

#[test]
fn incremental_reuses_unchanged_code_hash() {
    let mut backend = MemoryBackend::new();
    let n1 = Node::new(NodeType::Function, "authenticate")
        .with_code_hash("h1")
        .with_signature("fn authenticate()");
    let n2 = Node::new(NodeType::Function, "revoke")
        .with_code_hash("h2")
        .with_signature("fn revoke()");
    backend.insert_node(n1).unwrap();
    backend.insert_node(n2.clone()).unwrap();

    let embedder = crate::semantic_embedder::SignHashEmbedder::new(64);
    let (index, stats) =
        build_index(&backend, &embedder, SemanticBuildOptions::fresh(64, None)).unwrap();
    assert_eq!(stats.embedded, 2);

    let (index2, stats2) = build_index(
        &backend,
        &embedder,
        SemanticBuildOptions {
            dimensions: 64,
            graph_digest: None,
            incremental: true,
            existing: Some(index),
            model_path: None,
            tokenizer_path: None,
            repo_root: None,
            embed_bodies: false,
            diffuse: None,
            scope: SemanticIndexScope::Functions,
        },
    )
    .unwrap();
    assert_eq!(stats2.reused, 2);
    assert_eq!(stats2.embedded, 0);
    assert_eq!(index2.len(), 2);

    // Change one function body hash — only that row re-embeds.
    let mut n2_updated = n2;
    n2_updated.code_hash = Some("h2-v2".into());
    n2_updated.signature = Some("fn revoke(token: &str)".into());
    backend.insert_node(n2_updated).unwrap();
    let (index3, stats3) = build_index(
        &backend,
        &embedder,
        SemanticBuildOptions {
            dimensions: 64,
            graph_digest: None,
            incremental: true,
            existing: Some(index2),
            model_path: None,
            tokenizer_path: None,
            repo_root: None,
            embed_bodies: false,
            diffuse: None,
            scope: SemanticIndexScope::Functions,
        },
    )
    .unwrap();
    assert_eq!(stats3.reused, 1);
    assert_eq!(stats3.embedded, 1);
    assert_eq!(index3.len(), 2);
}

#[test]
fn body_tokens_improve_retrieval_for_implementation_vocabulary() {
    let dir = tempfile::tempdir().unwrap();
    let rel = "src/net.rs";
    let abs = dir.path().join(rel);
    std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
    std::fs::write(
        &abs,
        "fn cryptic_a() {}\n\nfn cryptic_b() {\n    let port = ntohs(raw);\n}\n",
    )
    .unwrap();

    let mut backend = MemoryBackend::new();
    let opaque = Node::new(NodeType::Function, "cryptic_a")
        .with_file_path(rel)
        .with_location(1, 1);
    let helper = Node::new(NodeType::Function, "cryptic_b")
        .with_file_path(rel)
        .with_location(3, 5)
        .with_code_hash("body-v1");
    backend.insert_node(opaque.clone()).unwrap();
    backend.insert_node(helper.clone()).unwrap();

    let index_no_body = build_index(
        &backend,
        &crate::semantic_embedder::SignHashEmbedder::new(128),
        SemanticBuildOptions {
            dimensions: 128,
            graph_digest: None,
            incremental: false,
            existing: None,
            model_path: None,
            tokenizer_path: None,
            repo_root: None,
            embed_bodies: false,
            diffuse: None,
            scope: SemanticIndexScope::Functions,
        },
    )
    .unwrap()
    .0;

    let index_with_body = build_index(
        &backend,
        &crate::semantic_embedder::SignHashEmbedder::new(128),
        SemanticBuildOptions {
            dimensions: 128,
            graph_digest: None,
            incremental: false,
            existing: None,
            model_path: None,
            tokenizer_path: None,
            repo_root: Some(dir.path().to_path_buf()),
            embed_bodies: true,
            diffuse: None,
            scope: SemanticIndexScope::Functions,
        },
    )
    .unwrap()
    .0;

    let hits_no_body = query_index(&index_no_body, "ntohs packet port", 2);
    let hits_with_body = query_index(&index_with_body, "ntohs packet port", 2);

    let dist_no_body = hits_no_body
        .iter()
        .find(|hit| hit.entry.node_id == helper.id)
        .map(|hit| hit.distance)
        .expect("helper indexed");
    let dist_with_body = hits_with_body
        .iter()
        .find(|hit| hit.entry.node_id == helper.id)
        .map(|hit| hit.distance)
        .expect("helper indexed");

    assert!(dist_with_body < dist_no_body);
    assert_eq!(hits_with_body[0].entry.node_id, helper.id);
}

#[test]
fn repo_root_without_embed_bodies_does_not_scan_source() {
    let dir = tempfile::tempdir().unwrap();
    let rel = "src/net.rs";
    let abs = dir.path().join(rel);
    std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
    std::fs::write(&abs, "fn cryptic_b() {\n    let port = ntohs(raw);\n}\n").unwrap();

    let mut backend = MemoryBackend::new();
    let helper = Node::new(NodeType::Function, "cryptic_b")
        .with_file_path(rel)
        .with_location(1, 3);
    backend.insert_node(helper).unwrap();

    let embedder = crate::semantic_embedder::SignHashEmbedder::new(128);
    let no_root = build_index(&backend, &embedder, SemanticBuildOptions::fresh(128, None))
        .unwrap()
        .0;
    let with_root = build_index(
        &backend,
        &embedder,
        SemanticBuildOptions {
            dimensions: 128,
            graph_digest: None,
            incremental: false,
            existing: None,
            model_path: None,
            tokenizer_path: None,
            repo_root: Some(dir.path().to_path_buf()),
            embed_bodies: false,
            diffuse: None,
            scope: SemanticIndexScope::Functions,
        },
    )
    .unwrap()
    .0;
    assert_eq!(
        no_root.binary_embeddings, with_root.binary_embeddings,
        "repo_root without embed_bodies must not change vectors"
    );
}

#[test]
fn toggling_embed_bodies_invalidates_incremental_reuse() {
    let mut backend = MemoryBackend::new();
    backend
        .insert_node(Node::new(NodeType::Function, "authenticate").with_code_hash("h1"))
        .unwrap();

    let embedder = crate::semantic_embedder::SignHashEmbedder::new(64);
    let (index, stats) =
        build_index(&backend, &embedder, SemanticBuildOptions::fresh(64, None)).unwrap();
    assert_eq!(stats.embedded, 1);
    assert_eq!(index.model_id, SIGN_HASH_MODEL_ID);

    let (index_bodies, stats_bodies) = build_index(
        &backend,
        &embedder,
        SemanticBuildOptions {
            incremental: true,
            existing: Some(index),
            embed_bodies: true,
            ..SemanticBuildOptions::fresh(64, None)
        },
    )
    .unwrap();
    assert_eq!(stats_bodies.reused, 0);
    assert_eq!(stats_bodies.embedded, 1);
    assert_eq!(
        index_bodies.model_id,
        persist_semantic_model_id(SIGN_HASH_MODEL_ID, true)
    );

    let (_, stats_again) = build_index(
        &backend,
        &embedder,
        SemanticBuildOptions {
            incremental: true,
            existing: Some(index_bodies),
            embed_bodies: true,
            ..SemanticBuildOptions::fresh(64, None)
        },
    )
    .unwrap();
    assert_eq!(stats_again.reused, 1);
    assert_eq!(stats_again.embedded, 0);
}

#[test]
fn hamming_top_k_covers_all_rows_when_k_large() {
    let dims = 8;
    let rows = 5usize;
    let mut bits = Vec::new();
    for i in 0..rows {
        bits.push(i as u8);
    }
    let index = SemanticIndex {
        schema_version: SEMANTIC_INDEX_SCHEMA_VERSION,
        model_id: SIGN_HASH_MODEL_ID.into(),
        dimensions: dims,
        graph_digest: None,
        model_path: None,
        tokenizer_path: None,
        entries: (0..rows)
            .map(|i| SemanticEntry {
                node_id: Uuid::new_v4(),
                name: format!("f{i}"),
                qualified_name: None,
                file_path: None,
                code_hash: None,
                node_type: None,
                kind: None,
                semantic_tags: None,
            })
            .collect(),
        binary_embeddings: bits,
    };
    let hits = hamming_top_k(&index, &[0u8], rows + 10);
    let rows_seen: HashSet<_> = hits.iter().map(|(r, _)| *r).collect();
    assert_eq!(rows_seen.len(), rows);
}

#[test]
fn hash_embed_batch_preserves_per_text_vectors() {
    let emb = crate::semantic_embedder::SignHashEmbedder::new(32);
    let texts = ["checkout cart", "publish event", "process order"];
    let refs: Vec<&str> = texts.to_vec();
    let batch = emb.embed_batch(&refs).unwrap();
    for (text, row) in texts.iter().zip(batch) {
        assert_eq!(row, emb.embed(text).unwrap());
    }
}

#[test]
fn embed_batch_preserves_order_under_parallelism() {
    let emb = crate::semantic_embedder::SignHashEmbedder::new(64);
    let texts: Vec<String> = (0..32)
        .map(|i| format!("symbol{i} unique{i} token"))
        .collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let batch = emb.embed_batch(&refs).unwrap();
    assert_eq!(batch.len(), texts.len());
    for (text, row) in texts.iter().zip(&batch) {
        assert_eq!(row, &emb.embed(text).unwrap());
    }
}

#[test]
fn diffuse_index_embeds_call_neighbors() {
    use rgctl_graph::schema::{Edge, EdgeType};
    let mut backend = MemoryBackend::new();
    let caller = Node::new(NodeType::Function, "caller").with_signature("fn caller()");
    let callee = Node::new(NodeType::Function, "callee").with_signature("fn callee()");
    let caller_id = caller.id;
    let callee_id = callee.id;
    backend.insert_node(caller).unwrap();
    backend.insert_node(callee).unwrap();
    backend
        .insert_edge(Edge::new(caller_id, callee_id, EdgeType::Calls))
        .unwrap();

    let embedder = crate::semantic_embedder::SignHashEmbedder::new(64);
    let (index, stats) = build_index(
        &backend,
        &embedder,
        SemanticBuildOptions {
            diffuse: Some(crate::semantic_diffuse::DiffuseConfig {
                alpha: 0.25,
                iterations: 1,
                mode: crate::semantic_diffuse::DiffuseNeighborMode::Callees,
            }),
            ..SemanticBuildOptions::fresh(64, None)
        },
    )
    .unwrap();
    assert_eq!(stats.embedded, 2);
    assert_eq!(index.len(), 2);
    assert!(index.entries.iter().any(|entry| entry.name == "caller"));
    assert!(index.entries.iter().any(|entry| entry.name == "callee"));
}

#[test]
fn framework_tagged_nodes_rank_natural_language_queries() {
    use crate::semantic_fusion::{SemanticFusionConfig, query_index_with_fusion};
    use crate::semantic_vocab::VocabAccumulateEmbedder;

    let mut backend = MemoryBackend::new();
    // Keep QNs disjoint so name tokens do not leak across roles
    // (e.g. `OrderController.fetch_by_id` would pollute "controllers").
    let controller = Node::new(NodeType::Class, "OrderController")
        .with_qualified_name("com.example.web.OrderController")
        .with_property(
            "semantic_tags".into(),
            "controller controllers rest api spring".into(),
        )
        .with_property("framework_tags".into(), "role:controller".into());
    let endpoint = Node::new(NodeType::Function, "fetch_by_id")
        .with_qualified_name("com.example.api.fetch_by_id")
        .with_property(
            "semantic_tags".into(),
            "endpoint endpoints route routes http rest api handler spring".into(),
        )
        .with_property("framework_tags".into(), "role:endpoint".into());
    let reflection = Node::new(NodeType::Class, "DynamicLoader")
        .with_qualified_name("com.example.reflect.DynamicLoader")
        .with_property(
            "semantic_tags".into(),
            "reflection reflect dynamic introspection invoke jvm".into(),
        )
        .with_property("framework_tags".into(), "role:reflection".into());
    let unrelated = Node::new(NodeType::Function, "calculate_tax")
        .with_qualified_name("com.example.tax.calculate_tax")
        .with_signature("fn calculate_tax(amount: f64) -> f64");
    let ctrl_id = controller.id;
    let ep_id = endpoint.id;
    let refl_id = reflection.id;
    backend.insert_node(controller).unwrap();
    backend.insert_node(endpoint).unwrap();
    backend.insert_node(reflection).unwrap();
    backend.insert_node(unrelated).unwrap();

    let dims = 64;
    let embedder = VocabAccumulateEmbedder::new(dims).unwrap();
    let (index, _stats) =
        build_index(&backend, &embedder, SemanticBuildOptions::fresh(dims, None)).unwrap();
    assert!(
        index.len() >= 3,
        "tagged classes + endpoint should be indexed, got {}",
        index.len()
    );

    let fusion = SemanticFusionConfig {
        enabled: true,
        keyword_and: false,
        w_semantic: 0.5,
        w_name: 0.3,
        w_sketch: 0.2,
        w_blast: 0.0,
        w_centrality: 0.0,
        ..Default::default()
    };
    let reload = OnnxReloadOptions::default();

    let hits = query_index_with_fusion(
        &index,
        "hey give me all my end points",
        4,
        &reload,
        &fusion,
        None,
        Some(&backend),
        None,
    )
    .unwrap();
    assert_eq!(hits[0].entry.node_id, ep_id, "endpoints → fetch_by_id");

    let hits = query_index_with_fusion(
        &index,
        "give me all my controllers",
        4,
        &reload,
        &fusion,
        None,
        Some(&backend),
        None,
    )
    .unwrap();
    assert_eq!(
        hits[0].entry.node_id, ctrl_id,
        "controllers → OrderController"
    );

    let hits = query_index_with_fusion(
        &index,
        "give me all my reflection classes",
        4,
        &reload,
        &fusion,
        None,
        Some(&backend),
        None,
    )
    .unwrap();
    assert_eq!(hits[0].entry.node_id, refl_id, "reflection → DynamicLoader");
}
