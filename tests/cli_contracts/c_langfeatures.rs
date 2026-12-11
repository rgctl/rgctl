//! C extraction-depth contracts on `rgctl-tests/ecommerce-c`.
//!
//! ```bash
//! cargo build --release -p rgctl
//! cargo test --test c_langfeatures -- --nocapture
//! ```

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("rgctl-tests/ecommerce-c")
}

fn bin() -> PathBuf {
    if let Ok(p) = std::env::var("CARGO_BIN_EXE_rgctl") {
        return PathBuf::from(p);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/rgctl")
}

fn ensure_discovered() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let repo = repo();
        assert!(repo.is_dir(), "missing fixture {}", repo.display());
        let _ = std::fs::remove_dir_all(repo.join(".rgctl"));
        let out = Command::new(bin())
            .args(["discover", ".", "-l", "c"])
            .current_dir(&repo)
            .output()
            .expect("run discover");
        assert!(
            out.status.success(),
            "discover failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    });
}

fn query_json(repo: &Path, args: &[&str]) -> Value {
    let out = Command::new(bin())
        .args(["-f", "json"])
        .args(args)
        .current_dir(repo)
        .output()
        .expect("structured query");
    assert!(
        out.status.success(),
        "query failed: {args:?}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

fn edge_count(repo: &Path, rel: &str) -> usize {
    query_json(repo, &["relations", "--edge", rel])
        .get("total")
        .and_then(|c| c.as_u64())
        .expect("edge total") as usize
}

#[test]
fn c_ecommerce_calls_at_least_40() {
    ensure_discovered();
    let n = edge_count(&repo(), "calls");
    assert!(
        n >= 40,
        "expected >= 40 CALLS on ecommerce-c (baseline ~25), got {n}"
    );
}

#[test]
fn c_ecommerce_import_graph_normalized() {
    ensure_discovered();
    use rgctl_graph::{
        SnapshotNodeStore,
        schema::{EdgeType, NodeType},
    };

    let store = SnapshotNodeStore::open(&repo().join(".rgctl/graph.snapshot.bin")).unwrap();
    let mut source_includes = 0;
    store
        .for_each_edge(|from, to, kind| {
            if kind != EdgeType::Uses {
                return Ok(());
            }
            let source = store.get_node(from)?.expect("Uses source");
            let target = store.get_node(to)?.expect("Uses target");
            if source.node_type != NodeType::File
                || !source
                    .file_path
                    .as_deref()
                    .is_some_and(|file| file.ends_with(".c"))
                || target.node_type != NodeType::Import
            {
                return Ok(());
            }
            source_includes += 1;
            // A pooled reference has many source files; ownership is on Uses edges.
            assert!(target.file_path.is_none());
            let name = target.name.as_str();
            assert!(
                !name.is_empty() && !name.contains(['#', '<', '>']),
                "include path should be normalized, got {name:?}"
            );
            Ok(())
        })
        .unwrap();
    assert!(source_includes > 0, "expected .c File→Uses→Import edges");
}
