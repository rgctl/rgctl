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
