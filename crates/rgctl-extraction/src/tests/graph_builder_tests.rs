use super::*;
use rgctl_plugin_api::{ConfigValueType, SourceLocation, SymbolType};

#[test]
fn derive_symbol_visibility_precedence() {
    use rgctl_plugin_api::SymbolVisibility as SV;
    let mut s = sample_symbol();
    // 1. Plugin-typed wins.
    s.visibility = SV::Private;
    assert_eq!(derive_symbol_visibility(&s), SV::Private);
    s.visibility = SV::Unknown;
    // 2. Metadata `visibility` marker (Java plugins).
    s.metadata = serde_json::json!({"visibility": "public"});
    assert_eq!(derive_symbol_visibility(&s), SV::Public);
    s.metadata = serde_json::Value::Null;
    // 3. Modifier tokens (declaration order; first visibility token wins).
    s.modifiers = vec!["async".to_string(), "pub".to_string()];
    assert_eq!(derive_symbol_visibility(&s), SV::Public);
    s.modifiers = vec!["pub(crate)".to_string()];
    assert_eq!(derive_symbol_visibility(&s), SV::Internal);
    s.modifiers = vec!["private".to_string()];
    assert_eq!(derive_symbol_visibility(&s), SV::Private);
    s.modifiers = vec!["static".to_string(), "final".to_string()];
    assert_eq!(
        derive_symbol_visibility(&s),
        SV::Unknown,
        "non-visibility tokens"
    );
    // 4a. Go uppercase-initial exports.
    s.modifiers = vec![];
    s.name = "CorrectnessRoot".to_string();
    s.language = Some(std::borrow::Cow::Borrowed("go"));
    assert_eq!(derive_symbol_visibility(&s), SV::Public);
    s.name = "correctnessRoot".to_string();
    assert_eq!(derive_symbol_visibility(&s), SV::Unknown);
    // 4b. Elixir def/defp kind metadata.
    s.language = Some(std::borrow::Cow::Borrowed("elixir"));
    s.name = "handle_call".to_string();
    s.metadata = serde_json::json!({"kind": "def"});
    assert_eq!(derive_symbol_visibility(&s), SV::Public);
    s.metadata = serde_json::json!({"kind": "defp"});
    assert_eq!(derive_symbol_visibility(&s), SV::Private);
}

fn sample_symbol() -> Symbol {
    Symbol {
        name: "main".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: None,
        location: SourceLocation {
            file: "src/main.rs".to_string(),
            start_line: 1,
            end_line: 3,
            start_column: 0,
            end_column: 1,
        },
        signature: Some("fn main()".to_string()),
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({}),
        ..Default::default()
    }
}

#[test]
fn java_overloaded_callers_and_literal_targets_are_independent() {
    let registry = std::sync::Arc::new(rgctl_languages::default_registry());
    let extractor = crate::Extractor::new(registry);
    let source = br#"package demo;
class Library {
 static int intHelper() { return 1; }
 static int stringHelper() { return 2; }
 static int quote(int value) { return intHelper(); }
 static int quote(String value) { return stringHelper(); }
 static int runInt() { return quote(7); }
 static int runString() { return quote("hello"); }
}"#;
    let extraction = extractor
        .extract_file_with_source(Path::new("Library.java"), source.to_vec())
        .unwrap();
    let mut builder = GraphBuilder::new();
    extractor
        .populate_graph(&[extraction], &mut builder)
        .unwrap();
    let (nodes, edges) = builder.into_graph();
    let find = |name: &str, identity: Option<&str>| {
        nodes
            .iter()
            .find(|n| {
                n.name == name && identity.is_none_or(|i| n.identity_discriminator() == Some(i))
            })
            .unwrap()
            .id
    };
    let calls = |from, to| {
        edges
            .iter()
            .any(|e| e.from == from && e.to == to && e.edge_type == EdgeType::Calls)
    };
    let int = find("quote", Some("(int)"));
    let string = find("quote", Some("(String)"));
    assert!(calls(int, find("intHelper", None)));
    assert!(calls(string, find("stringHelper", None)));
    assert!(!calls(int, find("stringHelper", None)));
    assert!(calls(find("runInt", None), int));
    assert!(!calls(find("runInt", None), string));
    assert!(calls(find("runString", None), string));
}

#[test]
fn java_overloads_survive_snapshots_body_changes_line_shifts_and_removal() {
    use crate::Extractor;
    use rgctl_graph::{
        SnapshotNodeStore, stable_key_from_node, stable_key_from_row,
        write_columnar_from_nodes_edges,
    };
    let registry = std::sync::Arc::new(rgctl_languages::default_registry());
    let extractor = Extractor::new(registry);
    let baseline = include_bytes!(
        "../../../../tests/fixtures/tier1_identity_dependencies/java/dependencies/library/baseline/demo/Library.java"
    );
    let candidate = include_bytes!(
        "../../../../tests/fixtures/tier1_identity_dependencies/java/dependencies/library/candidate/demo/Library.java"
    );
    let build = |source: &[u8]| {
        let extraction = extractor
            .extract_file_with_source(Path::new("Library.java"), source.to_vec())
            .unwrap();
        let mut builder = GraphBuilder::new();
        extractor
            .populate_graph(&[extraction], &mut builder)
            .unwrap();
        let (nodes, edges) = builder.into_graph();
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("graph.snapshot.bin");
        write_columnar_from_nodes_edges(nodes.clone(), edges, &path).unwrap();
        let store = SnapshotNodeStore::open(&path).unwrap();
        let col = store.columnar().unwrap();
        for index in 0..col.node_count() {
            let node = col.materialize_node_at(index).unwrap();
            assert_eq!(
                stable_key_from_row(col, index).unwrap(),
                stable_key_from_node(&node)
            );
        }
        nodes
            .into_iter()
            .filter(|node| node.name == "quote")
            .map(|node| {
                let restored = store.get_node(node.id).unwrap().unwrap();
                assert_eq!(
                    restored.identity_discriminator(),
                    node.identity_discriminator()
                );
                (
                    node.identity_discriminator().unwrap().to_owned(),
                    (node.id, node.code_hash.clone()),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = build(baseline);
    let after = build(candidate);
    assert_eq!(before.len(), 2);
    assert_eq!(after.len(), 2);
    assert_ne!(before["(int)"].0, before["(String)"].0);
    assert_eq!(before["(int)"], after["(int)"]);
    assert_eq!(before["(String)"].0, after["(String)"].0);
    assert_ne!(before["(String)"].1, after["(String)"].1);
    let shifted = format!("\n\n{}", std::str::from_utf8(baseline).unwrap());
    assert_eq!(before, build(shifted.as_bytes()));
    let removed = std::str::from_utf8(baseline).unwrap().replace(
        "    public static int quote(String value) {\n        return value.length();\n    }\n",
        "",
    );
    let remaining = build(removed.as_bytes());
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining["(int)"], before["(int)"]);
}

#[test]
fn java_annotated_with_resolves_package_qualified_annotation() {
    let mut builder = GraphBuilder::new();
    let marker_file = builder.ensure_file_node(Path::new("Marker.java"));
    let foo_file = builder.ensure_file_node(Path::new("Foo.java"));

    let annotation = Symbol {
        name: "Marker".to_string(),
        symbol_type: SymbolType::Annotation,
        qualified_name: Some("demo.Marker".to_string()),
        location: SourceLocation {
            file: "Marker.java".to_string(),
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec!["public".into()],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    let method = Symbol {
        name: "bar".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("demo.Foo.bar".to_string()),
        location: SourceLocation {
            file: "Foo.java".to_string(),
            start_line: 3,
            end_line: 4,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec!["public".into()],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    builder.add_symbol(&annotation, marker_file);
    builder.add_symbol(&method, foo_file);
    builder
        .add_relation(&Relation {
            from: "demo.Foo.bar".to_string(),
            to: "Marker".to_string(),
            relation_type: RelationType::AnnotatedWith,
            location: SourceLocation {
                file: "Foo.java".to_string(),
                start_line: 3,
                end_line: 3,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: None,
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();

    assert!(
        builder
            .edges
            .iter()
            .any(|e| e.edge_type == EdgeType::AnnotatedWith),
        "AnnotatedWith edge must resolve Marker via dotted QN suffix index"
    );
}

#[test]
fn instantiates_unresolved_type_creates_stub_and_edge() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("C.java"));
    let method = Symbol {
        name: "m".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("C.m".to_string()),
        location: SourceLocation {
            file: "C.java".to_string(),
            start_line: 2,
            end_line: 3,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    builder.add_symbol(&method, file_id);
    builder
        .add_relation(&Relation {
            from: "C.m".to_string(),
            to: "String".to_string(),
            relation_type: RelationType::Instantiates,
            location: SourceLocation {
                file: "C.java".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: Some("java.lang.String".to_string()),
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();

    let stub = builder
        .nodes()
        .iter()
        .find(|n| {
            n.name == "String"
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        })
        .expect("String stub");
    assert_eq!(stub.node_type, NodeType::Class);
    assert!(
        builder
            .edges
            .iter()
            .any(|e| { e.edge_type == EdgeType::Instantiates && e.to == stub.id })
    );
}

#[test]
fn extends_unresolved_superclass_creates_stub_and_edge() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("App.java"));
    let class = Symbol {
        name: "App".to_string(),
        symbol_type: SymbolType::Class,
        qualified_name: Some("com.example.App".to_string()),
        location: SourceLocation {
            file: "App.java".to_string(),
            start_line: 1,
            end_line: 5,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    builder.add_symbol(&class, file_id);
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "com.example.App".to_string(),
            to: "RuntimeException".to_string(),
            relation_type: RelationType::Extends,
            location: SourceLocation {
                file: "App.java".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: None,
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();

    let stub = builder
        .nodes()
        .iter()
        .find(|n| {
            n.name == "RuntimeException"
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        })
        .expect("RuntimeException stub");
    assert_eq!(stub.node_type, NodeType::Class);
    assert!(
        builder
            .edges
            .iter()
            .any(|e| e.edge_type == EdgeType::Extends && e.to == stub.id)
    );
}

#[test]
fn implements_unresolved_interface_creates_stub_and_edge() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("Svc.java"));
    let class = Symbol {
        name: "Svc".to_string(),
        symbol_type: SymbolType::Class,
        qualified_name: Some("com.example.Svc".to_string()),
        location: SourceLocation {
            file: "Svc.java".to_string(),
            start_line: 1,
            end_line: 5,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    builder.add_symbol(&class, file_id);
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "com.example.Svc".to_string(),
            to: "UserDetailsService".to_string(),
            relation_type: RelationType::Implements,
            location: SourceLocation {
                file: "Svc.java".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: Some(
                "org.springframework.security.core.userdetails.UserDetailsService".to_string(),
            ),
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();

    let stub = builder
        .nodes()
        .iter()
        .find(|n| {
            n.name == "UserDetailsService"
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        })
        .expect("UserDetailsService stub");
    assert_eq!(stub.node_type, NodeType::Interface);
    assert!(
        builder
            .edges
            .iter()
            .any(|e| e.edge_type == EdgeType::Implements && e.to == stub.id)
    );
}

#[test]
fn permits_unresolved_type_creates_stub_and_edge() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("Shape.java"));
    let class = Symbol {
        name: "Shape".to_string(),
        symbol_type: SymbolType::Class,
        qualified_name: Some("com.example.Shape".to_string()),
        location: SourceLocation {
            file: "Shape.java".to_string(),
            start_line: 1,
            end_line: 5,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    builder.add_symbol(&class, file_id);
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "com.example.Shape".to_string(),
            to: "Circle".to_string(),
            relation_type: RelationType::Permits,
            location: SourceLocation {
                file: "Shape.java".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: None,
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();

    let stub = builder
        .nodes()
        .iter()
        .find(|n| {
            n.name == "Circle"
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        })
        .expect("Circle stub");
    assert!(
        builder
            .edges
            .iter()
            .any(|e| e.edge_type == EdgeType::Permits && e.to == stub.id)
    );
}

#[test]
fn depends_on_unresolved_module_creates_module_stub() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("module-info.java"));
    let module = Symbol {
        name: "M".to_string(),
        symbol_type: SymbolType::Module,
        qualified_name: Some("M".to_string()),
        location: SourceLocation {
            file: "module-info.java".to_string(),
            start_line: 1,
            end_line: 4,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    builder.add_symbol(&module, file_id);
    builder
        .add_relation(&Relation {
            from: "M".to_string(),
            to: "java.base".to_string(),
            relation_type: RelationType::DependsOn,
            location: SourceLocation {
                file: "module-info.java".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: Some("java.base".to_string()),
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();

    let stub = builder
        .nodes()
        .iter()
        .find(|n| {
            n.qualified_name.as_deref() == Some("java.base")
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        })
        .expect("java.base stub");
    assert_eq!(stub.node_type, NodeType::Module);
    assert!(
        builder
            .edges
            .iter()
            .any(|e| { e.edge_type == EdgeType::DependsOn && e.to == stub.id })
    );
}

#[test]
fn annotated_with_unresolved_annotation_creates_stub() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("C.java"));
    let method = Symbol {
        name: "m".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("C.m".to_string()),
        location: SourceLocation {
            file: "C.java".to_string(),
            start_line: 2,
            end_line: 3,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    builder.add_symbol(&method, file_id);
    builder
        .add_relation(&Relation {
            from: "C.m".to_string(),
            to: "NonNull".to_string(),
            relation_type: RelationType::AnnotatedWith,
            location: SourceLocation {
                file: "C.java".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: None,
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();

    let stub = builder
        .nodes()
        .iter()
        .find(|n| n.name == "NonNull" && n.node_type == NodeType::Annotation)
        .expect("NonNull stub");
    assert_eq!(
        stub.properties.get("is_external_stub").map(String::as_str),
        Some("true")
    );
    assert!(
        builder
            .edges
            .iter()
            .any(|e| { e.edge_type == EdgeType::AnnotatedWith && e.to == stub.id })
    );
}

#[test]
fn c_header_and_source_disambiguate_to_dot_c() {
    let mut builder = GraphBuilder::new();
    let header = builder.ensure_file_node(Path::new("cart_service.h"));
    let source = builder.ensure_file_node(Path::new("cart_service.c"));
    let proto = Symbol {
        name: "cart_add_item".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("cart_service::cart_add_item".to_string()),
        location: SourceLocation {
            file: "cart_service.h".to_string(),
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "c" }),
        ..Default::default()
    };
    let defn = Symbol {
        location: SourceLocation {
            file: "cart_service.c".to_string(),
            start_line: 1,
            end_line: 5,
            start_column: 0,
            end_column: 1,
        },
        ..proto.clone()
    };
    builder.add_symbol(&proto, header);
    builder.add_symbol(&defn, source);
    builder.build_resolution_indexes();

    let rel = Relation {
        from: "cart_service::cart_add_item".to_string(),
        to: "cart_add_item".to_string(),
        relation_type: RelationType::Calls,
        location: SourceLocation {
            file: "cart_service.c".to_string(),
            start_line: 2,
            end_line: 2,
            start_column: 0,
            end_column: 1,
        },
        metadata: serde_json::json!({ "language": "c" }),
        to_qualified_hint: None,
        to_type_hint: None,
        ..Default::default()
    };
    let before = builder.edge_count();
    builder.add_relation(&rel).unwrap();
    assert_eq!(builder.edge_count(), before + 1);
}

#[test]
fn cpp_cross_namespace_call_resolves_with_qualified_hint() {
    let mut builder = GraphBuilder::new();
    let checkout_file = builder.ensure_file_node(Path::new("order_service.cpp"));
    let repo_file = builder.ensure_file_node(Path::new("order_repository.cpp"));
    let checkout = Symbol {
        name: "checkout".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("ecommerce::services::checkout".to_string()),
        location: SourceLocation {
            file: "order_service.cpp".to_string(),
            start_line: 2,
            end_line: 6,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "cpp" }),
        ..Default::default()
    };
    let order_create = Symbol {
        name: "order_create".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("ecommerce::repositories::order_create".to_string()),
        location: SourceLocation {
            file: "order_repository.cpp".to_string(),
            start_line: 2,
            end_line: 4,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "cpp" }),
        ..Default::default()
    };
    builder.add_symbol(&checkout, checkout_file);
    builder.add_symbol(&order_create, repo_file);
    builder.build_resolution_indexes();

    let rel = Relation {
        from: "ecommerce::services::checkout".to_string(),
        to: "repositories::order_create".to_string(),
        relation_type: RelationType::Calls,
        location: SourceLocation {
            file: "order_service.cpp".to_string(),
            start_line: 4,
            end_line: 4,
            start_column: 0,
            end_column: 1,
        },
        metadata: serde_json::json!({ "language": "cpp" }),
        to_qualified_hint: Some("ecommerce::repositories::order_create".to_string()),
        to_type_hint: None,
        ..Default::default()
    };
    let before = builder.edge_count();
    builder.add_relation(&rel).unwrap();
    assert_eq!(
        builder.edge_count(),
        before + 1,
        "expected CALLS edge for cross-namespace C++ hint"
    );
}

/// End to end through the `rgctl discover` path: `GraphBuilder::with_spill` must
/// carry `call_site_line` into the snapshot (via the spill pad, P3 — no edge
/// properties), matching the in-memory builder line for line and digest for digest.
#[test]
fn spilling_builder_preserves_call_site_line_like_in_memory() {
    use rgctl_graph::{SnapshotNodeStore, write_columnar_from_nodes_edges};

    let func = |name: &str, line: usize| Symbol {
        name: name.to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some(format!("app::{name}")),
        location: SourceLocation {
            file: "app.cpp".to_string(),
            start_line: line,
            end_line: line + 2,
            start_column: 0,
            end_column: 1,
        },
        metadata: serde_json::json!({ "language": "cpp" }),
        ..Default::default()
    };
    let call = |from: &str, to: &str, line: usize| Relation {
        from: format!("app::{from}"),
        to: to.to_string(),
        relation_type: RelationType::Calls,
        location: SourceLocation {
            file: "app.cpp".to_string(),
            start_line: line,
            end_line: line,
            start_column: 0,
            end_column: 1,
        },
        metadata: serde_json::json!({ "language": "cpp" }),
        to_qualified_hint: Some(format!("app::{to}")),
        ..Default::default()
    };
    // Two calls main -> helper (duplicate edge, different lines) and one call
    // whose line exceeds the v5 u16 pad column.
    let relations = [
        call("main", "helper", 256),
        call("main", "helper", 10),
        call("main", "helper", 50),
        call("main", "big", 70_000),
    ];
    let populate = |builder: &mut GraphBuilder| {
        let file = builder.ensure_file_node(Path::new("app.cpp"));
        for (name, line) in [("main", 1), ("helper", 100), ("big", 200)] {
            builder.add_symbol(&func(name, line), file);
        }
        builder.build_resolution_indexes();
        for rel in &relations {
            builder.add_relation(rel).unwrap();
        }
    };

    let dir = tempfile::TempDir::new().unwrap();
    let mut spilling = GraphBuilder::with_spill(dir.path().join("spill")).unwrap();
    populate(&mut spilling);
    let spill_path = dir.path().join("spill.bin");
    let spill_digest =
        rgctl_graph::write_columnar_from_spill(spilling.finish_spill().unwrap(), &spill_path)
            .unwrap();

    let mut in_memory = GraphBuilder::new();
    populate(&mut in_memory);
    let (nodes, edges) = in_memory.into_graph();
    let mem_path = dir.path().join("mem.bin");
    let mem_digest = write_columnar_from_nodes_edges(nodes, edges, &mem_path).unwrap();

    let calls = |path: &Path| {
        let prepared = SnapshotNodeStore::open(path).unwrap().prepared().unwrap();
        let name = |id: Uuid| {
            prepared
                .nodes
                .iter()
                .find(|n| n.id == id)
                .map(|n| n.name.to_string())
                .unwrap()
        };
        let mut out: Vec<_> = prepared
            .edges
            .iter()
            .filter(|e| e.edge_type == EdgeType::Calls)
            .map(|e| {
                (
                    name(e.from),
                    name(e.to),
                    e.get_property("call_site_line").map(str::to_string),
                )
            })
            .collect();
        out.sort();
        out
    };
    let expected = vec![
        (
            "main".to_string(),
            "big".to_string(),
            Some("65535".to_string()),
        ),
        // Duplicate edge: earliest call site wins (numeric, not LE byte order).
        (
            "main".to_string(),
            "helper".to_string(),
            Some("10".to_string()),
        ),
    ];
    assert_eq!(calls(&spill_path), expected, "spilled discover path");
    assert_eq!(calls(&mem_path), expected, "in-memory path");
    assert_eq!(
        spill_digest, mem_digest,
        "spill and in-memory digests agree"
    );
}

fn auth_register_symbol() -> Symbol {
    Symbol {
        name: "register".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("AuthService.register".to_string()),
        location: SourceLocation {
            file: "AuthService.java".to_string(),
            start_line: 1,
            end_line: 10,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    }
}

fn auth_loc(line: usize) -> SourceLocation {
    SourceLocation {
        file: "AuthService.java".to_string(),
        start_line: line,
        end_line: line,
        start_column: 0,
        end_column: 1,
    }
}

/// Issue #125: field References must not invent Class stubs that bare Calls can bind.
#[test]
fn references_to_field_does_not_create_class_stub() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("AuthService.java"));
    builder.add_symbol(&auth_register_symbol(), file_id);
    builder.build_resolution_indexes();
    let before_nodes = builder.node_count();
    builder
        .add_relation(&Relation {
            from: "AuthService.register".to_string(),
            to: "email".to_string(),
            relation_type: RelationType::References,
            location: auth_loc(2),
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: Some("User.email".to_string()),
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        builder.node_count(),
        before_nodes,
        "unresolved field References must not invent nodes"
    );
    assert!(
        !builder.nodes().iter().any(|n| {
            n.name == "email"
                && n.node_type == NodeType::Class
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        }),
        "no Class stub named email"
    );
}

/// Issue #125: bare Calls never bind Class stubs, regardless of relation order.
#[test]
fn calls_never_bind_class_stub_regardless_of_order() {
    let references = Relation {
        from: "AuthService.register".to_string(),
        to: "email".to_string(),
        relation_type: RelationType::References,
        location: auth_loc(2),
        metadata: serde_json::json!({ "language": "java" }),
        to_qualified_hint: Some("User.email".to_string()),
        to_type_hint: None,
        ..Default::default()
    };
    let calls = Relation {
        from: "AuthService.register".to_string(),
        to: "email".to_string(),
        relation_type: RelationType::Calls,
        location: auth_loc(3),
        metadata: serde_json::json!({ "language": "java" }),
        to_qualified_hint: None,
        to_type_hint: None,
        ..Default::default()
    };

    for order_refs_first in [true, false] {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("AuthService.java"));
        builder.add_symbol(&auth_register_symbol(), file_id);
        // Plant a Class stub via Instantiates (still allowlisted) to prove Calls rejects it.
        builder
            .add_relation(&Relation {
                from: "AuthService.register".to_string(),
                to: "email".to_string(),
                relation_type: RelationType::Instantiates,
                location: auth_loc(1),
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: Some("User.email".to_string()),
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();
        let stub_id = builder
            .nodes()
            .iter()
            .find(|n| {
                n.name == "email"
                    && n.node_type == NodeType::Class
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            })
            .map(|n| n.id)
            .expect("Class stub via Instantiates");
        builder.build_resolution_indexes();
        if order_refs_first {
            builder.add_relation(&references).unwrap();
            builder.add_relation(&calls).unwrap();
        } else {
            builder.add_relation(&calls).unwrap();
            builder.add_relation(&references).unwrap();
        }
        assert!(
            !builder
                .edges
                .iter()
                .any(|e| e.edge_type == EdgeType::Calls && e.to == stub_id),
            "Calls must not target Class stub (refs_first={order_refs_first})"
        );
    }
}

#[test]
fn calls_to_existing_function_suffix_still_commits() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("AuthService.java"));
    builder.add_symbol(&auth_register_symbol(), file_id);
    let callee = Symbol {
        name: "encode".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("PasswordEncoder.encode".to_string()),
        location: SourceLocation {
            file: "PasswordEncoder.java".to_string(),
            start_line: 1,
            end_line: 3,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    let enc_file = builder.ensure_file_node(Path::new("PasswordEncoder.java"));
    builder.add_symbol(&callee, enc_file);
    builder.build_resolution_indexes();
    let before = builder.edge_count();
    builder
        .add_relation(&Relation {
            from: "AuthService.register".to_string(),
            to: "encode".to_string(),
            relation_type: RelationType::Calls,
            location: auth_loc(5),
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: None,
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(builder.edge_count(), before + 1);
    assert!(builder.edges.iter().any(|e| e.edge_type == EdgeType::Calls));
}

#[test]
fn same_file_lambdas_with_different_qn_keep_distinct_ids() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("AuthService.java"));
    let login_lambda = Symbol {
        name: "$lambda$0".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("AuthService.login.$lambda$0".to_string()),
        location: SourceLocation {
            file: "AuthService.java".to_string(),
            start_line: 63,
            end_line: 63,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java", "is_lambda": true }),
        ..Default::default()
    };
    let current_lambda = Symbol {
        name: "$lambda$0".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("AuthService.currentUser.$lambda$0".to_string()),
        location: SourceLocation {
            file: "AuthService.java".to_string(),
            start_line: 77,
            end_line: 77,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java", "is_lambda": true }),
        ..Default::default()
    };
    let id_a = builder.add_symbol(&login_lambda, file_id);
    let id_b = builder.add_symbol(&current_lambda, file_id);
    assert_ne!(id_a, id_b);
    let qns: Vec<_> = builder
        .nodes()
        .iter()
        .filter(|n| n.name == "$lambda$0")
        .filter_map(|n| n.qualified_name.as_deref())
        .collect();
    assert!(qns.contains(&"AuthService.login.$lambda$0"));
    assert!(qns.contains(&"AuthService.currentUser.$lambda$0"));
}

#[test]
fn external_stub_dedupes_by_qualified_name() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("C.java"));
    let method = Symbol {
        name: "m".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("C.m".to_string()),
        location: SourceLocation {
            file: "C.java".to_string(),
            start_line: 2,
            end_line: 5,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    builder.add_symbol(&method, file_id);
    for _ in 0..2 {
        builder
            .add_relation(&Relation {
                from: "C.m".to_string(),
                to: "String".to_string(),
                relation_type: RelationType::Instantiates,
                location: SourceLocation {
                    file: "C.java".to_string(),
                    start_line: 3,
                    end_line: 3,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: Some("java.lang.String".to_string()),
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();
    }
    let stubs: Vec<_> = builder
        .nodes()
        .iter()
        .filter(|n| {
            n.qualified_name.as_deref() == Some("java.lang.String")
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        })
        .collect();
    assert_eq!(stubs.len(), 1, "expected one stub for java.lang.String");
}

#[test]
fn references_file_target_resolves_to_file_node() {
    let mut builder = GraphBuilder::new();
    let guide_id = builder.ensure_file_node(Path::new("docs/guide.md"));
    let adr_id = builder.ensure_file_node(Path::new("docs/adr.md"));
    let heading = Symbol {
        name: "Checkout Flow".to_string(),
        symbol_type: SymbolType::Module,
        qualified_name: Some("docs/guide.md#checkout-flow".to_string()),
        location: SourceLocation {
            file: "docs/guide.md".to_string(),
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "kind": "heading" }),
        ..Default::default()
    };
    builder.add_symbol(&heading, guide_id);
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "docs/guide.md#checkout-flow".to_string(),
            to: "docs/adr.md".to_string(),
            relation_type: RelationType::References,
            location: SourceLocation {
                file: "docs/guide.md".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "kind": "markdown_link" }),
            to_qualified_hint: Some("docs/adr.md".to_string()),
            to_type_hint: Some("file".to_string()),
            ..Default::default()
        })
        .unwrap();

    let heading_id = builder
        .nodes()
        .iter()
        .find(|n| n.qualified_name.as_deref() == Some("docs/guide.md#checkout-flow"))
        .expect("heading node")
        .id;
    assert!(builder.edges.iter().any(|e| {
        e.edge_type == EdgeType::References && e.from == heading_id && e.to == adr_id
    }));
    assert!(
        !builder.nodes().iter().any(|n| {
            n.node_type == NodeType::Class
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
                && n.name.contains("adr")
        }),
        "file target must not create Class stub"
    );
}

#[test]
fn references_from_document_path_resolves_to_file_node() {
    let mut builder = GraphBuilder::new();
    let guide_id = builder.ensure_file_node(Path::new("docs/guide.md"));
    let adr_id = builder.ensure_file_node(Path::new("docs/adr.md"));
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "docs/guide.md".to_string(),
            to: "docs/adr.md".to_string(),
            relation_type: RelationType::References,
            location: SourceLocation {
                file: "docs/guide.md".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "kind": "markdown_link" }),
            to_qualified_hint: Some("docs/adr.md".to_string()),
            to_type_hint: Some("file".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert!(
        builder.edges.iter().any(|e| {
            e.edge_type == EdgeType::References && e.from == guide_id && e.to == adr_id
        })
    );
}

#[test]
fn references_missing_file_target_skips_edge_and_stub() {
    let mut builder = GraphBuilder::new();
    let guide_id = builder.ensure_file_node(Path::new("docs/guide.md"));
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "docs/guide.md".to_string(),
            to: "docs/missing.md".to_string(),
            relation_type: RelationType::References,
            location: SourceLocation {
                file: "docs/guide.md".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "kind": "markdown_link" }),
            to_qualified_hint: Some("docs/missing.md".to_string()),
            to_type_hint: Some("file".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert!(
        !builder
            .edges
            .iter()
            .any(|e| e.edge_type == EdgeType::References),
        "missing file href must not create an edge"
    );
    assert_eq!(builder.node_count(), 1, "only guide file node");
    assert!(
        !builder
            .nodes()
            .iter()
            .any(|n| n.properties.get("is_external_stub").map(String::as_str) == Some("true")),
        "missing file href must not stub"
    );
    let _ = guide_id;
}

#[test]
fn references_file_target_resolves_with_absolute_discover_paths() {
    let mut builder = GraphBuilder::new();
    let guide_abs = "/tmp/fixture/./docs/guide.md";
    let java_abs = "/tmp/fixture/src/CheckoutService.java";
    let guide_id = builder.ensure_file_node(Path::new(guide_abs));
    let java_id = builder.ensure_file_node(Path::new(java_abs));
    let checkout = Symbol {
        name: "Checkout Flow".to_string(),
        symbol_type: SymbolType::Module,
        qualified_name: Some(format!("{guide_abs}#checkout-flow")),
        location: SourceLocation {
            file: guide_abs.to_string(),
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "kind": "heading", "level": 1 }),
        ..Default::default()
    };
    let checkout_id = builder.add_symbol(&checkout, guide_id);
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: format!("{guide_abs}#checkout-flow"),
            to: "src/CheckoutService.java".to_string(),
            relation_type: RelationType::References,
            location: SourceLocation {
                file: guide_abs.to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "kind": "markdown_link" }),
            to_qualified_hint: Some("src/CheckoutService.java".to_string()),
            to_type_hint: Some("file".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert!(
        builder.edges.iter().any(|e| {
            e.edge_type == EdgeType::References && e.from == checkout_id && e.to == java_id
        }),
        "relative file href must resolve against absolute discover paths"
    );
}

#[test]
fn references_unresolved_type_name_does_not_stub_class() {
    // #125: bare field-like References (no type hint / type metadata) must not stub.
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("Demo.java"));
    let method = Symbol {
        name: "run".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("Demo.run".to_string()),
        location: SourceLocation {
            file: "Demo.java".to_string(),
            start_line: 2,
            end_line: 4,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    builder.add_symbol(&method, file_id);
    builder.build_resolution_indexes();
    let before = builder.node_count();
    builder
        .add_relation(&Relation {
            from: "Demo.run".to_string(),
            to: "ArrayList".to_string(),
            relation_type: RelationType::References,
            location: SourceLocation {
                file: "Demo.java".to_string(),
                start_line: 3,
                end_line: 3,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: None,
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(builder.node_count(), before);
    assert!(
        !builder.nodes().iter().any(|n| {
            n.name == "ArrayList"
                && n.node_type == NodeType::Class
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        }),
        "bare References must not invent Class stubs"
    );
}

#[test]
fn references_throws_still_stubs_external_exception() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("Demo.java"));
    builder.add_symbol(
        &Symbol {
            name: "run".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("Demo.run".to_string()),
            location: SourceLocation {
                file: "Demo.java".to_string(),
                start_line: 2,
                end_line: 4,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        },
        file_id,
    );
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "Demo.run".to_string(),
            to: "IOException".to_string(),
            relation_type: RelationType::References,
            location: SourceLocation {
                file: "Demo.java".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java", "throws": true }),
            to_qualified_hint: Some("java.io.IOException".to_string()),
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();
    assert!(
        builder.nodes().iter().any(|n| {
            n.qualified_name.as_deref() == Some("java.io.IOException")
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        }),
        "throws References must still create external stubs"
    );
    assert!(
        !builder.symbols_by_suffix.contains_key("IOException"),
        "external stubs must not enter symbols_by_suffix"
    );
}

#[test]
fn references_puppetresource_hint_still_stubs() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("site.pp"));
    builder.add_symbol(
        &Symbol {
            name: "main".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("main".to_string()),
            location: SourceLocation {
                file: "site.pp".to_string(),
                start_line: 1,
                end_line: 5,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "puppet" }),
            ..Default::default()
        },
        file_id,
    );
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "main".to_string(),
            to: "nginx".to_string(),
            relation_type: RelationType::References,
            location: SourceLocation {
                file: "site.pp".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "puppet" }),
            to_qualified_hint: Some("Package[nginx]".to_string()),
            to_type_hint: Some("puppetresource".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert!(
        builder.nodes().iter().any(|n| {
            n.node_type == NodeType::PuppetResource
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        }),
        "PuppetResource References must still stub"
    );
}

#[test]
fn external_stubs_with_distinct_qualified_hints_do_not_coalesce() {
    let mut builder = GraphBuilder::new();
    let a = builder.ensure_file_node(Path::new("FileA.java"));
    let b = builder.ensure_file_node(Path::new("FileB.java"));
    builder.add_symbol(&function_symbol("FileA.java", "a", "FileA.a"), a);
    builder.add_symbol(&function_symbol("FileB.java", "b", "FileB.b"), b);
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "FileA.a".to_string(),
            to: "Builder".to_string(),
            relation_type: RelationType::Instantiates,
            location: SourceLocation {
                file: "FileA.java".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: Some("com.foo.Builder".to_string()),
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();
    builder
        .add_relation(&Relation {
            from: "FileB.b".to_string(),
            to: "Builder".to_string(),
            relation_type: RelationType::Instantiates,
            location: SourceLocation {
                file: "FileB.java".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: Some("org.bar.Builder".to_string()),
            to_type_hint: None,
            ..Default::default()
        })
        .unwrap();
    let stubs: Vec<_> = builder
        .nodes()
        .iter()
        .filter(|n| {
            n.name == "Builder"
                && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
        })
        .map(|n| n.qualified_name.clone())
        .collect();
    assert_eq!(
        stubs.len(),
        2,
        "expected distinct external Builders, got {stubs:?}"
    );
    assert!(
        stubs
            .iter()
            .any(|q| q.as_deref() == Some("com.foo.Builder"))
    );
    assert!(
        stubs
            .iter()
            .any(|q| q.as_deref() == Some("org.bar.Builder"))
    );
}

#[test]
fn add_symbol_with_body_sets_token_bloom() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("src/main.rs"));
    let symbol = sample_symbol();
    builder.add_symbol_with_body(&symbol, file_id, Some("let port = ntohs(raw);"));
    let node = builder
        .nodes()
        .iter()
        .find(|n| n.name == symbol.name)
        .unwrap();
    let bloom = node.token_bloom.expect("token bloom");
    assert!(rgctl_graph::keyword_in_bloom("ntohs", &bloom));
}

#[test]
fn test_add_symbol_creates_file_and_symbol_nodes() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("src/main.rs"));
    builder.add_symbol(&sample_symbol(), file_id);

    assert_eq!(builder.node_count(), 2);
    assert_eq!(builder.edge_count(), 2);
}

#[test]
fn test_add_symbol_materializes_fields() {
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    let file_id = builder.ensure_file_node(Path::new("OrderDTO.java"));
    let mut symbol = sample_symbol();
    symbol.name = "OrderDTO".to_string();
    symbol.symbol_type = SymbolType::Class;
    symbol.location.file = "OrderDTO.java".to_string();
    symbol.fields = vec![rgctl_plugin_api::Field {
        source_span: None,
        name: "status".to_string(),
        field_type: Some("String".to_string()),
        visibility: Some("private".to_string()),
    }];
    builder.add_symbol(&symbol, file_id);

    let field = builder
        .nodes()
        .iter()
        .find(|n| n.name == "status" && n.node_type == NodeType::Variable)
        .expect("field variable node");
    assert_eq!(
        field.properties.get("member_of").map(String::as_str),
        Some("OrderDTO")
    );
    assert_eq!(
        field.properties.get("field_type").map(String::as_str),
        Some("String")
    );
    let owner = builder
        .nodes()
        .iter()
        .find(|n| n.name == "OrderDTO")
        .unwrap();
    assert!(
        builder.edges.iter().any(|e| {
            e.from == owner.id && e.to == field.id && e.edge_type == EdgeType::Contains
        })
    );
}

#[test]
fn materialized_field_does_not_drop_same_named_method() {
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    let file_id = builder.ensure_file_node(Path::new("Mod.java"));
    let mut class_sym = sample_symbol();
    class_sym.name = "Mod".to_string();
    class_sym.symbol_type = SymbolType::Class;
    class_sym.qualified_name = Some("Mod".to_string());
    class_sym.location.file = "Mod.java".to_string();
    class_sym.fields = vec![rgctl_plugin_api::Field {
        name: "status".to_string(),
        field_type: Some("int".to_string()),
        visibility: Some("public".to_string()),
        source_span: None,
    }];
    builder.add_symbol(&class_sym, file_id);

    let mut method = sample_symbol();
    method.name = "status".to_string();
    method.symbol_type = SymbolType::Method;
    method.qualified_name = Some("Mod.status".to_string());
    method.location.file = "Mod.java".to_string();
    builder.add_symbol(&method, file_id);

    assert!(
        builder
            .nodes()
            .iter()
            .any(|n| n.node_type == NodeType::Variable && n.name == "status"),
        "field variable"
    );
    assert!(
        builder
            .nodes()
            .iter()
            .any(|n| n.node_type == NodeType::Function && n.name == "status"),
        "same-named method must survive field materialization"
    );
}

#[test]
fn same_qualified_name_overloads_both_survive() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("Service.java"));
    let mut int_serve = sample_symbol();
    int_serve.name = "serve".to_string();
    int_serve.symbol_type = SymbolType::Function;
    int_serve.qualified_name = Some("svc.Service.serve".to_string());
    int_serve.location.file = "Service.java".to_string();
    int_serve.signature = Some("int serve(int x)".to_string());
    int_serve.parameters = vec![rgctl_plugin_api::Parameter {
        name: "x".to_string(),
        param_type: Some("int".to_string()),
        default_value: None,
    }];
    let mut str_serve = int_serve.clone();
    str_serve.signature = Some("String serve(String s)".to_string());
    str_serve.parameters = vec![rgctl_plugin_api::Parameter {
        name: "s".to_string(),
        param_type: Some("String".to_string()),
        default_value: None,
    }];
    builder.add_symbol(&int_serve, file_id);
    builder.add_symbol(&str_serve, file_id);
    builder.add_symbol(&str_serve, file_id);

    let serves: Vec<_> = builder
        .nodes()
        .iter()
        .filter(|n| n.node_type == NodeType::Function && n.name == "serve")
        .collect();
    assert_eq!(serves.len(), 2, "overload was dropped");
    let qns: Vec<_> = serves
        .iter()
        .map(|n| n.qualified_name.as_deref().unwrap_or(""))
        .collect();
    assert!(qns.contains(&"svc.Service.serve"), "{qns:?}");
    assert!(qns.iter().any(|qn| qn.contains("String")), "{qns:?}");
}

#[test]
fn overloaded_methods_attribute_outbound_calls_by_line_span() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("Service.java"));
    let loc = |s: usize, e: usize| SourceLocation {
        file: "Service.java".to_string(),
        start_line: s,
        end_line: e,
        start_column: 0,
        end_column: 0,
    };

    let mut helper_int = sample_symbol();
    helper_int.name = "helperInt".to_string();
    helper_int.symbol_type = SymbolType::Function;
    helper_int.qualified_name = Some("svc.Service.helperInt".to_string());
    helper_int.location = loc(2, 2);

    let mut helper_str = helper_int.clone();
    helper_str.name = "helperStr".to_string();
    helper_str.qualified_name = Some("svc.Service.helperStr".to_string());
    helper_str.location = loc(3, 3);

    let mut int_serve = helper_int.clone();
    int_serve.name = "serve".to_string();
    int_serve.qualified_name = Some("svc.Service.serve".to_string());
    int_serve.location = loc(5, 7);
    int_serve.signature = Some("int serve(int x)".to_string());
    int_serve.parameters = vec![rgctl_plugin_api::Parameter {
        name: "x".to_string(),
        param_type: Some("int".to_string()),
        default_value: None,
    }];

    let mut str_serve = int_serve.clone();
    str_serve.location = loc(9, 11);
    str_serve.signature = Some("int serve(String s)".to_string());
    str_serve.parameters = vec![rgctl_plugin_api::Parameter {
        name: "s".to_string(),
        param_type: Some("String".to_string()),
        default_value: None,
    }];

    let id_helper_int = builder.add_symbol(&helper_int, file_id);
    let id_helper_str = builder.add_symbol(&helper_str, file_id);
    let id_int_serve = builder.add_symbol(&int_serve, file_id);
    let id_str_serve = builder.add_symbol(&str_serve, file_id);
    builder.build_resolution_indexes();

    builder
        .add_relation(&Relation {
            from: "svc.Service.serve".to_string(),
            to: "svc.Service.helperInt".to_string(),
            relation_type: RelationType::Calls,
            location: loc(6, 6),
            ..Default::default()
        })
        .unwrap();
    builder
        .add_relation(&Relation {
            from: "svc.Service.serve".to_string(),
            to: "svc.Service.helperStr".to_string(),
            relation_type: RelationType::Calls,
            location: loc(10, 10),
            ..Default::default()
        })
        .unwrap();

    let int_callees: Vec<Uuid> = builder
        .edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Calls && e.from == id_int_serve)
        .map(|e| e.to)
        .collect();
    let str_callees: Vec<Uuid> = builder
        .edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Calls && e.from == id_str_serve)
        .map(|e| e.to)
        .collect();
    assert_eq!(int_callees, vec![id_helper_int]);
    assert_eq!(str_callees, vec![id_helper_str]);
}

#[test]
fn standalone_field_and_method_coexist_in_both_orders_and_calls_resolve() {
    for field_first in [true, false] {
        let mut builder = GraphBuilder::new();
        let src = b"// Mod.java\nclass Mod { int status; int status() { return 1; } int caller() { return status(); } }\n";
        let file_id = builder.ensure_file_node_with_source(Path::new("Mod.java"), Some(src));
        let file_node = builder
            .nodes()
            .iter()
            .find(|n| n.node_type == NodeType::File)
            .unwrap();
        assert_eq!(file_node.start_byte, Some(0));
        assert_eq!(file_node.end_byte, Some(src.len() as u32));

        let mut field_sym = sample_symbol();
        field_sym.name = "status".to_string();
        field_sym.symbol_type = SymbolType::Variable;
        field_sym.qualified_name = Some("pkg.Mod.status".to_string());
        field_sym.location.file = "Mod.java".to_string();

        let mut method_sym = sample_symbol();
        method_sym.name = "status".to_string();
        method_sym.symbol_type = SymbolType::Method;
        method_sym.qualified_name = Some("pkg.Mod.status".to_string());
        method_sym.location.file = "Mod.java".to_string();

        let mut caller_sym = sample_symbol();
        caller_sym.name = "caller".to_string();
        caller_sym.symbol_type = SymbolType::Method;
        caller_sym.qualified_name = Some("pkg.Mod.caller".to_string());
        caller_sym.location.file = "Mod.java".to_string();

        let (field_id, method_id) = if field_first {
            let f = builder.add_symbol(&field_sym, file_id);
            let m = builder.add_symbol(&method_sym, file_id);
            (f, m)
        } else {
            let m = builder.add_symbol(&method_sym, file_id);
            let f = builder.add_symbol(&field_sym, file_id);
            (f, m)
        };
        let caller_id = builder.add_symbol(&caller_sym, file_id);
        assert_ne!(field_id, method_id, "field_first={field_first}");

        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "pkg.Mod.caller".to_string(),
                to: "status".to_string(),
                relation_type: RelationType::Calls,
                location: SourceLocation {
                    file: "Mod.java".to_string(),
                    start_line: 2,
                    end_line: 2,
                    start_column: 0,
                    end_column: 0,
                },
                metadata: serde_json::json!({}),
                to_qualified_hint: Some("pkg.Mod.status".to_string()),
                to_type_hint: Some("Mod".to_string()),
                ..Default::default()
            })
            .unwrap();

        assert!(
            builder.edges.iter().any(|e| {
                e.edge_type == EdgeType::Calls && e.from == caller_id && e.to == method_id
            }),
            "Calls must resolve to method even when same-named field exists (field_first={field_first})"
        );
    }
}

#[test]
fn unresolved_markdown_anchor_link_uses_portable_url_not_host_temp_path() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("README.md"));
    let mut heading = sample_symbol();
    heading.name = "Overview".to_string();
    heading.symbol_type = SymbolType::Module;
    heading.qualified_name = Some("README.md#overview".to_string());
    heading.location.file = "README.md".to_string();
    heading.metadata = serde_json::json!({ "kind": "heading" });
    builder.add_symbol(&heading, file_id);
    builder.build_resolution_indexes();

    builder
        .add_relation(&Relation {
            from: "README.md#overview".to_string(),
            to: "/private/var/folders/xx/tmp.12345/README.md#missing-anchor".to_string(),
            relation_type: RelationType::References,
            location: SourceLocation {
                file: "README.md".to_string(),
                start_line: 3,
                end_line: 3,
                start_column: 0,
                end_column: 0,
            },
            metadata: serde_json::json!({
                "kind": "markdown_link",
                "url": "../README.md#missing-anchor",
            }),
            to_qualified_hint: Some(
                "/private/var/folders/xx/tmp.12345/README.md#missing-anchor".to_string(),
            ),
            to_type_hint: Some("module".to_string()),
            ..Default::default()
        })
        .unwrap();

    let stub = builder
        .nodes()
        .iter()
        .find(|n| n.properties.get("is_external_stub").map(String::as_str) == Some("true"))
        .expect("portable markdown stub");
    assert_eq!(stub.name.as_str(), "../README.md#missing-anchor");
    assert_eq!(
        stub.qualified_name.as_deref(),
        Some("../README.md#missing-anchor")
    );
    assert!(!stub.name.contains("tmp.12345"));
}

#[test]
fn test_add_config_key() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("config.yaml"));
    let key = ConfigKey {
        key_path: "database.host".to_string(),
        value: "localhost".to_string(),
        value_type: ConfigValueType::String,
        location: SourceLocation {
            file: "config.yaml".to_string(),
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 0,
        },
    };

    builder.add_config_key(&key, file_id);
    assert_eq!(builder.node_count(), 2);
}

#[test]
fn test_link_config_usage_env_var() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("src/main.rs"));
    builder.add_symbol(&sample_symbol(), file_id);

    builder.link_config_usage("src/main.rs", 1, "DB_HOST", ConfigUsageKind::EnvVar);

    assert!(builder.node_count() >= 3);
    assert!(
        builder
            .edges
            .iter()
            .any(|e| e.edge_type == EdgeType::UsesConfig)
    );
}

fn function_symbol(file: &str, name: &str, qualified: &str) -> Symbol {
    Symbol {
        name: name.to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some(qualified.to_string()),
        location: SourceLocation {
            file: file.to_string(),
            start_line: 1,
            end_line: 3,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({}),
        ..Default::default()
    }
}

/// Ambiguous FQN must not resolve as a single definitive UUID (#27).
#[test]
fn qe_duplicate_qualified_name_must_not_collapse_index() {
    let mut builder = GraphBuilder::new();
    let a = builder.ensure_file_node(Path::new("a.rs"));
    let b = builder.ensure_file_node(Path::new("b.rs"));
    builder.add_symbol(&function_symbol("a.rs", "transform", "Helper.transform"), a);
    builder.add_symbol(&function_symbol("b.rs", "transform", "Helper.transform"), b);
    builder.build_resolution_indexes();

    let nodes_with_fqn = builder
        .nodes()
        .iter()
        .filter(|n| n.qualified_name.as_deref() == Some("Helper.transform"))
        .count();
    assert_eq!(nodes_with_fqn, 2, "both nodes must survive ingest");

    let suffix_n = builder
        .symbols_by_suffix
        .get("Helper.transform")
        .map(|v| v.len())
        .unwrap_or(0);
    assert!(
        suffix_n >= 2,
        "suffix index should retain both UUIDs (got {suffix_n})"
    );

    let qn_n = builder
        .symbols_by_qualified
        .get("Helper.transform")
        .map(|v| v.len())
        .unwrap_or(0);
    assert!(
        qn_n >= 2,
        "qualified index should retain both UUIDs (got {qn_n})"
    );

    let resolved =
        builder.resolve_symbol_tracked("transform", "caller.rs", Some("Helper.transform"), None);
    assert!(
        resolved.is_none(),
        "QE: duplicate FQN must not resolve to a single UUID via qualified hint \
             (got {resolved:?}); see rgctl-tests/correctness/QE.md"
    );
}

/// Suffix multi-match must not silently pick `.first()` (#27).
#[test]
fn qe_suffix_multimatch_must_not_pick_first_silently() {
    let mut builder = GraphBuilder::new();
    let a = builder.ensure_file_node(Path::new("pkg/a.rs"));
    let b = builder.ensure_file_node(Path::new("pkg/b.rs"));
    builder.add_symbol(&function_symbol("pkg/a.rs", "twin", "alpha::twin"), a);
    builder.add_symbol(&function_symbol("pkg/b.rs", "twin", "beta::twin"), b);
    builder.build_resolution_indexes();

    let candidates = builder
        .symbols_by_suffix
        .get("twin")
        .map(|v| v.len())
        .unwrap_or(0);
    assert!(
        candidates >= 2,
        "expected ≥2 suffix candidates for twin, got {candidates}"
    );

    let resolved = builder.resolve_symbol_tracked("twin", "other.rs", None, None);
    assert!(
        resolved.is_none(),
        "QE: fuzzy suffix multi-match must not return Some(uuid) without signaling ambiguity \
             (got {resolved:?}); see rgctl-tests/correctness/QE.md"
    );
}

#[test]
fn test_c_struct_fields_not_materialized_by_default() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("cart.c"));
    let symbol = Symbol {
        name: "Cart".to_string(),
        symbol_type: SymbolType::Class,
        location: SourceLocation {
            file: "cart.c".to_string(),
            start_line: 1,
            end_line: 5,
            start_column: 0,
            end_column: 0,
        },
        qualified_name: None,
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![rgctl_plugin_api::Field {
            source_span: None,
            name: "total".to_string(),
            field_type: Some("int".to_string()),
            visibility: None,
        }],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({}),
        ..Default::default()
    };
    builder.add_symbol(&symbol, file_id);
    assert!(
        !builder
            .nodes()
            .iter()
            .any(|n| n.name == "total" && n.node_type == NodeType::Variable),
        "default discover must not emit field Variable nodes"
    );
}

#[test]
fn test_field_suffix_not_indexed_for_c_struct_field() {
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    let file_id = builder.ensure_file_node(Path::new("cart.c"));
    let symbol = Symbol {
        name: "Cart".to_string(),
        symbol_type: SymbolType::Class,
        location: SourceLocation {
            file: "cart.c".to_string(),
            start_line: 1,
            end_line: 5,
            start_column: 0,
            end_column: 0,
        },
        qualified_name: None,
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![rgctl_plugin_api::Field {
            source_span: None,
            name: "total".to_string(),
            field_type: Some("int".to_string()),
            visibility: None,
        }],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({}),
        ..Default::default()
    };
    builder.add_symbol(&symbol, file_id);
    builder.build_resolution_indexes();
    let bare = builder.symbols_by_suffix.get("total");
    assert!(
        bare.is_none() || bare.is_some_and(|v| v.is_empty()),
        "bare field suffix must not be indexed for C struct fields"
    );
}

#[test]
fn test_file_lookup_suffix_keys_are_bounded() {
    let mut index = FxHashMap::default();
    let id = Uuid::new_v4();
    let deep = "a/b/c/d/e/f/g/h/i/j/k/l/m.rs";
    register_file_lookup_keys(&mut index, deep, id);

    assert_eq!(index.get(deep), Some(&id));
    assert_eq!(
        index.get("m.rs"),
        Some(&id),
        "shortest suffix should still resolve"
    );
    assert_eq!(
        index.get("l/m.rs"),
        Some(&id),
        "near-tail multi-segment suffix should resolve"
    );
    assert!(
        !index.contains_key("b/c/d/e/f/g/h/i/j/k/l/m.rs"),
        "far-prefix suffix should be skipped when depth exceeds bound"
    );
}

fn type_symbol(file: &str, name: &str, st: SymbolType) -> Symbol {
    Symbol {
        name: name.to_string(),
        symbol_type: st,
        location: SourceLocation {
            file: file.to_string(),
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 1,
        },
        qualified_name: Some(name.to_string()),
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({}),
        ..Default::default()
    }
}

#[test]
fn mro_resolves_inherited_call_and_emits_overrides() {
    let mut builder = GraphBuilder::new();
    let base_file = builder.ensure_file_node(Path::new("base.py"));
    let child_file = builder.ensure_file_node(Path::new("child.py"));
    builder.add_symbol(
        &type_symbol("base.py", "Base", SymbolType::Class),
        base_file,
    );
    builder.add_symbol(&function_symbol("base.py", "run", "Base.run"), base_file);
    builder.add_symbol(
        &type_symbol("child.py", "Child", SymbolType::Class),
        child_file,
    );
    // Child overrides run — should emit Overrides → Base.run
    let child_run =
        builder.add_symbol(&function_symbol("child.py", "run", "Child.run"), child_file);
    let caller = builder.add_symbol(&function_symbol("child.py", "main", "main"), child_file);
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "Child".to_string(),
            to: "Base".to_string(),
            relation_type: RelationType::Extends,
            location: SourceLocation {
                file: "child.py".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "python" }),
            to_qualified_hint: Some("Base".to_string()),
            to_type_hint: Some("class".to_string()),
            ..Default::default()
        })
        .unwrap();
    builder.emit_mro_overrides();
    let (_, edges) = builder.into_graph();
    assert!(
        edges
            .iter()
            .any(|e| { e.edge_type == EdgeType::Overrides && e.from == child_run }),
        "expected Overrides from Child.run, edges={edges:?}"
    );
    let _ = caller;
}

#[test]
fn mro_inherited_call_targets_ancestor_when_child_has_no_method() {
    let mut builder = GraphBuilder::new();
    let base_file = builder.ensure_file_node(Path::new("base.py"));
    let child_file = builder.ensure_file_node(Path::new("child.py"));
    builder.add_symbol(
        &type_symbol("base.py", "Base", SymbolType::Class),
        base_file,
    );
    let base_run = builder.add_symbol(&function_symbol("base.py", "run", "Base.run"), base_file);
    builder.add_symbol(
        &type_symbol("child.py", "Child", SymbolType::Class),
        child_file,
    );
    builder.add_symbol(
        &function_symbol("child.py", "entry", "Child.entry"),
        child_file,
    );
    builder.build_resolution_indexes();
    // Inheritance before Calls (mirrors populate_pass2 ordering).
    builder
        .add_relation(&Relation {
            from: "Child".to_string(),
            to: "Base".to_string(),
            relation_type: RelationType::Extends,
            location: SourceLocation {
                file: "child.py".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "python" }),
            to_qualified_hint: Some("Base".to_string()),
            to_type_hint: Some("class".to_string()),
            ..Default::default()
        })
        .unwrap();
    builder
        .add_relation(&Relation {
            from: "Child.entry".to_string(),
            to: "Child.run".to_string(),
            relation_type: RelationType::Calls,
            location: SourceLocation {
                file: "child.py".to_string(),
                start_line: 5,
                end_line: 5,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "python" }),
            to_qualified_hint: Some("Child.run".to_string()),
            to_type_hint: Some("Child".to_string()),
            ..Default::default()
        })
        .unwrap();
    let (_, edges) = builder.into_graph();
    assert!(
        edges
            .iter()
            .any(|e| { e.edge_type == EdgeType::Calls && e.to == base_run }),
        "inherited Child.run call must resolve to Base.run, edges={edges:?}"
    );
}

#[test]
fn mro_ruby_hash_qn_resolves_via_include() {
    let mut builder = GraphBuilder::new();
    let mod_file = builder.ensure_file_node(Path::new("walkable.rb"));
    let dog_file = builder.ensure_file_node(Path::new("dog.rb"));
    builder.add_symbol(
        &type_symbol("walkable.rb", "Walkable", SymbolType::Module),
        mod_file,
    );
    let bark = builder.add_symbol(
        &Symbol {
            name: "bark".to_string(),
            symbol_type: SymbolType::Method,
            location: SourceLocation {
                file: "walkable.rb".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            qualified_name: Some("Walkable#bark".to_string()),
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({}),
            ..Default::default()
        },
        mod_file,
    );
    builder.add_symbol(&type_symbol("dog.rb", "Dog", SymbolType::Class), dog_file);
    builder.add_symbol(&function_symbol("dog.rb", "speak", "Dog#speak"), dog_file);
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "Dog".to_string(),
            to: "Walkable".to_string(),
            relation_type: RelationType::IncludesClass,
            location: SourceLocation {
                file: "dog.rb".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "ruby" }),
            to_qualified_hint: Some("Walkable".to_string()),
            to_type_hint: Some("module".to_string()),
            ..Default::default()
        })
        .unwrap();
    builder
        .add_relation(&Relation {
            from: "Dog#speak".to_string(),
            to: "Dog#bark".to_string(),
            relation_type: RelationType::Calls,
            location: SourceLocation {
                file: "dog.rb".to_string(),
                start_line: 4,
                end_line: 4,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "ruby" }),
            to_qualified_hint: Some("Dog#bark".to_string()),
            to_type_hint: Some("Dog".to_string()),
            ..Default::default()
        })
        .unwrap();
    let (_, edges) = builder.into_graph();
    assert!(
        edges
            .iter()
            .any(|e| e.edge_type == EdgeType::Calls && e.to == bark),
        "Dog#bark via include must resolve to Walkable#bark, edges={edges:?}"
    );
}

/// Regression for #270: Puppet `include` / `inherits` target a `PuppetClass` node,
/// while non-Puppet inheritance edges in polyglot repos must not bind to `PuppetClass`.
#[test]
fn puppet_include_and_inherits_keep_puppet_class_targets() {
    let mut builder = GraphBuilder::new();
    let file = builder.ensure_file_node(Path::new("site.pp"));
    let base = builder.add_symbol(
        &type_symbol("site.pp", "profile::base", SymbolType::PuppetClass),
        file,
    );
    let web = builder.add_symbol(
        &type_symbol("site.pp", "profile::web", SymbolType::PuppetClass),
        file,
    );
    let role = builder.add_symbol(
        &type_symbol("site.pp", "role::web", SymbolType::PuppetClass),
        file,
    );
    let rb_file = builder.ensure_file_node(Path::new("app.rb"));
    let ruby_child =
        builder.add_symbol(&type_symbol("app.rb", "Child", SymbolType::Class), rb_file);
    builder.build_resolution_indexes();

    let puppet_relation = |from: &str, to: &str, relation_type: RelationType| Relation {
        from: from.to_string(),
        to: to.to_string(),
        relation_type,
        location: SourceLocation {
            file: "site.pp".to_string(),
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 1,
        },
        // PRACTICES P1: n/a — test fixture only.
        metadata: serde_json::json!({ "language": "puppet" }),
        to_qualified_hint: None,
        to_type_hint: Some("puppetclass".to_string()),
        ..Default::default()
    };
    builder
        .add_relation(&puppet_relation(
            "role::web",
            "profile::web",
            RelationType::IncludesClass,
        ))
        .unwrap();
    builder
        .add_relation(&puppet_relation(
            "profile::web",
            "profile::base",
            RelationType::InheritsClass,
        ))
        .unwrap();
    builder
        .add_relation(&Relation {
            from: "Child".to_string(),
            to: "profile::base".to_string(),
            relation_type: RelationType::Extends,
            location: SourceLocation {
                file: "app.rb".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            // PRACTICES P1: n/a — test fixture only.
            metadata: serde_json::json!({ "language": "ruby" }),
            ..Default::default()
        })
        .unwrap();
    builder
        .add_relation(&Relation {
            from: "Child".to_string(),
            to: "profile::web".to_string(),
            relation_type: RelationType::IncludesClass,
            location: SourceLocation {
                file: "app.rb".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            // PRACTICES P1: n/a — test fixture only.
            metadata: serde_json::json!({ "language": "ruby" }),
            ..Default::default()
        })
        .unwrap();

    let (_, edges) = builder.into_graph();
    assert!(
        edges
            .iter()
            .any(|e| e.edge_type == EdgeType::IncludesClass && e.from == role && e.to == web),
        "role::web include must target profile::web PuppetClass, edges={edges:?}"
    );
    assert!(
        edges
            .iter()
            .any(|e| e.edge_type == EdgeType::InheritsClass && e.from == web && e.to == base),
        "profile::web inherits must target profile::base PuppetClass, edges={edges:?}"
    );
    assert!(
        !edges
            .iter()
            .any(|e| e.edge_type == EdgeType::Extends && e.from == ruby_child && e.to == base),
        "non-Puppet Extends must not bind to a PuppetClass node, edges={edges:?}"
    );
    assert!(
        !edges
            .iter()
            .any(|e| e.edge_type == EdgeType::IncludesClass && e.from == ruby_child && e.to == web),
        "non-Puppet IncludesClass must not bind to a PuppetClass node, edges={edges:?}"
    );
}

#[test]
fn exposes_route_preserves_full_route_name_not_brace_segment() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("users.py"));
    let handler = Symbol {
        name: "get_user".to_string(),
        symbol_type: SymbolType::Function,
        qualified_name: Some("get_user".to_string()),
        location: SourceLocation {
            file: "users.py".to_string(),
            start_line: 1,
            end_line: 5,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "python" }),
        ..Default::default()
    };
    builder.add_symbol(&handler, file_id);
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "get_user".to_string(),
            to: "GET /api/users/{id}".to_string(),
            relation_type: RelationType::ExposesRoute,
            location: SourceLocation {
                file: "users.py".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({
                "http_method": "GET",
                "route_path": "/api/users/{id}",
                "framework": "fastapi",
                "rule_id": "fastapi.flask.route_decorator"
            }),
            to_qualified_hint: Some("route::GET /api/users/{id}".to_string()),
            to_type_hint: Some("route".to_string()),
            ..Default::default()
        })
        .unwrap();

    let route = builder
        .nodes()
        .iter()
        .find(|n| n.name == "GET /api/users/{id}")
        .expect("route node must keep full METHOD /path name, not {id}");
    assert_ne!(route.name, "{id}");
    assert!(
        builder
            .edges
            .iter()
            .any(|e| { e.edge_type == EdgeType::ExposesRoute && e.to == route.id }),
        "ExposesRoute edge missing"
    );
}

#[test]
fn injects_links_to_in_repo_class_and_appends_target_vocab() {
    let mut builder = GraphBuilder::new();
    let file_id = builder.ensure_file_node(Path::new("OrderController.java"));
    let controller = Symbol {
        name: "OrderController".to_string(),
        symbol_type: SymbolType::Class,
        qualified_name: Some("OrderController".to_string()),
        location: SourceLocation {
            file: "OrderController.java".to_string(),
            start_line: 1,
            end_line: 20,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    let service = Symbol {
        name: "OrderService".to_string(),
        symbol_type: SymbolType::Class,
        qualified_name: Some("OrderService".to_string()),
        location: SourceLocation {
            file: "OrderController.java".to_string(),
            start_line: 22,
            end_line: 40,
            start_column: 0,
            end_column: 1,
        },
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "java" }),
        ..Default::default()
    };
    builder.add_symbol(&controller, file_id);
    builder.add_symbol(&service, file_id);
    builder.build_resolution_indexes();
    builder
        .add_relation(&Relation {
            from: "OrderController".to_string(),
            to: "OrderService".to_string(),
            relation_type: RelationType::Injects,
            location: SourceLocation {
                file: "OrderController.java".to_string(),
                start_line: 5,
                end_line: 5,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({
                "rule_id": "spring.jakarta.field_di",
                "target_vocab": "dependency injection provider service"
            }),
            to_qualified_hint: None,
            to_type_hint: Some("class".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert!(
        builder
            .edges
            .iter()
            .any(|e| e.edge_type == EdgeType::Injects),
        "Injects edge missing"
    );
    let svc = builder
        .nodes()
        .iter()
        .find(|n| n.name == "OrderService")
        .expect("OrderService");
    assert!(svc.properties.get("is_external_stub").map(String::as_str) != Some("true"));
    let tags = svc
        .properties
        .get("semantic_tags")
        .map(String::as_str)
        .unwrap_or("");
    assert!(
        tags.contains("dependency") && tags.contains("service"),
        "target_vocab should land on in-repo Injects target, got {tags:?}"
    );
}
#[test]
fn materialized_fields_keep_qualified_types_and_byte_spans() {
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    let file = builder.ensure_file_node(Path::new("Order.java"));
    let mut symbol = sample_symbol();
    symbol.name = "Order".into();
    symbol.symbol_type = SymbolType::Class;
    symbol.fields = vec![rgctl_plugin_api::Field {
        source_span: None,
        name: "status".into(),
        field_type: Some("Status".into()),
        visibility: None,
    }];
    symbol.fields[0].source_span = Some(rgctl_plugin_api::FieldSourceSpan {
        start_byte: 100,
        end_byte: 120,
        name_rel_offset: Some(4),
        name_token_len: Some(6),
        name_span_overflow: None,
        start_line: 10,
        end_line: 10,
    });
    symbol.metadata = serde_json::json!({"field_type_fqns":{"status":"demo.Status"}});
    builder.add_symbol(&symbol, file);
    let field = builder
        .nodes()
        .iter()
        .find(|n| n.name == "status")
        .expect("field");
    assert_eq!(field.get_property("field_type_fqn"), Some("demo.Status"));
    assert_eq!(field.start_line, Some(10));
    assert_eq!(field.start_byte, Some(100));
    assert_eq!(field.end_byte, Some(120));
    assert_eq!(field.name_rel_offset, Some(4));
    assert_eq!(field.name_token_len, Some(6));
}

#[test]
fn parked_relation_import_module_hint_binds_php_dart_and_c_headers() {
    let mut builder = GraphBuilder::new();
    for (file, imp_name, _call_target) in [
        ("app.php", r"Vendor\Vuln\Client", r"Client::deserialize"),
        ("app.dart", "package:vuln_pub/client.dart", "client.parse"),
        ("app.c", "openssl/ssl.h", "ssl.read"),
    ] {
        let fid = builder.ensure_file_node(Path::new(file));
        let mut fn_sym = sample_symbol();
        fn_sym.name = "entry".into();
        fn_sym.qualified_name = Some(format!("{file}::entry"));
        fn_sym.location.file = file.into();
        builder.add_symbol(&fn_sym, fid);

        let mut imp_sym = sample_symbol();
        imp_sym.name = imp_name.into();
        imp_sym.qualified_name = Some(imp_name.into());
        imp_sym.symbol_type = SymbolType::Import;
        imp_sym.location.file = file.into();
        imp_sym.signature = None;
        builder.add_symbol(&imp_sym, fid);
    }
    builder.build_resolution_indexes();
    for (file, _, call_target) in [
        ("app.php", r"Vendor\Vuln\Client", r"Client::deserialize"),
        ("app.dart", "package:vuln_pub/client.dart", "client.parse"),
        ("app.c", "openssl/ssl.h", "ssl.read"),
    ] {
        builder
            .add_relation(&Relation {
                from: format!("{file}::entry"),
                to: call_target.into(),
                relation_type: RelationType::Calls,
                location: SourceLocation {
                    file: file.into(),
                    start_line: 4,
                    end_line: 4,
                    start_column: 0,
                    end_column: 10,
                },
                ..Default::default()
            })
            .unwrap();
    }
    let parked = builder.take_parked_relations();
    assert_eq!(parked.len(), 3);
    assert_eq!(
        parked[0].import_module_hint.as_deref(),
        Some(r"Vendor\Vuln\Client")
    );
    assert_eq!(
        parked[1].import_module_hint.as_deref(),
        Some("package:vuln_pub/client.dart")
    );
    assert_eq!(
        parked[2].import_module_hint.as_deref(),
        Some("openssl/ssl.h")
    );
}

#[test]
fn tier1_c_extraction_avoids_json_metadata_and_resolves_header_impl_calls() {
    let registry = std::sync::Arc::new(rgctl_languages::default_registry());
    let extractor = crate::Extractor::new(registry);
    let hdr = extractor
        .extract_file_with_source(
            Path::new("include/helper.h"),
            b"int helper_calc(int x);\n".to_vec(),
        )
        .unwrap();
    let impl_c = extractor
        .extract_file_with_source(
            Path::new("src/helper.c"),
            b"int helper_calc(int x) { if (x > 0) { return x + 1; } return 0; }\n".to_vec(),
        )
        .unwrap();
    let caller_c = extractor
        .extract_file_with_source(
            Path::new("src/main.c"),
            b"int run_main(void) { return helper_calc(42); }\n".to_vec(),
        )
        .unwrap();

    for ext in [&hdr, &impl_c, &caller_c] {
        for sym in &ext.symbols {
            if sym.symbol_type == SymbolType::Function {
                assert!(
                    sym.metadata.is_null(),
                    "C function symbol should keep metadata == Null (got {:?})",
                    sym.metadata
                );
            }
        }
        for rel in &ext.relations {
            if rel.relation_type == RelationType::Calls {
                assert!(
                    rel.metadata.is_null(),
                    "static C call relation should keep metadata == Null (got {:?})",
                    rel.metadata
                );
                assert_eq!(rel.language_str(), Some("c"));
            }
        }
    }

    let mut builder = GraphBuilder::new();
    extractor
        .populate_graph(&[hdr, impl_c, caller_c], &mut builder)
        .unwrap();
    let hot = builder.take_hot_functions();
    let (nodes, edges) = builder.into_graph();

    let impl_node = nodes
        .iter()
        .find(|n| n.name == "helper_calc" && n.file_path.as_deref() == Some("src/helper.c"))
        .expect("impl node");
    let caller_node = nodes
        .iter()
        .find(|n| n.name == "run_main")
        .expect("caller node");
    assert!(
        edges.iter().any(|e| {
            e.edge_type == EdgeType::Calls && e.from == caller_node.id && e.to == impl_node.id
        }),
        "cross-file C call with paired .h prototype must bind to .c implementation"
    );
    let impl_hot = hot
        .iter()
        .find(|h| h.id == impl_node.id)
        .expect("hot summary for impl");
    assert!(impl_hot.cyclomatic >= 2);
}

#[test]
fn parallel_pass2_matches_single_thread_snapshot_digest_bit_for_bit() {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    // Generate > 1,024 relations across multiple files including cross-file calls & external stubs
    std::fs::write(
        src_dir.join("Base.java"),
        "package demo;\npublic class Base { public int compute(int v) { return v + 1; } }\n",
    )
    .unwrap();
    for f_idx in 0..16 {
        let mut body =
            String::from("package demo;\nimport ext.ExternalClient;\npublic class Worker");
        body.push_str(&format!("{f_idx} extends Base {{\n"));
        body.push_str("  public void run(int x) {\n    ExternalClient c = new ExternalClient();\n");
        for c_idx in 0..80 {
            body.push_str(&format!("    compute({c_idx});\n"));
        }
        body.push_str("  }\n}\n");
        std::fs::write(src_dir.join(format!("Worker{f_idx}.java")), body).unwrap();
    }

    let run_with_threads = |threads: usize| -> String {
        let out_dir = tempfile::tempdir().unwrap();
        let snap = out_dir.path().join("graph.snapshot.bin");
        let mut cfg = rgctl_pipeline::PipelineConfig::default();
        cfg.show_progress = false;
        cfg.thread_count = Some(threads);
        let pipeline = rgctl_pipeline::ProcessingPipeline::with_config(
            std::sync::Arc::new(rgctl_languages::default_registry()),
            cfg,
        );
        let (_stats, digest) = pipeline
            .process_repository_to_snapshot(&src_dir, &snap, Some(out_dir.path()))
            .unwrap();
        digest
    };

    let single_digest = run_with_threads(1);
    let multi_digest = run_with_threads(4);
    assert_eq!(
        single_digest, multi_digest,
        "1-thread and 4-thread Pass-2 snapshot digests must match bit-for-bit"
    );
}

#[test]
fn rust_cross_crate_closures_builders_and_tests_resolve_calls() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // Crate 1: rgctl-svc (defines `query::run_query` + `QueryArgs` + `GRAPH_DIR`)
    std::fs::create_dir_all(root.join("crates/rgctl-svc/src")).unwrap();
    std::fs::write(
        root.join("crates/rgctl-svc/Cargo.toml"),
        "[package]\nname = \"rgctl-svc\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("crates/rgctl-svc/src/lib.rs"),
        "pub mod query;\npub use query::{QueryArgs, run_query};\n",
    )
    .unwrap();
    std::fs::write(
        root.join("crates/rgctl-svc/src/query.rs"),
        "pub const GRAPH_DIR: &str = \".rgctl\";\npub struct QueryArgs { pub q: String }\npub fn run_query(_args: &QueryArgs) -> usize { 1 }\n",
    )
    .unwrap();

    // Crate 2: rgctl-anl (defines `BlastRadiusAnalyzer` with fluent builder + `BlastRadiusEngine`)
    std::fs::create_dir_all(root.join("crates/rgctl-anl/src")).unwrap();
    std::fs::write(
        root.join("crates/rgctl-anl/Cargo.toml"),
        "[package]\nname = \"rgctl-anl\"\nversion = \"0.1.0\"\n\n[dependencies]\nrgctl-svc = { path = \"../rgctl-svc\" }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("crates/rgctl-anl/src/lib.rs"),
        "pub mod blast;\npub use blast::{BlastRadiusAnalyzer, BlastRadiusEngine};\n",
    )
    .unwrap();
    std::fs::write(
        root.join("crates/rgctl-anl/src/blast.rs"),
        r#"
pub struct BlastRadiusAnalyzer;
impl BlastRadiusAnalyzer {
    pub fn new() -> Self { BlastRadiusAnalyzer }
    pub fn with_flow_cache(self, _c: usize) -> Self { self }
    pub fn analyze(&self) -> usize { 42 }
}
pub struct BlastRadiusEngine;
impl BlastRadiusEngine {
    pub fn build() -> Result<Self, ()> { Ok(BlastRadiusEngine) }
    pub fn analyze_with_policy(&self) -> usize { 7 }
}
"#,
    )
    .unwrap();

    // Root crate: calls inside spawn_blocking closure + tests/ + benches/
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nrgctl-svc = { path = \"crates/rgctl-svc\" }\n\n[dev-dependencies]\nrgctl-anl = { path = \"crates/rgctl-anl\" }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        r#"
use rgctl_svc::query::run_query;
use rgctl_svc::QueryArgs;

fn spawn_blocking<F: FnOnce() -> usize>(f: F) -> usize { f() }

pub fn api_handler() -> usize {
    let args = QueryArgs { q: String::new() };
    let _dir = rgctl_svc::query::GRAPH_DIR;
    spawn_blocking(move || run_query(&args))
}
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("tests/integration.rs"),
        r#"
use rgctl_anl::{BlastRadiusAnalyzer, BlastRadiusEngine};

pub fn test_fluent_and_engine() -> Result<usize, ()> {
    let a = BlastRadiusAnalyzer::new()
        .with_flow_cache(1)
        .analyze();
    let engine = BlastRadiusEngine::build()?;
    let b = (|| engine.analyze_with_policy())();
    Ok(a + b)
}
"#,
    )
    .unwrap();

    let out_dir = tempfile::tempdir().unwrap();
    let snap = out_dir.path().join("graph.snapshot.bin");
    let mut cfg = rgctl_pipeline::PipelineConfig::default();
    cfg.show_progress = false;
    cfg.thread_count = Some(2);
    let pipeline = rgctl_pipeline::ProcessingPipeline::with_config(
        std::sync::Arc::new(rgctl_languages::default_registry()),
        cfg,
    );
    pipeline
        .process_repository_to_snapshot(root, &snap, Some(out_dir.path()))
        .unwrap();

    let store = rgctl_graph::SnapshotNodeStore::open(&snap).unwrap();
    let q = rgctl_graph::StructuredQuery::new(&store);

    // 1. Cross-crate call inside spawn_blocking closure
    let rq_callers = q
        .call_neighbors("run_query", true, 1, &rgctl_graph::QueryFilters::default())
        .unwrap();
    assert!(
        rq_callers.neighbors.iter().any(|n| n.name == "api_handler"),
        "expected api_handler in run_query callers: {:?}",
        rq_callers.neighbors
    );

    // 2. Fluent builder chain call in tests/
    let wfc_callers = q
        .call_neighbors(
            "with_flow_cache",
            true,
            1,
            &rgctl_graph::QueryFilters::default(),
        )
        .unwrap();
    assert!(
        wfc_callers
            .neighbors
            .iter()
            .any(|n| n.name == "test_fluent_and_engine"),
        "expected test_fluent_and_engine in with_flow_cache callers: {:?}",
        wfc_callers.neighbors
    );

    // 3. Constructor let-binding + closure call in tests/
    let awp_callers = q
        .call_neighbors(
            "analyze_with_policy",
            true,
            1,
            &rgctl_graph::QueryFilters::default(),
        )
        .unwrap();
    assert!(
        awp_callers
            .neighbors
            .iter()
            .any(|n| n.name == "test_fluent_and_engine"),
        "expected test_fluent_and_engine in analyze_with_policy callers: {:?}",
        awp_callers.neighbors
    );

    // 4. Cross-crate refs for QueryArgs struct and GRAPH_DIR constant
    let qa_refs = q
        .refs(
            "QueryArgs",
            rgctl_graph::RefsEdgeFilter::Default,
            &rgctl_graph::QueryFilters::default(),
        )
        .unwrap();
    assert!(
        qa_refs
            .references
            .iter()
            .any(|r| r.node.name == "api_handler"),
        "expected api_handler in QueryArgs refs: {:?}",
        qa_refs.references
    );
    let gd_refs = q
        .refs(
            "GRAPH_DIR",
            rgctl_graph::RefsEdgeFilter::Default,
            &rgctl_graph::QueryFilters::default(),
        )
        .unwrap();
    assert!(
        gd_refs
            .references
            .iter()
            .any(|r| r.node.name == "api_handler"),
        "expected api_handler in GRAPH_DIR refs: {:?}",
        gd_refs.references
    );

    // 5. Intra-workspace Package -> Package DependsOn edges filtered by --dep-scope
    let runtime_deps = q
        .relations(
            None,
            EdgeType::DependsOn,
            rgctl_graph::RelationDirection::Out,
            Some(NodeType::Module),
            Some(NodeType::Module),
            1,
            &rgctl_graph::QueryFilters {
                dep_scope: Some(rgctl_graph::DepScopeFilter::Runtime),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        runtime_deps
            .edges
            .iter()
            .any(|e| e.source.name == "app" && e.target.name == "rgctl-svc"),
        "expected runtime Package->Package edge app -> rgctl-svc: {:?}",
        runtime_deps.edges
    );
    assert!(
        !runtime_deps
            .edges
            .iter()
            .any(|e| e.source.name == "app" && e.target.name == "rgctl-anl"),
        "dev dep app -> rgctl-anl must be excluded from runtime scope: {:?}",
        runtime_deps.edges
    );

    let dev_deps = q
        .relations(
            None,
            EdgeType::DependsOn,
            rgctl_graph::RelationDirection::Out,
            Some(NodeType::Module),
            Some(NodeType::Module),
            1,
            &rgctl_graph::QueryFilters {
                dep_scope: Some(rgctl_graph::DepScopeFilter::Dev),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        dev_deps
            .edges
            .iter()
            .any(|e| e.source.name == "app" && e.target.name == "rgctl-anl"),
        "expected dev Package->Package edge app -> rgctl-anl: {:?}",
        dev_deps.edges
    );
}

#[test]
fn manifest_scope_normalization_and_workspace_links_for_npm_and_maven() {
    let npm_pkg_a = br#"{"name":"@acme/web","dependencies":{"@acme/shared":"1.0.0"},"devDependencies":{"jest":"29.0.0"},"peerDependencies":{"react":"^18.0.0"}}"#;
    let npm_pkg_b = br#"{"name":"@acme/shared","dependencies":{}}"#;
    let (syms_a, rels_a) =
        crate::manifests::extract_manifest(Path::new("packages/web/package.json"), npm_pkg_a);
    let (syms_b, _rels_b) =
        crate::manifests::extract_manifest(Path::new("packages/shared/package.json"), npm_pkg_b);
    assert!(
        syms_a
            .iter()
            .any(|s| s.name == "@acme/web" && s.symbol_type == SymbolType::Module)
    );
    assert!(
        syms_b
            .iter()
            .any(|s| s.name == "@acme/shared" && s.symbol_type == SymbolType::Module)
    );
    assert!(rels_a.iter().any(|r| r.to == "@acme/shared"
        && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("runtime")));
    assert!(
        rels_a
            .iter()
            .any(|r| r.to == "jest"
                && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("dev"))
    );
    assert!(rels_a.iter().any(
        |r| r.to == "react" && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("peer")
    ));

    let maven_pom = br#"<project>
      <groupId>com.acme</groupId>
      <artifactId>orders</artifactId>
      <dependencies>
        <dependency><groupId>com.acme</groupId><artifactId>core</artifactId><scope>compile</scope></dependency>
        <dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId><scope>test</scope></dependency>
      </dependencies>
    </project>"#;
    let (msyms, mrels) = crate::manifests::extract_manifest(Path::new("orders/pom.xml"), maven_pom);
    assert!(
        msyms
            .iter()
            .any(|s| s.name == "com.acme:orders" && s.symbol_type == SymbolType::Module)
    );
    assert!(mrels.iter().any(|r| r.to == "com.acme:core"
        && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("runtime")));
    assert!(
        mrels
            .iter()
            .any(|r| r.to == "org.junit.jupiter:junit-jupiter"
                && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("dev"))
    );
}

#[test]
fn manifest_extractors_cover_gradle_python_php_ruby_and_csharp_with_scopes() {
    // 1. Python pyproject.toml (PEP 621 + optional dev + build-system + workspace package identity)
    let py_core = br#"
[project]
name = "acme_core"
dependencies = ["pydantic>=2.0"]
"#;
    let py_app = br#"
[build-system]
requires = ["hatchling>=1.20"]

[project]
name = "acme-app"
dependencies = ["acme-core>=1.0", "httpx[http2]>=0.27"]

[project.optional-dependencies]
dev = ["pytest>=8.0"]
"#;
    let (core_syms, _) =
        crate::manifests::extract_manifest(Path::new("packages/core/pyproject.toml"), py_core);
    let (app_syms, app_rels) =
        crate::manifests::extract_manifest(Path::new("packages/app/pyproject.toml"), py_app);
    assert!(
        core_syms
            .iter()
            .any(|s| s.qualified_name.as_deref() == Some("pkg:pypi:acme-core"))
    );
    assert!(
        app_syms
            .iter()
            .any(|s| s.qualified_name.as_deref() == Some("pkg:pypi:acme-app"))
    );
    assert!(app_rels.iter().any(|r| {
        r.from == "pkg:pypi:acme-app"
            && r.to_qualified_hint.as_deref() == Some("pkg:pypi:acme-core")
            && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("runtime")
    }));
    assert!(app_rels.iter().any(|r| {
        r.to == "pytest" && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("dev")
    }));
    assert!(app_rels.iter().any(|r| {
        r.to == "hatchling" && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("build")
    }));

    // 2. PHP composer.json (skips php/ext-*, distinguishes require vs require-dev)
    let composer = br#"{
        "name": "acme/billing",
        "require": { "php": "^8.2", "ext-json": "*", "acme/shared": "^1.0", "monolog/monolog": "^3.0" },
        "require-dev": { "phpunit/phpunit": "^11.0" }
    }"#;
    let (php_syms, php_rels) =
        crate::manifests::extract_manifest(Path::new("billing/composer.json"), composer);
    assert!(
        php_syms
            .iter()
            .any(|s| s.qualified_name.as_deref() == Some("pkg:composer:acme/billing"))
    );
    assert!(!php_rels.iter().any(|r| r.to == "php" || r.to == "ext-json"));
    assert!(php_rels.iter().any(|r| {
        r.from == "pkg:composer:acme/billing"
            && r.to_qualified_hint.as_deref() == Some("pkg:composer:acme/shared")
            && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("runtime")
    }));
    assert!(php_rels.iter().any(|r| {
        r.to == "phpunit/phpunit" && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("dev")
    }));

    // 3. Ruby Gemfile (runtime vs group :development, :test)
    let gemfile = br#"
source 'https://rubygems.org'
gem 'rails', '~> 7.1'
group :development, :test do
  gem 'rspec-rails', '~> 6.1'
end
"#;
    let (_, rb_rels) = crate::manifests::extract_manifest(Path::new("Gemfile"), gemfile);
    assert!(rb_rels.iter().any(|r| {
        r.to == "rails" && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("runtime")
    }));
    assert!(rb_rels.iter().any(|r| {
        r.to == "rspec-rails" && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("dev")
    }));

    // 4. C# *.csproj (ProjectReference + PackageReference runtime/dev/build)
    let csproj = br#"
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><AssemblyName>Acme.Api</AssemblyName></PropertyGroup>
  <ItemGroup>
    <ProjectReference Include="..\Acme.Core\Acme.Core.csproj" />
    <PackageReference Include="Serilog" Version="3.1.1" />
    <PackageReference Include="xunit" Version="2.7.0" />
    <PackageReference Include="StyleCop.Analyzers" Version="1.2.0" PrivateAssets="all" />
  </ItemGroup>
</Project>
"#;
    let (cs_syms, cs_rels) =
        crate::manifests::extract_manifest(Path::new("src/Acme.Api/Acme.Api.csproj"), csproj);
    assert!(
        cs_syms
            .iter()
            .any(|s| s.qualified_name.as_deref() == Some("pkg:nuget:Acme.Api"))
    );
    assert!(cs_rels.iter().any(|r| {
        r.from == "pkg:nuget:Acme.Api"
            && r.to_qualified_hint.as_deref() == Some("pkg:nuget:Acme.Core")
            && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("runtime")
    }));
    assert!(cs_rels.iter().any(|r| {
        r.to == "xunit" && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("dev")
    }));
    assert!(cs_rels.iter().any(|r| {
        r.to == "StyleCop.Analyzers"
            && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("build")
    }));

    // 5. Gradle build.gradle (workspace project(':core') + testImplementation)
    let gradle = br#"
dependencies {
    implementation project(':core')
    testImplementation 'org.junit.jupiter:junit-jupiter:5.10.0'
}
"#;
    let (gr_syms, gr_rels) =
        crate::manifests::extract_manifest(Path::new("services/api/build.gradle"), gradle);
    assert!(
        gr_syms
            .iter()
            .any(|s| s.qualified_name.as_deref() == Some("pkg:gradle:api"))
    );
    assert!(gr_rels.iter().any(|r| {
        r.from == "pkg:gradle:api"
            && r.to_qualified_hint.as_deref() == Some("pkg:gradle:core")
            && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("runtime")
    }));
    assert!(gr_rels.iter().any(|r| {
        r.to == "org.junit.jupiter:junit-jupiter"
            && r.metadata.get("scope").and_then(|v| v.as_str()) == Some("dev")
    }));
}

#[test]
fn tier1_const_type_refs_and_fluent_builder_parity() {
    use rgctl_graph::{QueryFilters, RefsEdgeFilter, SnapshotNodeStore, StructuredQuery};

    let tmp = tempfile::tempdir().unwrap();
    let files: &[(&str, &str)] = &[
        // TypeScript: exported const, type refs on param/return/field/alias, fluent builder chain
        (
            "ts/query.ts",
            r#"
export const API_ENDPOINT = "/v2/query";
export interface QueryConfig { limit: number; }
export type ActiveConfig = QueryConfig;
export class QueryBuilder {
    config: QueryConfig;
    withLimit(n: number): QueryBuilder { return this; }
    execute(cfg: QueryConfig): QueryConfig { return cfg; }
}
export function runTs(cfg: QueryConfig): QueryConfig {
    const localCfg: QueryConfig = cfg;
    return new QueryBuilder().withLimit(10).execute(localCfg);
}
"#,
        ),
        // JavaScript: top-level const
        (
            "js/constants.js",
            r#"
export const JS_DEFAULT_TIMEOUT = 5000;
"#,
        ),
        // Python: module-level UPPER constant + PEP 484 type-annotation refs
        (
            "py/service.py",
            r#"
PY_MAX_RETRIES = 3

class PyConfig:
    pass

def run_py(cfg: PyConfig) -> PyConfig:
    local: PyConfig = cfg
    return local
"#,
        ),
        // Java: param/return/field/local type refs + fluent builder + var inference
        (
            "java/JavaQuery.java",
            r#"
package demo;
class JavaConfig {}
class JavaBuilder {
    JavaConfig cfg;
    static JavaBuilder create() { return new JavaBuilder(); }
    JavaBuilder withLimit(int n) { return this; }
    JavaConfig execute(JavaConfig c) { return c; }
    JavaConfig runJava(JavaConfig c) {
        JavaConfig local = c;
        var b = JavaBuilder.create().withLimit(5);
        b.execute(local);
        return new JavaBuilder().withLimit(10).execute(local);
    }
}
"#,
        ),
        // Kotlin: param/return/property type refs + fluent builder chain
        (
            "kt/KtQuery.kt",
            r#"
package ktdemo
class KtConfig
class KtBuilder {
    val cfg: KtConfig? = null
    fun withLimit(n: Int): KtBuilder = this
    fun execute(c: KtConfig): KtConfig = c
}
fun runKt(c: KtConfig): KtConfig {
    return KtBuilder().withLimit(10).execute(c)
}
"#,
        ),
        // C#: const field, method/property type refs + fluent builder chain
        (
            "cs/CsQuery.cs",
            r#"
namespace CsDemo {
    public class CsConfig {}
    public class CsBuilder {
        public const string CS_API_KEY = "k";
        public CsConfig Current { get; set; }
        public CsBuilder WithLimit(int n) { return this; }
        public CsConfig Execute(CsConfig c) { return c; }
        public CsConfig RunCs(CsConfig c) {
            return new CsBuilder().WithLimit(10).Execute(c);
        }
    }
}
"#,
        ),
        // Go: struct field + param/return type refs + fluent NewType().WithX().Execute()
        (
            "go/query.go",
            r#"
package godemo

type GoConfig struct{}
type GoBuilder struct {
    Cfg GoConfig
}
func NewGoBuilder() *GoBuilder { return &GoBuilder{} }
func (b *GoBuilder) WithLimit(n int) *GoBuilder { return b }
func (b *GoBuilder) Execute(c GoConfig) GoConfig { return c }
func RunGo(c GoConfig) GoConfig {
    return NewGoBuilder().WithLimit(10).Execute(c)
}
"#,
        ),
        // C++: constexpr constant + param/return/field type refs
        (
            "cpp/query.cpp",
            r#"
constexpr int CPP_MAX_RETRIES = 4;
struct CppConfig {};
struct CppRunner {
    CppConfig cfg;
};
CppConfig run_cpp(CppConfig c) { return c; }
"#,
        ),
        // Ruby: top-level constant
        (
            "rb/config.rb",
            r#"
module RbDemo
  RB_MAX_RETRIES = 7
end
"#,
        ),
    ];

    for (rel, content) in files {
        let full = tmp.path().join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, content).unwrap();
    }

    let out_dir = tempfile::tempdir().unwrap();
    let snap = out_dir.path().join("graph.snapshot.bin");
    let mut cfg = rgctl_pipeline::PipelineConfig::default();
    cfg.show_progress = false;
    cfg.thread_count = Some(2);
    let pipeline = rgctl_pipeline::ProcessingPipeline::with_config(
        std::sync::Arc::new(rgctl_languages::default_registry()),
        cfg,
    );
    pipeline
        .process_repository_to_snapshot(tmp.path(), &snap, Some(out_dir.path()))
        .unwrap();
    let store = SnapshotNodeStore::open(&snap).unwrap();
    let sq = StructuredQuery::new(&store);

    // Verify top-level constants indexed across TS, JS, Python, C#, C++, Ruby (#310 parity)
    for const_name in [
        "API_ENDPOINT",
        "JS_DEFAULT_TIMEOUT",
        "PY_MAX_RETRIES",
        "CS_API_KEY",
        "CPP_MAX_RETRIES",
        "RB_MAX_RETRIES",
    ] {
        let res = sq.find(Some(const_name), &QueryFilters::default()).unwrap();
        assert!(
            res.entities
                .iter()
                .any(|e| e.name == const_name && e.node_type == "variable"),
            "expected Variable symbol for constant {const_name}, got: {:?}",
            res.entities
        );
    }

    // Verify type-annotation `refs` across TS, Python, Java, Kotlin, C#, Go, C++ (#311 parity)
    for (ty_name, expected_ref_owner) in [
        ("QueryConfig", "runTs"),
        ("PyConfig", "run_py"),
        ("JavaConfig", "runJava"),
        ("KtConfig", "runKt"),
        ("CsConfig", "RunCs"),
        ("GoConfig", "RunGo"),
        ("CppConfig", "run_cpp"),
    ] {
        let refs = sq
            .refs(
                ty_name,
                RefsEdgeFilter::References,
                &QueryFilters::default(),
            )
            .unwrap();
        assert!(
            refs.references
                .iter()
                .any(|r| r.node.name == expected_ref_owner),
            "expected References to {ty_name} from {expected_ref_owner}, got: {:?}",
            refs.references
                .iter()
                .map(|r| &r.node.name)
                .collect::<Vec<_>>()
        );
    }

    // Verify fluent builder chained-call callers across TS, Java, Kotlin, C#, Go (#309 parity)
    for (file_filter, method_name, expected_caller) in [
        ("ts/query.ts", "execute", "runTs"),
        ("java/JavaQuery.java", "execute", "runJava"),
        ("kt/KtQuery.kt", "execute", "runKt"),
        ("cs/CsQuery.cs", "Execute", "RunCs"),
        ("go/query.go", "Execute", "RunGo"),
    ] {
        let callers = sq
            .call_neighbors(
                method_name,
                true,
                1,
                &QueryFilters {
                    file_glob: Some(file_filter.to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            callers.neighbors.iter().any(|n| n.name == expected_caller),
            "expected fluent-builder caller {expected_caller} for {file_filter}::{method_name}, got: {:?}",
            callers
                .neighbors
                .iter()
                .map(|n| &n.name)
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn rust_struct_field_chain_dispatch_resolves_same_file_and_cross_file_calls() {
    use rgctl_graph::SnapshotNodeStore;
    use rgctl_graph::structured_query::{QueryFilters, StructuredQuery};
    use std::fs;
    use tempfile::TempDir;

    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("src")).unwrap();

    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"field_dispatch_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/semantics.rs"),
        r#"
pub struct ReceiverBindings;
impl ReceiverBindings {
    pub fn receiver_type(&self, name: &str) -> Option<&str> {
        Some(name)
    }
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/context.rs"),
        r#"
use crate::semantics::ReceiverBindings;

pub struct OuterCtx {
    pub inner: Box<InnerCtx>,
}

pub struct InnerCtx {
    pub bindings: ReceiverBindings,
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/plugin.rs"),
        r#"
use crate::context::OuterCtx;
use crate::semantics::ReceiverBindings;

pub struct SameFileCtx {
    pub receiver_bindings: ReceiverBindings,
}

impl SameFileCtx {
    pub fn from_self_field(&self) -> Option<&str> {
        self.receiver_bindings.receiver_type("a")
    }
}

pub fn from_param_field(ctx: &SameFileCtx) -> Option<&str> {
    ctx.receiver_bindings.receiver_type("b")
}

pub fn from_cross_file_chain(outer: &OuterCtx) -> Option<&str> {
    outer.inner.bindings.receiver_type("c")
}

pub fn negative_unknown_field(ctx: &SameFileCtx) {
    ctx.nonexistent_field.receiver_type("d");
}
"#,
    )
    .unwrap();

    let out_dir = TempDir::new().unwrap();
    let snap_path = out_dir.path().join("graph.snapshot.bin");
    let pipeline = rgctl_pipeline::ProcessingPipeline::with_config(
        std::sync::Arc::new(rgctl_languages::default_registry()),
        rgctl_pipeline::PipelineConfig::default(),
    );
    pipeline
        .process_repository_to_snapshot(root, &snap_path, Some(out_dir.path()))
        .unwrap();

    let store = SnapshotNodeStore::open(&snap_path).unwrap();
    let sq = StructuredQuery::new(&store);
    let callers = sq
        .call_neighbors(
            "receiver_type",
            true,
            1,
            &QueryFilters {
                file_glob: Some("src/semantics.rs".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let names: Vec<&str> = callers.neighbors.iter().map(|n| n.name.as_str()).collect();
    assert!(
        names.contains(&"from_self_field"),
        "expected self.field.method() caller, got: {names:?}"
    );
    assert!(
        names.contains(&"from_param_field"),
        "expected param.field.method() caller, got: {names:?}"
    );
    assert!(
        names.contains(&"from_cross_file_chain"),
        "expected cross-file outer.inner.bindings.method() caller, got: {names:?}"
    );
    assert!(
        !names.contains(&"negative_unknown_field"),
        "unknown field must remain fail-closed without false-positive edges: {names:?}"
    );

    // Multi-crate collision check: two crates both define `semantics::ReceiverBindings`,
    // and crate_a accesses `extract_ctx.receiver_bindings.receiver_type(...)` via a
    // `crate::semantics::ReceiverBindings` field type.
    let ws = TempDir::new().unwrap();
    let ws_root = ws.path();
    fs::create_dir_all(ws_root.join("crates/crate_a/src")).unwrap();
    fs::create_dir_all(ws_root.join("crates/crate_b/src")).unwrap();
    fs::write(
        ws_root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/crate_a\", \"crates/crate_b\"]\n",
    )
    .unwrap();
    fs::write(
        ws_root.join("crates/crate_a/Cargo.toml"),
        "[package]\nname = \"crate_a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        ws_root.join("crates/crate_b/Cargo.toml"),
        "[package]\nname = \"crate_b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        ws_root.join("crates/crate_a/src/lib.rs"),
        "mod semantics;\nmod plugin;\n",
    )
    .unwrap();
    fs::write(
        ws_root.join("crates/crate_b/src/lib.rs"),
        "mod semantics;\n",
    )
    .unwrap();
    for cr in ["crate_a", "crate_b"] {
        fs::write(
            ws_root.join(format!("crates/{cr}/src/semantics.rs")),
            "pub struct ReceiverBindings;\nimpl ReceiverBindings { pub fn receiver_type(&self) -> usize { 1 } }\n",
        )
        .unwrap();
    }
    fs::write(
        ws_root.join("crates/crate_a/src/plugin.rs"),
        r#"
pub struct ExtractCtx {
    receiver_bindings: crate::semantics::ReceiverBindings,
}
pub fn resolve_in_crate_a(extract_ctx: &ExtractCtx) -> usize {
    extract_ctx.receiver_bindings.receiver_type()
}
"#,
    )
    .unwrap();

    let ws_out = TempDir::new().unwrap();
    let ws_snap = ws_out.path().join("graph.snapshot.bin");
    pipeline
        .process_repository_to_snapshot(ws_root, &ws_snap, Some(ws_out.path()))
        .unwrap();
    let ws_store = SnapshotNodeStore::open(&ws_snap).unwrap();
    let ws_sq = StructuredQuery::new(&ws_store);
    let crate_a_callers = ws_sq
        .call_neighbors(
            "receiver_type",
            true,
            1,
            &QueryFilters {
                file_glob: Some("crates/crate_a/src/semantics.rs".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        crate_a_callers
            .neighbors
            .iter()
            .any(|n| n.name == "resolve_in_crate_a"),
        "expected crate_a::plugin::resolve_in_crate_a to resolve crate::semantics::ReceiverBindings uniquely, got: {:?}",
        crate_a_callers
            .neighbors
            .iter()
            .map(|n| &n.name)
            .collect::<Vec<_>>()
    );
}

#[test]
fn tier1_field_chain_receiver_dispatch_parity() {
    use rgctl_graph::{QueryFilters, SnapshotNodeStore, StructuredQuery};
    use rgctl_pipeline::{PipelineConfig, ProcessingPipeline};
    use std::fs;
    use tempfile::TempDir;

    fn run_parity_case(
        label: &str,
        files: &[(&str, &str)],
        target_method: &str,
        target_file_glob: &str,
        expected_callers: &[&str],
        forbidden_callers: &[&str],
    ) {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        for (rel, content) in files {
            let full = root.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&full, content).unwrap();
        }
        let out_dir = TempDir::new().unwrap();
        let snap = out_dir.path().join("graph.snapshot.bin");
        let mut cfg = PipelineConfig::default();
        cfg.show_progress = false;
        cfg.thread_count = Some(2);
        let pipeline = ProcessingPipeline::with_config(
            std::sync::Arc::new(rgctl_languages::default_registry()),
            cfg,
        );
        pipeline
            .process_repository_to_snapshot(root, &snap, Some(out_dir.path()))
            .unwrap();

        let store = SnapshotNodeStore::open(&snap).unwrap();
        let sq = StructuredQuery::new(&store);
        let callers = sq
            .call_neighbors(
                target_method,
                true,
                1,
                &QueryFilters {
                    file_glob: Some(target_file_glob.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let names: Vec<&str> = callers.neighbors.iter().map(|n| n.name.as_str()).collect();
        for exp in expected_callers {
            assert!(
                names.contains(exp),
                "[{label}] expected `{exp}` in callers of `{target_method}`, got: {names:?}"
            );
        }
        for bad in forbidden_callers {
            assert!(
                !names.contains(bad),
                "[{label}] forbidden `{bad}` (fail-closed) appeared in callers of `{target_method}`, got: {names:?}"
            );
        }
    }

    // 1. Java: this.a.b.m(), param.field.m(), cross-file outer.inner.m(), fail-closed unknown
    run_parity_case(
        "java",
        &[
            (
                "com/acme/Repo.java",
                r#"package com.acme;
public class Repo {
    public void persist() {}
}
"#,
            ),
            (
                "com/acme/Service.java",
                r#"package com.acme;
public class Service {
    public Repo repo;
}
"#,
            ),
            (
                "com/acme/App.java",
                r#"package com.acme;
public class App {
    private Service svc;
    public void fromThisChain() { this.svc.repo.persist(); }
    public void fromParamField(Service s) { s.repo.persist(); }
    public void negativeUnknown(Service s) { s.missing.persist(); }
}
"#,
            ),
        ],
        "persist",
        "*Repo.java",
        &["fromThisChain", "fromParamField"],
        &["negativeUnknown"],
    );

    // 2. C#: this.a.b.M(), param.field.M(), cross-file outer.inner.M(), fail-closed unknown
    run_parity_case(
        "csharp",
        &[
            (
                "Repo.cs",
                r#"namespace Acme;
public class Repo {
    public void Persist() {}
}
"#,
            ),
            (
                "Service.cs",
                r#"namespace Acme;
public class Service {
    public Repo Repo { get; set; }
}
"#,
            ),
            (
                "App.cs",
                r#"namespace Acme;
public class App {
    private readonly Service _svc;
    public void FromThisChain() { this._svc.Repo.Persist(); }
    public void FromParamField(Service s) { s.Repo.Persist(); }
    public void NegativeUnknown(Service s) { s.Missing.Persist(); }
}
"#,
            ),
        ],
        "Persist",
        "*Repo.cs",
        &["FromThisChain", "FromParamField"],
        &["NegativeUnknown"],
    );

    // 3. TypeScript: this.a.b.m(), param.field.m(), constructor param property, cross-file, fail-closed
    run_parity_case(
        "typescript",
        &[
            (
                "src/repo.ts",
                r#"export class Repo {
    persist(): void {}
}
"#,
            ),
            (
                "src/service.ts",
                r#"import { Repo } from './repo';
export class Service {
    constructor(public readonly repo: Repo) {}
}
"#,
            ),
            (
                "src/app.ts",
                r#"import { Service } from './service';
export class App {
    private svc: Service;
    fromThisChain(): void { this.svc.repo.persist(); }
    fromParamField(s: Service): void { s.repo.persist(); }
    negativeUnknown(s: Service): void { s.missing.persist(); }
}
"#,
            ),
        ],
        "persist",
        "*repo.ts",
        &["fromThisChain", "fromParamField"],
        &["negativeUnknown"],
    );

    // 4. Kotlin: this.a.b.m(), param.field.m(), primary ctor & body property, cross-file, fail-closed
    run_parity_case(
        "kotlin",
        &[
            (
                "com/acme/Repo.kt",
                r#"package com.acme
class Repo {
    fun persist() {}
}
"#,
            ),
            (
                "com/acme/Service.kt",
                r#"package com.acme
class Service(val repo: Repo)
"#,
            ),
            (
                "com/acme/App.kt",
                r#"package com.acme
class App {
    val svc: Service = Service(Repo())
    fun fromThisChain() { this.svc.repo.persist() }
    fun fromParamField(s: Service) { s.repo.persist() }
    fun negativeUnknown(s: Service) { s.missing.persist() }
}
"#,
            ),
        ],
        "persist",
        "*Repo.kt",
        &["fromThisChain", "fromParamField"],
        &["negativeUnknown"],
    );

    // 5. Python: self.a.b.m(), param.field.m(), PEP 484 annotated class/param, cross-file, fail-closed
    run_parity_case(
        "python",
        &[
            (
                "repo.py",
                r#"class Repo:
    def persist(self):
        return 1
"#,
            ),
            (
                "service.py",
                r#"from repo import Repo

class Service:
    repo: Repo
"#,
            ),
            (
                "app.py",
                r#"from service import Service

class App:
    svc: Service

    def from_self_chain(self):
        return self.svc.repo.persist()

    def from_param_field(self, s: Service):
        return s.repo.persist()

    def negative_unknown(self, s: Service):
        return s.missing.persist()
"#,
            ),
        ],
        "persist",
        "*repo.py",
        &["from_self_chain", "from_param_field"],
        &["negative_unknown"],
    );

    // 6. C++: this->a->b->m(), param->field->m(), unique_ptr/pointer, cross-file, fail-closed
    run_parity_case(
        "cpp",
        &[
            (
                "include/repo.hpp",
                r#"namespace acme {
struct Repo {
    void persist() {}
};
}
"#,
            ),
            (
                "include/service.hpp",
                r#"#include "repo.hpp"
namespace acme {
struct Service {
    Repo* repo;
};
}
"#,
            ),
            (
                "src/app.cpp",
                r#"#include "service.hpp"
namespace acme {
struct App {
    Service* svc;
    void from_this_chain() { this->svc->repo->persist(); }
    void from_param_field(Service* s) { s->repo->persist(); }
    void negative_unknown(Service* s) { s->missing->persist(); }
};
}
"#,
            ),
        ],
        "persist",
        "*repo.hpp",
        &["from_this_chain", "from_param_field"],
        &["negative_unknown"],
    );
}

#[test]
fn rust_split_impl_blocks_resolve_self_calls_in_both_directions_and_stay_crate_scoped() {
    // Issue #331: `impl Type` blocks split across sibling files inside a Rust crate
    // must attach all methods to the canonical `Type` and resolve `self.method()` and
    // `self.field.method()` calls in both directions without cross-crate collisions.
    use rgctl_graph::{QueryFilters, SnapshotNodeStore, StructuredQuery};
    use rgctl_pipeline::{PipelineConfig, ProcessingPipeline};
    use std::fs;
    use tempfile::TempDir;

    let ws = TempDir::new().unwrap();
    let root = ws.path();
    fs::create_dir_all(root.join("crates/crate_a/src")).unwrap();
    fs::create_dir_all(root.join("crates/crate_b/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/crate_a\", \"crates/crate_b\"]\n",
    )
    .unwrap();
    for cr in ["crate_a", "crate_b"] {
        fs::write(
            root.join(format!("crates/{cr}/Cargo.toml")),
            format!("[package]\nname = \"{cr}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .unwrap();
    }

    // crate_a: Engine struct in engine.rs, split `impl Engine` in engine_dispatch.rs,
    // plus a field `helper: Helper` called via `self.helper.run()` from the split impl.
    fs::write(
        root.join("crates/crate_a/src/lib.rs"),
        "mod engine;\nmod engine_dispatch;\nmod helper;\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/crate_a/src/helper.rs"),
        "pub struct Helper;\nimpl Helper { pub fn run(&self) -> usize { 1 } }\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/crate_a/src/engine.rs"),
        r#"
use crate::helper::Helper;

pub struct Engine {
    pub(crate) helper: Helper,
}

impl Engine {
    pub fn intern_id(&self) -> usize { 7 }

    pub fn add_symbol(&self) -> usize {
        self.index_dispatch_symbol()
    }
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("crates/crate_a/src/engine_dispatch.rs"),
        r#"
use crate::engine::Engine;

impl Engine {
    pub(crate) fn index_dispatch_symbol(&self) -> usize {
        self.intern_id() + self.helper.run()
    }
}
"#,
    )
    .unwrap();

    // crate_b: colliding `struct Engine` with same method names to prove crate isolation.
    fs::write(root.join("crates/crate_b/src/lib.rs"), "mod engine;\n").unwrap();
    fs::write(
        root.join("crates/crate_b/src/engine.rs"),
        r#"
pub struct Engine;
impl Engine {
    pub fn intern_id(&self) -> usize { 99 }
    pub fn index_dispatch_symbol(&self) -> usize { 100 }
}
"#,
    )
    .unwrap();

    let out_dir = TempDir::new().unwrap();
    let snap = out_dir.path().join("graph.snapshot.bin");
    let mut cfg = PipelineConfig::default();
    cfg.show_progress = false;
    cfg.thread_count = Some(2);
    let pipeline = ProcessingPipeline::with_config(
        std::sync::Arc::new(rgctl_languages::default_registry()),
        cfg,
    );
    pipeline
        .process_repository_to_snapshot(root, &snap, Some(out_dir.path()))
        .unwrap();

    let store = SnapshotNodeStore::open(&snap).unwrap();
    let sq = StructuredQuery::new(&store);

    // 1. Primary file -> split impl file (`engine.rs::add_symbol` -> `engine_dispatch.rs::index_dispatch_symbol`)
    let dispatch_callers = sq
        .call_neighbors(
            "index_dispatch_symbol",
            true,
            1,
            &QueryFilters {
                file_glob: Some("crates/crate_a/src/engine_dispatch.rs".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let dispatch_names: Vec<&str> = dispatch_callers
        .neighbors
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    assert!(
        dispatch_names.contains(&"add_symbol"),
        "expected engine.rs::add_symbol in callers of split-impl index_dispatch_symbol, got: {dispatch_names:?}"
    );

    // 2. Split impl file -> primary file (`engine_dispatch.rs::index_dispatch_symbol` -> `engine.rs::intern_id`)
    let intern_callers = sq
        .call_neighbors(
            "intern_id",
            true,
            1,
            &QueryFilters {
                file_glob: Some("crates/crate_a/src/engine.rs".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let intern_names: Vec<&str> = intern_callers
        .neighbors
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    assert!(
        intern_names.contains(&"index_dispatch_symbol"),
        "expected split-impl index_dispatch_symbol in callers of crate_a::Engine::intern_id, got: {intern_names:?}"
    );

    // 3. `self.field.method()` inside the split impl file (`self.helper.run()`)
    let helper_callers = sq
        .call_neighbors(
            "run",
            true,
            1,
            &QueryFilters {
                file_glob: Some("crates/crate_a/src/helper.rs".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let helper_names: Vec<&str> = helper_callers
        .neighbors
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    assert!(
        helper_names.contains(&"index_dispatch_symbol"),
        "expected split-impl self.helper.run() to resolve Helper::run, got: {helper_names:?}"
    );

    // 4. Crate isolation: crate_b::Engine::intern_id must have ZERO callers from crate_a.
    let crate_b_callers = sq
        .call_neighbors(
            "intern_id",
            true,
            1,
            &QueryFilters {
                file_glob: Some("crates/crate_b/src/engine.rs".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        crate_b_callers.neighbors.is_empty(),
        "crate_b::Engine::intern_id must not receive callers from crate_a: {:?}",
        crate_b_callers.neighbors
    );
}
