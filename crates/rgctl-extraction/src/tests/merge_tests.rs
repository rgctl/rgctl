use super::*;
use crate::parked_relations::save_parked_relations;
use rgctl_graph::schema::Node;

#[test]
fn merge_preserves_callable_evidence_and_never_falls_back_to_another_overload() {
    let int = Node::new(NodeType::Function, "quote")
        .with_qualified_name("Library.quote")
        .with_identity_discriminator("(int)");
    let string = Node::new(NodeType::Function, "quote")
        .with_qualified_name("Library.quote")
        .with_identity_discriminator("(string)");
    let index = CrossRepoExportIndex::build(
        &[int.clone(), string.clone()],
        &HashMap::from([(int.id, 1), (string.id, 1)]),
        &["caller".into(), "library".into()],
    );
    let mut record = ParkedRelationRecord {
        binding: rgctl_plugin_api::DeferredBinding::Hints,
        from_node_id: Uuid::new_v4(),
        from_qualified_name: "caller".into(),
        from_file: "main.cs".into(),
        to_name: "quote".into(),
        to_qualified_hint: None,
        to_type_hint: None,
        import_module_hint: None,
        relation_type: rgctl_plugin_api::RelationType::Calls,
        call_site_line: 1,
        stub_node_id: None,
    };
    for hint in ["Library.quote\u{1f}(int)", "Library.quote\u{1f}args:(int)"] {
        record.to_qualified_hint = Some(hint.into());
        assert!(
            matches!(index.resolve_parked(&record, 0), ResolveOutcome::Resolved(id) if id == int.id)
        );
    }
    record.to_qualified_hint = Some("Library.quote\u{1f}(bool)".into());
    assert!(matches!(
        index.resolve_parked(&record, 0),
        ResolveOutcome::Unresolved
    ));

    let other_int = Node::new(NodeType::Function, "quote")
        .with_qualified_name("Library.quote")
        .with_identity_discriminator("(int)");
    let owners = HashMap::from([(int.id, 1), (other_int.id, 2)]);
    let index = CrossRepoExportIndex::build(
        &[int, other_int],
        &owners,
        &["caller".into(), "library".into(), "other".into()],
    );
    record.to_qualified_hint = Some("Library.quote\u{1f}args:(int)".into());
    assert!(matches!(
        index.resolve_parked(&record, 0),
        ResolveOutcome::Ambiguous
    ));
}

#[test]
fn normalize_acme_billing_user() {
    assert_eq!(
        normalize_module_path_segments("@acme/billing/user"),
        vec!["acme", "billing", "user"]
    );
}

#[test]
fn normalize_billing_src_user_ts() {
    assert_eq!(
        normalize_module_path_segments("billing/src/user.ts"),
        vec!["billing", "user"]
    );
}

#[test]
fn normalize_java_package() {
    assert_eq!(
        normalize_module_path_segments("com.acme.billing.UserService"),
        vec!["com", "acme", "billing", "userservice"]
    );
}

#[test]
fn normalize_strips_index_and_relative() {
    assert_eq!(
        normalize_module_path_segments("./src/lib/foo/index.ts"),
        vec!["foo"]
    );
}

#[test]
fn trailing_overlap_prefers_billing() {
    let hint = normalize_module_path_segments("@acme/billing/user");
    let billing = normalize_module_path_segments("billing/src/user.ts");
    let auth = normalize_module_path_segments("auth/src/user.ts");
    assert!(trailing_suffix_overlap(&hint, &billing) > trailing_suffix_overlap(&hint, &auth));
    assert_eq!(trailing_suffix_overlap(&hint, &billing), 2);
    assert_eq!(trailing_suffix_overlap(&hint, &auth), 1);
}

#[test]
fn merge_three_repos_tier2_and_ambiguous() {
    let tmp = tempfile::tempdir().unwrap();
    // Repo directory names must participate in module-path suffix scoring
    // (`billing/src/user.ts` → ["billing","user"] vs `@acme/billing/user`).
    let gateway = tmp.path().join("gateway");
    let billing = tmp.path().join("billing");
    let auth = tmp.path().join("auth");
    for p in [&gateway, &billing, &auth] {
        std::fs::create_dir_all(p.join(".rgctl")).unwrap();
    }

    // --- billing ---
    let mut billing_be = MemoryBackend::new();
    let billing_file = Node::new(NodeType::File, "src/user.ts").with_file_path("src/user.ts");
    let billing_us = Node::new(NodeType::Class, "UserService")
        .with_file_path("src/user.ts")
        .with_qualified_name("UserService");
    let billing_charge = Node::new(NodeType::Function, "charge")
        .with_file_path("src/user.ts")
        .with_qualified_name("UserService.charge");
    let billing_fmt = Node::new(NodeType::Function, "formatCurrency")
        .with_file_path("src/user.ts")
        .with_qualified_name("formatCurrency");
    billing_be
        .insert_nodes_batch(vec![billing_file, billing_us, billing_charge, billing_fmt])
        .unwrap();
    write_columnar_from_backend(&billing_be, &billing.join(".rgctl").join(SNAPSHOT_FILE)).unwrap();

    // --- auth ---
    let mut auth_be = MemoryBackend::new();
    let auth_file = Node::new(NodeType::File, "src/user.ts").with_file_path("src/user.ts");
    let auth_us = Node::new(NodeType::Class, "UserService")
        .with_file_path("src/user.ts")
        .with_qualified_name("UserService");
    let auth_authn = Node::new(NodeType::Function, "authenticate")
        .with_file_path("src/user.ts")
        .with_qualified_name("UserService.authenticate");
    let auth_fmt = Node::new(NodeType::Function, "formatCurrency")
        .with_file_path("src/user.ts")
        .with_qualified_name("formatCurrency");
    auth_be
        .insert_nodes_batch(vec![auth_file, auth_us, auth_authn, auth_fmt])
        .unwrap();
    write_columnar_from_backend(&auth_be, &auth.join(".rgctl").join(SNAPSHOT_FILE)).unwrap();

    // --- gateway with stub + parked ---
    let mut gw_be = MemoryBackend::new();
    let gw_file = Node::new(NodeType::File, "src/checkout.ts").with_file_path("src/checkout.ts");
    let checkout = Node::new(NodeType::Function, "checkout")
        .with_file_path("src/checkout.ts")
        .with_qualified_name("checkout");
    let stub = Node::new(NodeType::Class, "UserService")
        .with_file_path("<external>")
        .with_qualified_name("UserService")
        .with_property("is_external_stub".into(), "true".into());
    let external_file = Node::new(NodeType::File, "<external>").with_file_path("<external>");
    let from_id_orig = checkout.id;
    let stub_id = stub.id;
    let ext_file_id = external_file.id;
    gw_be
        .insert_nodes_batch(vec![gw_file, checkout, stub, external_file])
        .unwrap();
    // Include realistic `<external> -> stub` Contains and `stub -> <external>` DefinedIn
    // edges exactly as GraphBuilder::ensure_external_stub emits during discover.
    gw_be
        .insert_edges_batch(vec![
            Edge::new(from_id_orig, stub_id, EdgeType::Uses),
            Edge::new(ext_file_id, stub_id, EdgeType::Contains),
            Edge::new(stub_id, ext_file_id, EdgeType::DefinedIn),
        ])
        .unwrap();
    write_columnar_from_backend(&gw_be, &gateway.join(".rgctl").join(SNAPSHOT_FILE)).unwrap();

    let parked = vec![
        ParkedRelationRecord {
            binding: rgctl_plugin_api::DeferredBinding::Hints,
            from_node_id: from_id_orig,
            from_qualified_name: "checkout".into(),
            from_file: "src/checkout.ts".into(),
            to_name: "UserService".into(),
            to_qualified_hint: None,
            to_type_hint: Some("UserService".into()),
            import_module_hint: Some("@acme/billing/user".into()),
            relation_type: RelationType::Uses,
            call_site_line: 10,
            stub_node_id: Some(stub_id),
        },
        ParkedRelationRecord {
            binding: rgctl_plugin_api::DeferredBinding::Hints,
            from_node_id: from_id_orig,
            from_qualified_name: "checkout".into(),
            from_file: "src/checkout.ts".into(),
            to_name: "UserService.charge".into(),
            to_qualified_hint: None,
            to_type_hint: Some("UserService".into()),
            import_module_hint: Some("@acme/billing/user".into()),
            relation_type: RelationType::Calls,
            call_site_line: 11,
            stub_node_id: None,
        },
        ParkedRelationRecord {
            binding: rgctl_plugin_api::DeferredBinding::Hints,
            from_node_id: from_id_orig,
            from_qualified_name: "checkout".into(),
            from_file: "src/checkout.ts".into(),
            to_name: "formatCurrency".into(),
            to_qualified_hint: None,
            to_type_hint: None,
            import_module_hint: None,
            relation_type: RelationType::Calls,
            call_site_line: 12,
            stub_node_id: None,
        },
    ];
    save_parked_relations(&gateway.join(".rgctl").join(PARKED_RELATIONS_FILE), &parked).unwrap();

    let out = tmp.path().join("merged");
    let report = merge_repositories(&[gateway, billing, auth], &out).unwrap();
    assert_eq!(report.repos_merged, 3);
    assert_eq!(
        report.ambiguous_skipped, 1,
        "formatCurrency must be skipped"
    );
    assert!(
        report.cross_repo_edges_resolved >= 1,
        "expected Tier-2 UserService/charge resolve, got {report:?}"
    );
    assert!(
        report.stubs_rewired >= 1,
        "expected stub rewire, got {report:?}"
    );

    let merged = MmappedGraphSnapshot::open(&out.join(".rgctl").join(SNAPSHOT_FILE))
        .unwrap()
        .hydrate_backend()
        .unwrap();
    let nodes = merged.all_nodes().unwrap();
    let edges = merged.all_edges().unwrap();

    // Stub pruned.
    assert!(
        !nodes.iter().any(|n| {
            n.properties.get("is_external_stub").map(String::as_str) == Some("true")
                && n.name.as_str() == "UserService"
        }),
        "external UserService stub should be pruned"
    );

    let from_id = nodes
        .iter()
        .find(|n| {
            n.name.as_str() == "checkout"
                && n.file_path
                    .as_deref()
                    .is_some_and(|p| p.starts_with("gateway/"))
        })
        .map(|n| n.id)
        .expect("namespaced checkout node");

    // Cross-repo edge to billing UserService (namespaced file).
    let user_services: Vec<_> = nodes
        .iter()
        .filter(|n| n.name.as_str() == "UserService")
        .map(|n| {
            (
                n.id,
                n.file_path.as_deref().unwrap_or("").to_string(),
                n.properties.get("repo_name").cloned(),
                n.node_type,
            )
        })
        .collect();
    let billing_us_id = user_services
        .iter()
        .find(|(_, fp, repo, _)| fp.starts_with("billing/") || repo.as_deref() == Some("billing"))
        .map(|(id, _, _, _)| *id)
        .unwrap_or_else(|| {
            panic!("billing UserService; found UserService nodes: {user_services:?}")
        });
    // Verify cross-repo edge to billing UserService AND preserved `cross_repo == "true"` property.
    let matching_edges: Vec<_> = edges
        .iter()
        .filter(|e| e.from == from_id && e.to == billing_us_id)
        .collect();
    assert_eq!(
        matching_edges.len(),
        1,
        "expected exactly 1 deduplicated edge checkout→billing UserService; got {matching_edges:?}"
    );
    assert_eq!(
        matching_edges[0]
            .properties
            .get("cross_repo")
            .map(String::as_str),
        Some("true"),
        "expected cross_repo=true property on merged edge"
    );

    // Must not link to auth UserService for the parked Uses/Calls with billing hint.
    let auth_us_id = nodes
        .iter()
        .find(|n| {
            n.name.as_str() == "UserService"
                && n.file_path
                    .as_deref()
                    .is_some_and(|p| p.starts_with("auth/"))
        })
        .map(|n| n.id);
    if let Some(auth_id) = auth_us_id {
        assert!(
            !edges.iter().any(|e| e.from == from_id && e.to == auth_id),
            "must not resolve to auth UserService"
        );
    }
}

#[test]
fn end_to_end_graph_builder_java_and_rust_imports_park_and_merge() {
    use crate::GraphBuilder;
    use rgctl_graph::write_columnar_from_nodes_edges;
    use rgctl_plugin_api::{Relation, SourceLocation, Symbol, SymbolType};
    use serde_json::json;

    let tmp = tempfile::tempdir().unwrap();
    let gateway = tmp.path().join("gateway");
    let billing = tmp.path().join("billing");
    let auth = tmp.path().join("auth");
    for p in [&gateway, &billing, &auth] {
        std::fs::create_dir_all(p.join(".rgctl")).unwrap();
    }

    let loc = |file: &str, line: usize| SourceLocation {
        file: file.to_string(),
        start_line: line,
        end_line: line + 5,
        start_column: 0,
        end_column: 0,
    };

    // 1. Build `billing` via GraphBuilder (`src/main/java/com/acme/billing/UserService.java`)
    let b_file = "src/main/java/com/acme/billing/UserService.java";
    let mut billing_gb = GraphBuilder::new();
    let b_fid = billing_gb.ensure_file_node(Path::new(b_file));
    billing_gb.add_symbol(
        &Symbol {
            name: "UserService".into(),
            symbol_type: SymbolType::Class,
            qualified_name: Some("com.acme.billing.UserService".into()),
            location: loc(b_file, 1),
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: json!({}),
            ..Default::default()
        },
        b_fid,
    );
    let (b_nodes, b_edges) = billing_gb.into_graph();
    write_columnar_from_nodes_edges(
        b_nodes,
        b_edges,
        &billing.join(".rgctl").join(SNAPSHOT_FILE),
    )
    .unwrap();

    // 2. Build `auth` via GraphBuilder (`src/main/java/com/acme/auth/UserService.java`)
    let a_file = "src/main/java/com/acme/auth/UserService.java";
    let mut auth_gb = GraphBuilder::new();
    let a_fid = auth_gb.ensure_file_node(Path::new(a_file));
    auth_gb.add_symbol(
        &Symbol {
            name: "UserService".into(),
            symbol_type: SymbolType::Class,
            qualified_name: Some("com.acme.auth.UserService".into()),
            location: loc(a_file, 1),
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: json!({}),
            ..Default::default()
        },
        a_fid,
    );
    let (a_nodes, a_edges) = auth_gb.into_graph();
    write_columnar_from_nodes_edges(a_nodes, a_edges, &auth.join(".rgctl").join(SNAPSHOT_FILE))
        .unwrap();

    // 3. Build `gateway` via GraphBuilder with a real Java-style `import com.acme.billing.UserService;`
    //    and an unresolved `Injects` relation (`CheckoutController -> UserService`).
    let gw_file = "src/main/java/com/acme/gateway/CheckoutController.java";
    let mut gw_gb = GraphBuilder::new();
    let gw_fid = gw_gb.ensure_file_node(Path::new(gw_file));
    gw_gb.add_symbol(
        &Symbol {
            name: "import com.acme.billing.UserService;".into(),
            symbol_type: SymbolType::Import,
            qualified_name: None,
            location: loc(gw_file, 1),
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: json!({}),
            ..Default::default()
        },
        gw_fid,
    );
    gw_gb.add_symbol(
        &Symbol {
            name: "CheckoutController".into(),
            symbol_type: SymbolType::Class,
            qualified_name: Some("com.acme.gateway.CheckoutController".into()),
            location: loc(gw_file, 5),
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: json!({}),
            ..Default::default()
        },
        gw_fid,
    );
    gw_gb.build_resolution_indexes();
    gw_gb
        .add_relation(&Relation {
            from: "com.acme.gateway.CheckoutController".into(),
            to: "UserService".into(),
            relation_type: RelationType::Injects,
            location: loc(gw_file, 8),
            metadata: json!({}),
            to_qualified_hint: None,
            to_type_hint: Some("UserService".into()),
            ..Default::default()
        })
        .unwrap();

    let parked = gw_gb.take_parked_relations();
    assert_eq!(parked.len(), 1, "expected 1 parked Injects relation");
    assert_eq!(
        parked[0].import_module_hint.as_deref(),
        Some("com.acme.billing.UserService"),
        "Java import statement must strip `import ` and `;` to bind UserService"
    );
    assert!(
        parked[0].stub_node_id.is_some(),
        "Injects creates an <external> stub that must be recorded on ParkedRelationRecord"
    );

    let (gw_nodes, gw_edges) = gw_gb.into_graph();
    write_columnar_from_nodes_edges(
        gw_nodes,
        gw_edges,
        &gateway.join(".rgctl").join(SNAPSHOT_FILE),
    )
    .unwrap();
    save_parked_relations(&gateway.join(".rgctl").join(PARKED_RELATIONS_FILE), &parked).unwrap();

    let out = tmp.path().join("merged-java");
    let report = merge_repositories(&[gateway, billing, auth], &out).unwrap();
    assert_eq!(report.cross_repo_edges_resolved, 1);
    assert_eq!(report.stubs_rewired, 1);
    assert_eq!(report.ambiguous_skipped, 0);
}
