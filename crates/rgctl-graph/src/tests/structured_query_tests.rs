use super::*;
use crate::backend::{GraphBackend, MemoryBackend};
use crate::columnar_snapshot::write_columnar_from_backend;
use crate::schema::Edge;
use crate::snapshot::SnapshotNodeStore;
use tempfile::tempdir;

fn sample_store() -> (tempfile::TempDir, SnapshotNodeStore) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("graph.snapshot.bin");
    let mut backend = MemoryBackend::new();
    let f1 = Node::new(NodeType::Function, "getNextPrintPackage")
        .with_qualified_name("de.metas.printing.esb.Svc.getNextPrintPackage")
        .with_file_path("src/Svc.java")
        .with_location(10, 20);
    let a1 = Node::new(NodeType::Annotation, "Path")
        .with_qualified_name("javax.ws.rs.Path")
        .with_file_path("<external>");
    let c1 = Node::new(NodeType::Class, "PRTRestServiceRoute")
        .with_qualified_name("de.metas.printing.esb.camel.PRTRestServiceRoute")
        .with_file_path("src/PRTRestServiceRoute.java")
        .with_location(1, 50);
    let base = Node::new(NodeType::Class, "RouteBuilder")
        .with_qualified_name("org.apache.camel.builder.RouteBuilder")
        .with_file_path("<external>");
    let imp =
        Node::new(NodeType::Import, "import javax.ws.rs.Path;").with_file_path("src/Svc.java");
    let imp_ejb = Node::new(NodeType::Import, "import javax.ejb.MessageDriven;")
        .with_file_path("src/OrderMDB.java");
    let imp_jms =
        Node::new(NodeType::Import, "import javax.jms.Topic;").with_file_path("src/OrderMDB.java");
    let imp_eclipselink = Node::new(
        NodeType::Import,
        "import org.eclipse.persistence.sessions.Session;",
    )
    .with_file_path("src/Jpa.java");
    let mdb_ann = Node::new(NodeType::Annotation, "MessageDriven")
        .with_qualified_name("javax.ejb.MessageDriven")
        .with_file_path("<external>");
    let scoped_ann = Node::new(NodeType::Annotation, "SessionScoped")
        .with_qualified_name("javax.enterprise.context.SessionScoped")
        .with_file_path("<external>");
    let mdb = Node::new(NodeType::Class, "OrderMDB")
        .with_qualified_name("com.coolstore.OrderMDB")
        .with_file_path("src/OrderMDB.java")
        .with_location(1, 80);
    let cart = Node::new(NodeType::Class, "CartResource")
        .with_qualified_name("com.coolstore.CartResource")
        .with_file_path("src/CartResource.java")
        .with_location(1, 40);
    let caller = Node::new(NodeType::Function, "handle")
        .with_qualified_name("de.metas.printing.esb.Svc.handle")
        .with_file_path("src/Svc.java")
        .with_location(30, 40);
    let f1_id = f1.id;
    let a1_id = a1.id;
    let c1_id = c1.id;
    let base_id = base.id;
    let caller_id = caller.id;
    let mdb_ann_id = mdb_ann.id;
    let scoped_ann_id = scoped_ann.id;
    let mdb_id = mdb.id;
    let cart_id = cart.id;
    backend.insert_node(f1).unwrap();
    backend.insert_node(a1).unwrap();
    backend.insert_node(c1).unwrap();
    backend.insert_node(base).unwrap();
    backend.insert_node(imp).unwrap();
    backend.insert_node(imp_ejb).unwrap();
    backend.insert_node(imp_jms).unwrap();
    backend.insert_node(imp_eclipselink).unwrap();
    backend.insert_node(mdb_ann).unwrap();
    backend.insert_node(scoped_ann).unwrap();
    backend.insert_node(mdb).unwrap();
    backend.insert_node(cart).unwrap();
    backend.insert_node(caller).unwrap();
    backend
        .insert_edge(Edge::new(f1_id, a1_id, EdgeType::AnnotatedWith))
        .unwrap();
    backend
        .insert_edge(Edge::new(c1_id, base_id, EdgeType::Extends))
        .unwrap();
    backend
        .insert_edge(Edge::new(caller_id, f1_id, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(mdb_id, mdb_ann_id, EdgeType::AnnotatedWith))
        .unwrap();
    backend
        .insert_edge(Edge::new(cart_id, scoped_ann_id, EdgeType::AnnotatedWith))
        .unwrap();
    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    (dir, store)
}

#[test]
fn seedless_annotatedwith_keyed_and_typed() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .relations(
            None,
            EdgeType::AnnotatedWith,
            RelationDirection::Out,
            Some(NodeType::Function),
            Some(NodeType::Annotation),
            1,
            &QueryFilters {
                scope: Some("de.metas.printing.esb".into()),
                scope_mode: ScopeMode::Inside,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.total, 1);
    assert_eq!(res.edges[0].source.node_type, "function");
    assert_eq!(res.edges[0].target.node_type, "annotation");
    assert_eq!(res.edges[0].source.name, "getNextPrintPackage");
    assert_eq!(res.edges[0].target.name, "Path");
}

#[test]
fn extends_keyed_source_is_subtype() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .relations(
            None,
            EdgeType::Extends,
            RelationDirection::Out,
            Some(NodeType::Class),
            None,
            1,
            &QueryFilters::default(),
        )
        .unwrap();
    assert_eq!(res.total, 1);
    assert_eq!(res.edges[0].source.name, "PRTRestServiceRoute");
    assert_eq!(res.edges[0].target.name, "RouteBuilder");
}

#[test]
fn inventory_type_includes_zeros() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .inventory(InventoryBy::Type, &QueryFilters::default())
        .unwrap();
    let config = res
        .counts
        .iter()
        .find(|c| c.key == "configkey")
        .expect("configkey present");
    assert_eq!(config.count, 0);
    let functions = res.counts.iter().find(|c| c.key == "function").unwrap();
    assert!(functions.count >= 2);
}

#[test]
fn find_import_prefix() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .find(
            Some("import javax*"),
            &QueryFilters {
                node_type: Some(NodeType::Import),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(res.total >= 1);
    assert!(
        res.entities
            .iter()
            .any(|e| e.name.starts_with("import javax"))
    );
}

#[test]
fn find_by_annotation_message_driven() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .find(
            None,
            &QueryFilters {
                annotation_names: Some(vec!["MessageDriven".into()]),
                node_type: Some(NodeType::Class),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.total, 1);
    assert_eq!(res.entities[0].name, "OrderMDB");
}

#[test]
fn find_by_annotation_or_list() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .find(
            None,
            &QueryFilters {
                annotation_names: Some(vec!["MessageDriven".into(), "SessionScoped".into()]),
                node_type: Some(NodeType::Class),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.total, 2);
    let names: HashSet<_> = res.entities.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains("OrderMDB"));
    assert!(names.contains("CartResource"));
}

#[test]
fn find_by_annotation_at_prefix_and_fqn() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let list = parse_annotation_list("@SessionScoped,javax.ejb.MessageDriven");
    let res = q
        .find(
            None,
            &QueryFilters {
                annotation_names: Some(list),
                node_type: Some(NodeType::Class),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.total, 2);
}

#[test]
fn show_attributes_marker_fallback_when_not_indexed() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .find(
            None,
            &QueryFilters {
                annotation_names: Some(vec!["MessageDriven".into()]),
                node_type: Some(NodeType::Class),
                show_attributes: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.total, 1);
    assert_eq!(
        res.entities[0].attributes.as_deref(),
        Some("@MessageDriven")
    );
}

#[test]
fn show_attributes_attaches_from_index() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    // Resolve OrderMDB id from a plain find first.
    let base = q
        .find(
            None,
            &QueryFilters {
                annotation_names: Some(vec!["MessageDriven".into()]),
                node_type: Some(NodeType::Class),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(base.total, 1);
    let id = base.entities[0].id.clone();
    let mut idx = HashMap::new();
    idx.insert(
        format!("{id}\0MessageDriven"),
        "(mappedName=\"jms/orders\")".into(),
    );
    let res = q
        .find(
            None,
            &QueryFilters {
                annotation_names: Some(vec!["MessageDriven".into()]),
                node_type: Some(NodeType::Class),
                show_attributes: true,
                annotation_arg_index: Some(idx),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        res.entities[0]
            .attributes
            .as_deref()
            .unwrap_or("")
            .contains("jms/orders")
    );
}

#[test]
fn inventory_import_prefix_census() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .inventory(InventoryBy::ImportPrefix, &QueryFilters::default())
        .unwrap();
    assert_eq!(res.by, "import-prefix");
    let keys: HashMap<_, _> = res
        .counts
        .iter()
        .map(|c| (c.key.as_str(), c.count))
        .collect();
    assert!(keys.get("javax.ws").copied().unwrap_or(0) >= 1);
    assert!(keys.get("javax.ejb").copied().unwrap_or(0) >= 1);
    assert!(keys.get("javax.jms").copied().unwrap_or(0) >= 1);
    assert!(keys.get("org.eclipse").copied().unwrap_or(0) >= 1);
}

#[test]
fn import_package_prefix_heuristic() {
    assert_eq!(
        import_package_prefix("import javax.ejb.MessageDriven;", 2),
        "javax.ejb"
    );
    assert_eq!(
        import_package_prefix("import static org.junit.Assert.*;", 2),
        "org.junit"
    );
    assert_eq!(
        import_package_prefix("com.fasterxml.jackson.databind.ObjectMapper", 2),
        "com.fasterxml"
    );
    assert_eq!(
        import_package_prefix("std::collections::HashMap", 2),
        "std::collections"
    );
    assert_eq!(
        import_package_prefix("use std::collections::HashMap;", 2),
        "std::collections"
    );
    assert_eq!(
        import_package_prefix("github.com/gin-gonic/gin", 2),
        "github.com/gin-gonic"
    );
    assert_eq!(import_package_prefix(r"App\Models\User", 2), r"App\Models");
    assert_eq!(
        import_package_prefix("from fastapi.routing import APIRouter", 2),
        "fastapi.routing"
    );
    assert_eq!(
        import_package_prefix("import { Controller } from '@nestjs/common/http'", 2),
        "@nestjs/common"
    );
    assert_eq!(
        import_package_prefix("using System.Collections.Generic;", 2),
        "System.Collections"
    );
    assert_eq!(import_package_prefix("./relative/mod", 2), "<unknown>");
    assert_eq!(import_package_prefix("self::foo", 2), "<unknown>");
    assert_eq!(normalize_annotation_name("#[tokio::main]"), "tokio::main");
    assert_eq!(normalize_annotation_name("[HttpGet(\"/x\")]"), "HttpGet");
    assert_eq!(
        normalize_annotation_name(r"#[App\Attr\Route]"),
        r"App\Attr\Route"
    );
}

#[test]
fn inventory_import_prefix_multi_language() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("graph.snapshot.bin");
    let mut backend = MemoryBackend::new();
    let imports = [
        ("Path", Some("jakarta.ws.rs.Path"), "src/A.kt", "jakarta.ws"),
        (
            "HashMap",
            Some("std::collections::HashMap"),
            "src/a.rs",
            "std::collections",
        ),
        (
            "gin",
            Some("github.com/gin-gonic/gin"),
            "src/a.go",
            "github.com/gin-gonic",
        ),
        ("User", Some(r"App\Models\User"), "src/a.php", r"App\Models"),
        (
            "from fastapi.routing import APIRouter",
            None,
            "src/a.py",
            "fastapi.routing",
        ),
        (
            "fastapi.routing:APIRouter",
            None,
            "src/b.py",
            "fastapi.routing",
        ),
        ("fastapi:FastAPI", None, "src/c.py", "fastapi"),
        (
            "import { Controller } from '@nestjs/common/http'",
            None,
            "src/a.ts",
            "@nestjs/common",
        ),
        (
            "@nestjs/common:Controller",
            None,
            "src/b.ts",
            "@nestjs/common",
        ),
        ("path:* as path", None, "src/c.ts", "path"),
        ("using System.Net.Http;", None, "src/a.cs", "System.Net"),
        (
            "global using Microsoft.AspNetCore.Mvc;",
            None,
            "src/b.cs",
            "Microsoft.AspNetCore",
        ),
        ("import javax.ws.rs.Path;", None, "src/a.java", "javax.ws"),
    ];
    for (name, qn, file, _) in imports {
        let mut n = Node::new(NodeType::Import, name).with_file_path(file);
        if let Some(q) = qn {
            n = n.with_qualified_name(q);
        }
        backend.insert_node(n).unwrap();
    }
    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);
    let res = q
        .inventory(InventoryBy::ImportPrefix, &QueryFilters::default())
        .unwrap();
    let keys: HashSet<_> = res.counts.iter().map(|c| c.key.as_str()).collect();
    for (_, _, _, expect) in imports {
        assert!(
            keys.contains(expect),
            "missing prefix {expect}; got {keys:?}"
        );
    }
}

#[test]
fn find_annotation_cross_language_wrappers() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("graph.snapshot.bin");
    let mut backend = MemoryBackend::new();
    let rust_fn = Node::new(NodeType::Function, "boot")
        .with_qualified_name("app::boot")
        .with_file_path("src/main.rs");
    let rust_ann = Node::new(NodeType::Annotation, "main")
        .with_qualified_name("tokio::main")
        .with_file_path("<external>");
    let csharp_fn = Node::new(NodeType::Function, "Get")
        .with_qualified_name("Controllers.UsersController.Get")
        .with_file_path("UsersController.cs");
    let csharp_ann = Node::new(NodeType::Annotation, "HttpGet").with_file_path("<external>");
    let php_cls = Node::new(NodeType::Class, "CartController")
        .with_qualified_name(r"App\Controller\CartController")
        .with_file_path("CartController.php");
    let php_ann = Node::new(NodeType::Annotation, "Route")
        .with_qualified_name(r"App\Attr\Route")
        .with_file_path("<external>");
    let rid = rust_fn.id;
    let cid = csharp_fn.id;
    let pid = php_cls.id;
    let ra = rust_ann.id;
    let ca = csharp_ann.id;
    let pa = php_ann.id;
    backend.insert_node(rust_fn).unwrap();
    backend.insert_node(rust_ann).unwrap();
    backend.insert_node(csharp_fn).unwrap();
    backend.insert_node(csharp_ann).unwrap();
    backend.insert_node(php_cls).unwrap();
    backend.insert_node(php_ann).unwrap();
    backend
        .insert_edge(Edge::new(rid, ra, EdgeType::AnnotatedWith))
        .unwrap();
    backend
        .insert_edge(Edge::new(cid, ca, EdgeType::AnnotatedWith))
        .unwrap();
    backend
        .insert_edge(Edge::new(pid, pa, EdgeType::AnnotatedWith))
        .unwrap();
    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);
    let list = parse_annotation_list("#[tokio::main],[HttpGet],#[App\\Attr\\Route]");
    let res = q
        .find(
            None,
            &QueryFilters {
                annotation_names: Some(list),
                show_attributes: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.total, 3);
    let attrs: Vec<_> = res
        .entities
        .iter()
        .filter_map(|e| e.attributes.as_deref())
        .collect();
    assert!(attrs.iter().any(|a| a.contains("@main")));
    assert!(attrs.iter().any(|a| a.contains("@HttpGet")));
    assert!(attrs.iter().any(|a| a.contains("@Route")));

    // Qualified annotation query must not match a different namespace with the same tail name.
    let wrong_ns = q
        .find(
            None,
            &QueryFilters {
                annotation_names: Some(parse_annotation_list(" #[other::main] ")),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(wrong_ns.total, 0);
}

#[test]
fn callers_aggregates_enum_members() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("graph.snapshot.bin");
    let mut backend = MemoryBackend::new();
    let en = Node::new(NodeType::Enum, "Status")
        .with_qualified_name("app::Status")
        .with_file_path("src/status.rs");
    let parse = Node::new(NodeType::Function, "parse")
        .with_qualified_name("app::Status::parse")
        .with_file_path("src/status.rs");
    let caller = Node::new(NodeType::Function, "run")
        .with_qualified_name("app::run")
        .with_file_path("src/main.rs");
    let eid = en.id;
    let pid = parse.id;
    let cid = caller.id;
    backend.insert_node(en).unwrap();
    backend.insert_node(parse).unwrap();
    backend.insert_node(caller).unwrap();
    backend
        .insert_edge(Edge::new(cid, pid, EdgeType::Calls))
        .unwrap();
    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);
    let res = q
        .call_neighbors("Status", true, 1, &QueryFilters::default())
        .unwrap();
    assert_eq!(res.returned, 1);
    assert_eq!(res.neighbors[0].name, "run");
    assert_eq!(eid, store.find_nodes_by_name("Status").unwrap()[0].id);
}

#[test]
fn find_mdb_suffix_glob() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .find(
            Some("*MDB*"),
            &QueryFilters {
                node_type: Some(NodeType::Class),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.total, 1);
    assert_eq!(res.entities[0].name, "OrderMDB");
}

#[test]
fn callers_depth_one() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .call_neighbors("getNextPrintPackage", true, 1, &QueryFilters::default())
        .unwrap();
    assert_eq!(res.returned, 1);
    assert_eq!(res.neighbors[0].name, "handle");
}

#[test]
fn seedless_calls_dedupes_with_occurrences() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("graph.snapshot.bin");
    let mut backend = MemoryBackend::new();
    let a = Node::new(NodeType::Function, "assumeNotEmpty")
        .with_file_path("Check.java")
        .with_location(290, 300);
    let b = Node::new(NodeType::Function, "assume")
        .with_file_path("Check.java")
        .with_location(138, 150);
    let a_id = a.id;
    let b_id = b.id;
    backend.insert_node(a).unwrap();
    backend.insert_node(b).unwrap();
    for _ in 0..4 {
        backend
            .insert_edge(Edge::new(a_id, b_id, EdgeType::Calls))
            .unwrap();
    }
    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);
    let res = q
        .relations(
            None,
            EdgeType::Calls,
            RelationDirection::Out,
            None,
            None,
            1,
            &QueryFilters::default(),
        )
        .unwrap();
    assert_eq!(res.total, 1, "distinct relationships");
    assert_eq!(res.returned, 1);
    // Columnar write collapses identical (from,to,type) rows (INV-2); multiplicity
    // is not retained on disk. Aggregation still reports one occurrence per row.
    assert_eq!(res.edges[0].occurrences, 1);
    assert_eq!(res.schema_version, STRUCTURED_QUERY_SCHEMA_VERSION);
    assert_eq!(res.edges[0].source.name, "assumeNotEmpty");
    assert_eq!(res.edges[0].target.name, "assume");
}

#[test]
fn ambiguous_symbol_includes_candidates() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("graph.snapshot.bin");
    let mut backend = MemoryBackend::new();
    let a = Node::new(NodeType::Function, "assume")
        .with_file_path("A.java")
        .with_location(10, 20);
    let b = Node::new(NodeType::Function, "assume")
        .with_file_path("B.java")
        .with_location(30, 40);
    backend.insert_node(a).unwrap();
    backend.insert_node(b).unwrap();
    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);
    let err = q
        .resolve_symbol("assume", &QueryFilters::default())
        .unwrap_err();
    match err {
        Error::AmbiguousSymbol {
            count, candidates, ..
        } => {
            assert_eq!(count, 2);
            assert_eq!(candidates.len(), 2);
            assert!(
                candidates
                    .iter()
                    .any(|c| c.file.as_deref() == Some("A.java"))
            );
        }
        other => panic!("expected AmbiguousSymbol, got {other:?}"),
    }
    let ok = q
        .resolve_symbol(
            "assume",
            &QueryFilters {
                line: Some(30),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(ok.start_line, Some(30));
}

#[test]
fn inventory_edge_distinct_matches_relations_total() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("graph.snapshot.bin");
    let mut backend = MemoryBackend::new();
    let a = Node::new(NodeType::Function, "assumeNotEmpty")
        .with_file_path("Check.java")
        .with_location(290, 300);
    let b = Node::new(NodeType::Function, "assume")
        .with_file_path("Check.java")
        .with_location(138, 150);
    let a_id = a.id;
    let b_id = b.id;
    backend.insert_node(a).unwrap();
    backend.insert_node(b).unwrap();
    for _ in 0..4 {
        backend
            .insert_edge(Edge::new(a_id, b_id, EdgeType::Calls))
            .unwrap();
    }
    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);
    let inv = q
        .inventory(InventoryBy::Edge, &QueryFilters::default())
        .unwrap();
    let calls = inv
        .counts
        .iter()
        .find(|c| c.key == "calls")
        .expect("calls bucket");
    assert_eq!(calls.count, 1, "distinct relationships");
    // Writer dedupes identical edges; on-disk occurrences == distinct count.
    assert_eq!(calls.occurrences, Some(1));
    let rel = q
        .relations(
            None,
            EdgeType::Calls,
            RelationDirection::Out,
            None,
            None,
            1,
            &QueryFilters::default(),
        )
        .unwrap();
    assert_eq!(rel.total, calls.count);
    assert_eq!(rel.edges[0].occurrences, calls.occurrences.unwrap());
}

#[test]
fn glob_contains() {
    assert!(glob_match("*Service*", "PRTRestServiceRoute"));
    assert!(!glob_match("*Service*", "Path"));
}

#[test]
fn normalize_scope_separators() {
    assert_eq!(normalize_scope_key(r"App\Http"), "App/Http");
    assert_eq!(normalize_scope_key("App.Http"), "App/Http");
    assert_eq!(normalize_scope_key("App/Http"), "App/Http");
}

#[test]
fn normalize_file_basename_glob() {
    assert_eq!(
        normalize_file_glob("PRTRestServiceRoute.java"),
        "*PRTRestServiceRoute.java"
    );
    assert_eq!(
        normalize_file_glob("*/printing/**/*.java"),
        "*/printing/**/*.java"
    );
    assert_eq!(normalize_file_glob("*Route.java"), "*Route.java");
}

#[test]
fn scope_falls_back_to_file_path_when_qn_absent() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();
    let n = Node::new(NodeType::Function, "ServeHTTP").with_file_path("/tmp/pkg/util/handler.go");
    // No qualified_name — Go/TS style.
    backend.insert_node(n).unwrap();
    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);
    let hit = q
        .find(
            Some("ServeHTTP"),
            &QueryFilters {
                scope: Some("pkg/util".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(hit.total, 1);
    let miss = q
        .find(
            Some("ServeHTTP"),
            &QueryFilters {
                scope: Some("pkg/other".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(miss.total, 0);
}

#[test]
fn scope_php_backslash_matches_slash_qn() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();
    let n = Node::new(NodeType::Class, "Controller")
        .with_qualified_name(r"App\Http\Controllers\Controller");
    backend.insert_node(n).unwrap();
    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);
    let hit = q
        .find(
            Some("Controller"),
            &QueryFilters {
                scope: Some("App/Http".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(hit.total, 1);
}

#[test]
fn file_filter_accepts_basename() {
    let (_dir, store) = sample_store();
    let q = StructuredQuery::new(&store);
    let res = q
        .find(
            Some("*Service*"),
            &QueryFilters {
                file_glob: Some("PRTRestServiceRoute.java".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.total, 1);
    assert_eq!(res.entities[0].name, "PRTRestServiceRoute");
}

#[test]
fn reject_unknown_edge_and_type() {
    assert!(parse_edge_type("not_a_real_edge").is_err());
    assert!(parse_node_type("not_a_type").is_err());
    assert!(parse_edge_type("annotatedwith").is_ok());
    assert!(parse_node_type("import").is_ok());
}

#[test]
fn class_vs_init_disambiguation_and_class_level_callers() {
    use crate::schema::Edge;
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let cls = Node::new(NodeType::Class, "ShoppingCartService")
        .with_qualified_name("com.acme.ShoppingCartService")
        .with_file_path("src/ShoppingCartService.java");
    let cls_id = cls.id;
    backend.insert_node(cls).unwrap();

    let ctor = Node::new(NodeType::Function, "ShoppingCartService")
        .with_qualified_name("com.acme.ShoppingCartService.<init>")
        .with_file_path("src/ShoppingCartService.java");
    backend.insert_node(ctor).unwrap();

    let method = Node::new(NodeType::Function, "getCart")
        .with_qualified_name("com.acme.ShoppingCartService.getCart")
        .with_file_path("src/ShoppingCartService.java");
    let method_id = method.id;
    backend.insert_node(method).unwrap();

    let caller_fn = Node::new(NodeType::Function, "checkout")
        .with_qualified_name("com.acme.CartEndpoint.checkout")
        .with_file_path("src/CartEndpoint.java");
    let caller_id = caller_fn.id;
    backend.insert_node(caller_fn).unwrap();

    backend
        .insert_edge(Edge::new(caller_id, method_id, EdgeType::Calls))
        .unwrap();

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    let res = q
        .call_neighbors("ShoppingCartService", true, 2, &QueryFilters::default())
        .unwrap();
    assert_eq!(res.target.id, cls_id.to_string());
    assert_eq!(res.total, 1);
    assert_eq!(res.neighbors[0].name, "checkout");
}

#[test]
fn import_prefix_inventory_filters_markdown_and_unknown() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let valid =
        Node::new(NodeType::Import, "javax.ejb.Stateless").with_file_path("src/Service.java");
    backend.insert_node(valid).unwrap();

    let bogus_md = Node::new(NodeType::Import, "this repository (`target/coolstore.war`)")
        .with_file_path("README.md");
    backend.insert_node(bogus_md).unwrap();

    let bogus_unknown = Node::new(NodeType::Import, "<unknown>").with_file_path("src/app.js");
    backend.insert_node(bogus_unknown).unwrap();

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);
    let inv = q
        .inventory(InventoryBy::ImportPrefix, &QueryFilters::default())
        .unwrap();
    assert_eq!(inv.counts.len(), 1);
    assert_eq!(inv.counts[0].key, "javax.ejb");
}

#[test]
fn callers_scope_inside_and_outside_partition_neighbors_without_rejecting_seed() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let callee = Node::new(NodeType::Function, "save")
        .with_qualified_name("com.acme.repo.OrderRepo.save")
        .with_file_path("src/repo/OrderRepo.java");
    let callee_id = callee.id;
    backend.insert_node(callee).unwrap();

    let inside_caller = Node::new(NodeType::Function, "saveAll")
        .with_qualified_name("com.acme.repo.OrderRepo.saveAll")
        .with_file_path("src/repo/OrderRepo.java");
    let inside_id = inside_caller.id;
    backend.insert_node(inside_caller).unwrap();

    let outside_caller = Node::new(NodeType::Function, "checkout")
        .with_qualified_name("com.acme.web.OrderController.checkout")
        .with_file_path("src/web/OrderController.java");
    let outside_id = outside_caller.id;
    backend.insert_node(outside_caller).unwrap();

    backend
        .insert_edge(Edge::new(inside_id, callee_id, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(outside_id, callee_id, EdgeType::Calls))
        .unwrap();

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    let ins = q
        .call_neighbors(
            "save",
            true,
            1,
            &QueryFilters {
                file_glob: Some("src/repo/OrderRepo.java".into()),
                scope: Some("com.acme.repo".into()),
                scope_mode: ScopeMode::Inside,
                ..Default::default()
            },
        )
        .unwrap();
    let out = q
        .call_neighbors(
            "save",
            true,
            1,
            &QueryFilters {
                file_glob: Some("src/repo/OrderRepo.java".into()),
                scope: Some("com.acme.repo".into()),
                scope_mode: ScopeMode::Outside,
                ..Default::default()
            },
        )
        .unwrap();

    assert_eq!(ins.neighbors.len(), 1);
    assert_eq!(ins.neighbors[0].name, "saveAll");
    assert_eq!(out.neighbors.len(), 1);
    assert_eq!(out.neighbors[0].name, "checkout");
}

#[test]
fn find_import_scope_falls_back_to_file_path_and_excludes_siblings() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let in_scope = Node::new(NodeType::Import, "Node")
        .with_qualified_name("rgctl_graph::schema::Node")
        .with_file_path("/abs/repo/crates/rgctl-semantic/src/type_inference.rs");
    let sibling = Node::new(NodeType::Import, "Edge")
        .with_qualified_name("rgctl_graph::schema::Edge")
        .with_file_path("/abs/repo/crates/rgctl-semantic-extra/src/lib.rs");
    let other_crate = Node::new(NodeType::Import, "Graph")
        .with_qualified_name("rgctl_graph::schema::Graph")
        .with_file_path("/abs/repo/crates/rgctl-graph/src/lib.rs");
    backend.insert_node(in_scope).unwrap();
    backend.insert_node(sibling).unwrap();
    backend.insert_node(other_crate).unwrap();

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    // Hot-scan path (no pattern)
    let no_pat = q
        .find(
            None,
            &QueryFilters {
                node_type: Some(NodeType::Import),
                scope: Some("crates/rgctl-semantic".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(no_pat.total, 1);
    assert_eq!(no_pat.entities[0].name, "Node");

    // Pattern path (indexed / import scan) must agree with hot-scan
    let with_pat = q
        .find(
            Some("rgctl_graph"),
            &QueryFilters {
                node_type: Some(NodeType::Import),
                scope: Some("crates/rgctl-semantic".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(with_pat.total, 1);
    assert_eq!(with_pat.entities[0].name, "Node");
}

#[test]
fn find_import_matches_namespace_prefix_aliases_and_globs() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let deep = Node::new(NodeType::Import, "run")
        .with_qualified_name("rgctl_pipeline::runner::run")
        .with_file_path("src/a.rs");
    let alias = Node::new(NodeType::Import, "pipeline")
        .with_qualified_name("rgctl_pipeline")
        .with_file_path("src/lib.rs");
    let wildcard = Node::new(NodeType::Import, "*")
        .with_qualified_name("rgctl_pipeline::prelude::*")
        .with_file_path("src/b.rs");
    let similar_prefix = Node::new(NodeType::Import, "x")
        .with_qualified_name("rgctl_pipeline_extra::x")
        .with_file_path("src/c.rs");
    let java_imp = Node::new(NodeType::Import, "Entity")
        .with_qualified_name("javax.persistence.Entity")
        .with_file_path("src/A.java");
    let ts_imp = Node::new(NodeType::Import, "Controller")
        .with_qualified_name("@scope/pkg/http")
        .with_file_path("src/a.ts");

    for n in [deep, alias, wildcard, similar_prefix, java_imp, ts_imp] {
        backend.insert_node(n).unwrap();
    }

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    let by_crate = q
        .find(
            Some("rgctl_pipeline"),
            &QueryFilters {
                node_type: Some(NodeType::Import),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(by_crate.total, 3, "{:?}", by_crate.entities);

    let by_alias = q
        .find(
            Some("pipeline"),
            &QueryFilters {
                node_type: Some(NodeType::Import),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(by_alias.total, 1);
    assert_eq!(
        by_alias.entities[0].qualified_name.as_deref(),
        Some("rgctl_pipeline")
    );

    let by_java = q
        .find(
            Some("javax.persistence"),
            &QueryFilters {
                node_type: Some(NodeType::Import),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(by_java.total, 1);

    let by_ts = q
        .find(
            Some("@scope/pkg"),
            &QueryFilters {
                node_type: Some(NodeType::Import),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(by_ts.total, 1);

    // --exact requires exact match on name or qualified_name (excludes deep paths)
    let exact = q
        .find(
            Some("rgctl_pipeline"),
            &QueryFilters {
                node_type: Some(NodeType::Import),
                exact: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(exact.total, 1);
    assert_eq!(exact.entities[0].name, "pipeline");
}

#[test]
fn callers_excludes_import_nodes_by_default_avoiding_ambiguity() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let def = Node::new(NodeType::Function, "run_query")
        .with_qualified_name("rgctl_service::query::run_query")
        .with_file_path("crates/rgctl-service/src/query.rs")
        .with_location(10, 30);
    let def_id = def.id;
    let imp1 = Node::new(NodeType::Import, "run_query")
        .with_qualified_name("rgctl_service::query::run_query")
        .with_file_path("src/cli/query.rs")
        .with_location(3, 3);
    let imp2 = Node::new(NodeType::Import, "run_query")
        .with_qualified_name("rgctl_service::query::run_query")
        .with_file_path("src/serve/mod.rs")
        .with_location(5, 5);
    let caller = Node::new(NodeType::Function, "handle_query")
        .with_qualified_name("cli::query::handle_query")
        .with_file_path("src/cli/query.rs")
        .with_location(20, 40);
    let caller_id = caller.id;

    backend.insert_node(def).unwrap();
    backend.insert_node(imp1).unwrap();
    backend.insert_node(imp2).unwrap();
    backend.insert_node(caller).unwrap();
    backend
        .insert_edge(Edge::new(caller_id, def_id, EdgeType::Calls))
        .unwrap();

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    let res = q
        .call_neighbors("run_query", true, 1, &QueryFilters::default())
        .unwrap();
    assert_eq!(res.target.id, def_id.to_string());
    assert_eq!(res.target.node_type, "function");
    assert_eq!(res.total, 1);
    assert_eq!(res.neighbors[0].name, "handle_query");
}

#[test]
fn callers_module_excludes_unrelated_bare_name_collisions_and_includes_direct_consumers() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let module = Node::new(NodeType::Module, "override_resolution")
        .with_qualified_name("override_resolution")
        .with_file_path("/repo/crates/rgctl-graph/src/lib.rs");
    let mod_id = module.id;

    let mod_fn = Node::new(NodeType::Function, "build")
        .with_qualified_name("override_resolution::OverrideResolver::build")
        .with_file_path("/repo/crates/rgctl-graph/src/override_resolution.rs");
    let mod_fn_id = mod_fn.id;

    let genuine_caller = Node::new(NodeType::Function, "init_resolver")
        .with_qualified_name("dispatch::init_resolver")
        .with_file_path("/repo/crates/rgctl-extraction/src/dispatch.rs");
    let genuine_caller_id = genuine_caller.id;

    let direct_consumer = Node::new(NodeType::Import, "override_resolution")
        .with_qualified_name("rgctl_graph::override_resolution")
        .with_file_path("/repo/crates/rgctl-extraction/src/lib.rs");
    let direct_consumer_id = direct_consumer.id;

    // Unrelated crate with a colliding module name/function should NEVER leak into callers.
    let unrelated_fn = Node::new(NodeType::Function, "build")
        .with_qualified_name("override_resolution::OtherBuilder::build")
        .with_file_path("/repo/crates/other-crate/src/other.rs");
    let unrelated_fn_id = unrelated_fn.id;

    let unrelated_caller = Node::new(NodeType::Function, "unrelated_entry")
        .with_qualified_name("other::unrelated_entry")
        .with_file_path("/repo/crates/other-crate/src/main.rs");
    let unrelated_caller_id = unrelated_caller.id;

    for n in [
        module,
        mod_fn,
        genuine_caller,
        direct_consumer,
        unrelated_fn,
        unrelated_caller,
    ] {
        backend.insert_node(n).unwrap();
    }
    backend
        .insert_edge(Edge::new(genuine_caller_id, mod_fn_id, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(direct_consumer_id, mod_id, EdgeType::Uses))
        .unwrap();
    backend
        .insert_edge(Edge::new(
            unrelated_caller_id,
            unrelated_fn_id,
            EdgeType::Calls,
        ))
        .unwrap();

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    let res = q
        .call_neighbors("override_resolution", true, 1, &QueryFilters::default())
        .unwrap();
    let names: HashSet<_> = res.neighbors.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains("init_resolver"), "{names:?}");
    assert!(names.contains("override_resolution"), "{names:?}");
    assert!(
        !names.contains("unrelated_entry"),
        "unrelated crate caller leaked into module callers: {names:?}"
    );
}

#[test]
fn callers_include_untyped_method_matches_opt_in() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let target = Node::new(NodeType::Function, "analyze_with_policy")
        .with_qualified_name("blast::Engine::analyze_with_policy")
        .with_file_path("crates/a/src/blast.rs");
    let target_id = target.id;

    let sibling = Node::new(NodeType::Function, "analyze_with_policy")
        .with_qualified_name("taint::Analyzer::analyze_with_policy")
        .with_file_path("crates/a/src/taint.rs");
    let sibling_id = sibling.id;

    let direct_caller = Node::new(NodeType::Function, "run_check")
        .with_qualified_name("cli::run_check")
        .with_file_path("src/cli/check.rs");
    let direct_caller_id = direct_caller.id;

    let other_caller = Node::new(NodeType::Function, "run_taint")
        .with_qualified_name("cli::run_taint")
        .with_file_path("src/cli/taint.rs");
    let other_caller_id = other_caller.id;

    for n in [target, sibling, direct_caller, other_caller] {
        backend.insert_node(n).unwrap();
    }
    backend
        .insert_edge(Edge::new(direct_caller_id, target_id, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(other_caller_id, sibling_id, EdgeType::Calls))
        .unwrap();

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    let default_res = q
        .call_neighbors(
            "analyze_with_policy",
            true,
            1,
            &QueryFilters {
                file_glob: Some("crates/a/src/blast.rs".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(default_res.total, 1);
    assert!(default_res.untyped_method_matches.is_none());

    let opt_in = q
        .call_neighbors(
            "analyze_with_policy",
            true,
            1,
            &QueryFilters {
                file_glob: Some("crates/a/src/blast.rs".into()),
                include_untyped_method_matches: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(opt_in.total, 1);
    let extra = opt_in.untyped_method_matches.expect("opt-in matches");
    assert_eq!(extra.len(), 1);
    assert_eq!(extra[0].name, "run_taint");
}

#[test]
fn refs_returns_references_uses_instantiates_and_filters_by_edge_and_scope() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let target = Node::new(NodeType::Struct, "QueryArgs")
        .with_qualified_name("query::QueryArgs")
        .with_file_path("/repo/crates/rgctl-service/src/query.rs")
        .with_location(12, 20);
    let target_id = target.id;

    let ref_fn = Node::new(NodeType::Function, "api_query")
        .with_qualified_name("cli::http_serve::api_query")
        .with_file_path("/repo/src/cli/http_serve.rs")
        .with_location(660, 680);
    let ref_fn_id = ref_fn.id;

    let test_fn = Node::new(NodeType::Function, "test_query_args")
        .with_qualified_name("tests::test_query_args")
        .with_file_path("/repo/tests/cli_contracts/query.rs")
        .with_location(15, 30);
    let test_fn_id = test_fn.id;

    let imp = Node::new(NodeType::Import, "QueryArgs")
        .with_qualified_name("rgctl_service::query::QueryArgs")
        .with_file_path("/repo/src/cli/http_serve.rs")
        .with_location(5, 5);
    let imp_id = imp.id;

    for n in [target, ref_fn, test_fn, imp] {
        backend.insert_node(n).unwrap();
    }
    backend
        .insert_edge(Edge::new(ref_fn_id, target_id, EdgeType::References))
        .unwrap();
    backend
        .insert_edge(Edge::new(test_fn_id, target_id, EdgeType::Instantiates))
        .unwrap();
    backend
        .insert_edge(Edge::new(imp_id, target_id, EdgeType::Uses))
        .unwrap();

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    // Default resolves QueryArgs (excluding Import seed) and returns all 3 incoming usages
    let all = q
        .refs(
            "QueryArgs",
            RefsEdgeFilter::Default,
            &QueryFilters::default(),
        )
        .unwrap();
    assert_eq!(all.target.id, target_id.to_string());
    assert_eq!(all.total, 3);
    assert_eq!(all.returned, 3);

    // --edge imports filters to Import consumers only
    let imps = q
        .refs(
            "QueryArgs",
            RefsEdgeFilter::Imports,
            &QueryFilters::default(),
        )
        .unwrap();
    assert_eq!(imps.total, 1);
    assert_eq!(imps.references[0].node.node_type, "import");

    // --scope tests filters referencing nodes by path segment
    let scoped = q
        .refs(
            "QueryArgs",
            RefsEdgeFilter::Default,
            &QueryFilters {
                scope: Some("tests/cli_contracts".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(scoped.total, 1);
    assert_eq!(scoped.references[0].node.name, "test_query_args");
}

#[test]
fn relations_dependson_filters_by_dep_scope_from_edge_pad() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let pkg_a = Node::new(NodeType::Module, "crate-a")
        .with_qualified_name("pkg:cargo:crate-a")
        .with_file_path("crates/crate-a/Cargo.toml");
    let pkg_b = Node::new(NodeType::Module, "crate-b")
        .with_qualified_name("pkg:cargo:crate-b")
        .with_file_path("crates/crate-b/Cargo.toml");
    let pkg_c = Node::new(NodeType::Module, "crate-c")
        .with_qualified_name("pkg:cargo:crate-c")
        .with_file_path("crates/crate-c/Cargo.toml");
    let (a_id, b_id, c_id) = (pkg_a.id, pkg_b.id, pkg_c.id);
    backend.insert_node(pkg_a).unwrap();
    backend.insert_node(pkg_b).unwrap();
    backend.insert_node(pkg_c).unwrap();

    backend
        .insert_edge(
            Edge::new(a_id, b_id, EdgeType::DependsOn)
                .with_property("scope".into(), "runtime".into()),
        )
        .unwrap();
    backend
        .insert_edge(
            Edge::new(a_id, c_id, EdgeType::DependsOn).with_property("scope".into(), "dev".into()),
        )
        .unwrap();

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    let runtime = q
        .relations(
            None,
            EdgeType::DependsOn,
            RelationDirection::Out,
            Some(NodeType::Module),
            Some(NodeType::Module),
            1,
            &QueryFilters {
                dep_scope: Some(DepScopeFilter::Runtime),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(runtime.total, 1);
    assert_eq!(runtime.edges[0].target.name, "crate-b");
    assert_eq!(runtime.edges[0].dep_scope.as_deref(), Some("runtime"));

    let dev = q
        .relations(
            None,
            EdgeType::DependsOn,
            RelationDirection::Out,
            Some(NodeType::Module),
            Some(NodeType::Module),
            1,
            &QueryFilters {
                dep_scope: Some(DepScopeFilter::Dev),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(dev.total, 1);
    assert_eq!(dev.edges[0].target.name, "crate-c");
    assert_eq!(dev.edges[0].dep_scope.as_deref(), Some("dev"));
}

#[test]
fn relations_group_by_module_dir_file_and_cycle_detection() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let fa = Node::new(NodeType::Function, "f_a")
        .with_qualified_name("a::f_a")
        .with_file_path("/repo/crates/rgctl-analysis/src/a.rs");
    let fa2 = Node::new(NodeType::Function, "f_a2")
        .with_qualified_name("a::f_a2")
        .with_file_path("/repo/crates/rgctl-analysis/src/a.rs");
    let fb = Node::new(NodeType::Function, "f_b")
        .with_qualified_name("b::f_b")
        .with_file_path("/repo/crates/rgctl-analysis/src/b.rs");
    let fc = Node::new(NodeType::Function, "f_c")
        .with_qualified_name("sub::c::f_c")
        .with_file_path("/repo/crates/rgctl-analysis/src/sub/c.rs");
    let other = Node::new(NodeType::Function, "other_fn")
        .with_qualified_name("other::other_fn")
        .with_file_path("/repo/crates/other/src/lib.rs");

    let (a1, a2, b1, c1, o1) = (fa.id, fa2.id, fb.id, fc.id, other.id);
    for n in [fa, fa2, fb, fc, other] {
        backend.insert_node(n).unwrap();
    }
    // Self-loop in module `a` (must be excluded from grouped output)
    backend
        .insert_edge(Edge::new(a1, a2, EdgeType::Calls))
        .unwrap();
    // Mutual cycle: a <-> b (2 edges a->b, 1 edge b->a)
    backend
        .insert_edge(Edge::new(a1, b1, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(a2, b1, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(b1, a1, EdgeType::Calls))
        .unwrap();
    // One-way: b -> sub/c
    backend
        .insert_edge(Edge::new(b1, c1, EdgeType::Calls))
        .unwrap();
    // Out-of-scope edge
    backend
        .insert_edge(Edge::new(o1, a1, EdgeType::Calls))
        .unwrap();

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    let grouped = q
        .relations(
            None,
            EdgeType::Calls,
            RelationDirection::Out,
            None,
            None,
            1,
            &QueryFilters {
                scope: Some("crates/rgctl-analysis/src".into()),
                group_by: Some(RelationGroupBy::Module),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(grouped.group_by.as_deref(), Some("module"));
    assert!(grouped.edges.is_empty());
    let groups = grouped.groups.as_ref().expect("groups present");
    assert_eq!(groups.len(), 3, "{groups:?}");
    // Top bucket is a -> b with count 2
    assert_eq!(groups[0].source, "crates/rgctl-analysis/src/a");
    assert_eq!(groups[0].target, "crates/rgctl-analysis/src/b");
    assert_eq!(groups[0].count, 2);

    let cycles = grouped.cycles.as_ref().expect("cycles present");
    assert_eq!(cycles.len(), 1, "{cycles:?}");
    assert_eq!(cycles[0].a, "crates/rgctl-analysis/src/a");
    assert_eq!(cycles[0].b, "crates/rgctl-analysis/src/b");
    assert_eq!(cycles[0].a_to_b, 2);
    assert_eq!(cycles[0].b_to_a, 1);

    // Group by dir collapses a & b into same dir, leaving only src -> src/sub
    let by_dir = q
        .relations(
            None,
            EdgeType::Calls,
            RelationDirection::Out,
            None,
            None,
            1,
            &QueryFilters {
                scope: Some("crates/rgctl-analysis/src".into()),
                group_by: Some(RelationGroupBy::Dir),
                ..Default::default()
            },
        )
        .unwrap();
    let dir_groups = by_dir.groups.as_ref().expect("dir groups");
    assert_eq!(dir_groups.len(), 1, "{dir_groups:?}");
    assert_eq!(dir_groups[0].source, "crates/rgctl-analysis/src");
    assert_eq!(dir_groups[0].target, "crates/rgctl-analysis/src/sub");
    assert!(by_dir.cycles.as_ref().unwrap().is_empty());

    // Ungrouped relations remain strictly schema v2 without group_by/groups/cycles
    let ungrouped = q
        .relations(
            None,
            EdgeType::Calls,
            RelationDirection::Out,
            None,
            None,
            1,
            &QueryFilters::default(),
        )
        .unwrap();
    assert!(ungrouped.group_by.is_none());
    assert!(ungrouped.groups.is_none());
    assert!(ungrouped.cycles.is_none());
    assert_eq!(ungrouped.total, 6);
}

#[test]
fn inventory_by_crate_and_dir_separates_prod_and_test_loc() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    let prod_a = Node::new(NodeType::File, "/repo/crates/foo/src/lib.rs")
        .with_file_path("/repo/crates/foo/src/lib.rs")
        .with_location(1, 100);
    let test_a = Node::new(NodeType::File, "/repo/crates/foo/src/tests/lib_tests.rs")
        .with_file_path("/repo/crates/foo/src/tests/lib_tests.rs")
        .with_location(1, 40);
    let prod_root = Node::new(NodeType::File, "/repo/src/main.rs")
        .with_file_path("/repo/src/main.rs")
        .with_location(1, 60);
    let bench_root = Node::new(NodeType::File, "/repo/benches/perf.rs")
        .with_file_path("/repo/benches/perf.rs")
        .with_location(1, 25);

    for n in [prod_a, test_a, prod_root, bench_root] {
        backend.insert_node(n).unwrap();
    }

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    let by_crate = q
        .inventory(InventoryBy::Crate, &QueryFilters::default())
        .unwrap();
    assert_eq!(by_crate.by, "crate");
    let foo = by_crate
        .counts
        .iter()
        .find(|c| c.key == "foo")
        .expect("foo crate");
    assert_eq!(foo.files, Some(2));
    assert_eq!(foo.loc, Some(140));
    assert_eq!(foo.prod_loc, Some(100));
    assert_eq!(foo.test_loc, Some(40));

    let root = by_crate
        .counts
        .iter()
        .find(|c| c.key == "<root>")
        .expect("root crate");
    assert_eq!(root.files, Some(2));
    assert_eq!(root.loc, Some(85));
    assert_eq!(root.prod_loc, Some(60));
    assert_eq!(root.test_loc, Some(25));

    let by_dir = q
        .inventory(InventoryBy::Dir, &QueryFilters::default())
        .unwrap();
    assert_eq!(by_dir.by, "dir");
    let foo_src = by_dir
        .counts
        .iter()
        .find(|c| c.key == "crates/foo/src")
        .expect("crates/foo/src dir");
    assert_eq!(foo_src.loc, Some(100));
    assert_eq!(foo_src.prod_loc, Some(100));
    assert_eq!(foo_src.test_loc, Some(0));

    // Existing `--by type` omits LOC fields cleanly
    let by_type = q
        .inventory(InventoryBy::Type, &QueryFilters::default())
        .unwrap();
    assert!(
        by_type
            .counts
            .iter()
            .all(|c| c.loc.is_none() && c.files.is_none())
    );
}

#[test]
fn inventory_by_crate_ignores_nested_services_and_leaf_filenames() {
    let mut b = MemoryBackend::new();
    let files = [
        ("/repo/crates/rgctl-graph/src/lib.rs", 200),
        ("/repo/src/main.rs", 50),
        (
            "/repo/rgctl-tests/ecommerce-c/src/services/category_service.c",
            17,
        ),
        ("/repo/rgctl-tests/ecommerce-py/src/services/__init__.py", 3),
        ("/repo/services/billing/src/api.rs", 80),
        ("/repo/services/mod.rs", 6),
    ];
    for (fp, loc) in files {
        let mut n = Node::new(NodeType::File, fp).with_file_path(fp);
        n.start_line = Some(1);
        n.end_line = Some(loc);
        b.insert_node(n).unwrap();
    }

    let tmp = tempfile::TempDir::new().unwrap();
    let snap_path = tmp.path().join("graph.snapshot.bin");
    crate::columnar_snapshot::write_columnar_from_backend(&b, &snap_path).unwrap();
    let store = SnapshotNodeStore::open(&snap_path).unwrap();
    let q = StructuredQuery::new(&store);

    let by_crate = q
        .inventory(InventoryBy::Crate, &QueryFilters::default())
        .unwrap();
    let keys: Vec<&str> = by_crate.counts.iter().map(|c| c.key.as_str()).collect();
    assert!(
        !keys.contains(&"category_service.c")
            && !keys.contains(&"__init__.py")
            && !keys.contains(&"mod.rs"),
        "leaf filenames must never appear as crate buckets: {keys:?}"
    );
    assert!(
        keys.contains(&"rgctl-graph"),
        "expected rgctl-graph: {keys:?}"
    );
    assert!(
        keys.contains(&"billing"),
        "expected billing service: {keys:?}"
    );

    // Single-crate workspace where `common_root` descends into `/repo/crates/alpha/src/`.
    let mut single = MemoryBackend::new();
    for (fp, loc) in [
        ("/single/crates/alpha/src/lib.rs", 40),
        ("/single/crates/alpha/src/util.rs", 20),
    ] {
        let mut n = Node::new(NodeType::File, fp).with_file_path(fp);
        n.start_line = Some(1);
        n.end_line = Some(loc);
        single.insert_node(n).unwrap();
    }
    let snap_single = tmp.path().join("single.snapshot.bin");
    crate::columnar_snapshot::write_columnar_from_backend(&single, &snap_single).unwrap();
    let store_single = SnapshotNodeStore::open(&snap_single).unwrap();
    let q_single = StructuredQuery::new(&store_single);
    let single_crates = q_single
        .inventory(InventoryBy::Crate, &QueryFilters::default())
        .unwrap();
    assert_eq!(single_crates.counts.len(), 1);
    assert_eq!(single_crates.counts[0].key, "alpha");
    assert_eq!(single_crates.counts[0].loc, Some(60));
}

#[test]
fn file_glob_matches_repo_relative_paths_without_leading_star() {
    // Issue #329: repo-relative `--file` globs containing `/` must match stored
    // absolute paths on a `/` segment boundary without requiring a leading `*`.
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    for (name, fp, line) in [
        (
            "go_receiver",
            "/repo/crates/rgctl-lang-go/src/dispatch.rs",
            10,
        ),
        (
            "java_receiver",
            "/repo/crates/rgctl-lang-java/src/plugin.rs",
            20,
        ),
        ("core_receiver", "/repo/crates/rgctl-core/src/lib.rs", 30),
        ("root_receiver", "/repo/src/main.rs", 40),
    ] {
        backend
            .insert_node(
                Node::new(NodeType::Function, name)
                    .with_file_path(fp)
                    .with_location(line, line + 5),
            )
            .unwrap();
    }

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    // Repo-relative directory glob without leading `*`.
    let lang = q
        .find(
            Some("*receiver*"),
            &QueryFilters {
                file_glob: Some("crates/rgctl-lang-*".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let lang_names: Vec<&str> = lang.entities.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(lang_names, vec!["go_receiver", "java_receiver"]);

    // Repo-relative `src/*.rs` glob without leading `*`.
    let src_rs = q
        .find(
            Some("*receiver*"),
            &QueryFilters {
                file_glob: Some("src/*.rs".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(src_rs.total, 4);

    // Absolute pattern must stay anchored at `/`.
    let abs_miss = q
        .find(
            Some("*receiver*"),
            &QueryFilters {
                file_glob: Some("/crates/rgctl-lang-*".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(abs_miss.total, 0);
}

#[test]
fn glob_find_ordering_is_deterministic_before_limit() {
    // Issue #330: glob `find` must sort deterministically before applying `--limit`,
    // never exposing HashMap iteration order.
    let dir = tempdir().unwrap();
    let path = dir.path().join("snap.bin");
    let mut backend = MemoryBackend::new();

    for i in (0..25usize).rev() {
        backend
            .insert_node(
                Node::new(NodeType::Function, format!("fn_receiver_{i:02}"))
                    .with_file_path(format!("/repo/src/mod_{:02}.rs", i % 5))
                    .with_location(10 + i, 15 + i),
            )
            .unwrap();
    }

    write_columnar_from_backend(&backend, &path).unwrap();
    let store = SnapshotNodeStore::open(&path).unwrap();
    let q = StructuredQuery::new(&store);

    let filters = QueryFilters {
        limit: Some(10),
        ..Default::default()
    };
    let first = q.find(Some("*receiver*"), &filters).unwrap();
    assert_eq!(first.total, 25);
    assert_eq!(first.returned, 10);
    let expected: Vec<String> = first.entities.iter().map(|e| e.name.clone()).collect();
    // Sorted by (file_path, start_line, name): mod_00.rs entries come first in line order.
    assert_eq!(
        expected[0], "fn_receiver_00",
        "expected deterministic file+line order, got: {expected:?}"
    );
    for _ in 0..8 {
        let store2 = SnapshotNodeStore::open(&path).unwrap();
        let q2 = StructuredQuery::new(&store2);
        let run = q2.find(Some("*receiver*"), &filters).unwrap();
        let names: Vec<String> = run.entities.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, expected);
    }
}
