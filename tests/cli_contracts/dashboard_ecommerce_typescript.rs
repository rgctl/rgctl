//! Dashboard gate — **ecommerce-typescript** test project (CFG/PDG/taint on TypeScript).
//!
//!   cargo test --release --test dashboard_ecommerce_typescript
//!
//! Repo path: `/Users/sshaaf/git/rust/rgctl-tests/ecommerce-typescript`
//! (override: `RGCTL_TYPESCRIPT_REPO`).

use crate::dashboard_harness;

use dashboard_harness::{
    assert_dashboard_bundle_all_analysis, ecommerce_typescript_repo_path, run_discover_all,
};
use rgctl_dashboard::dist_embedded;

const TS_MIN_NODES: u64 = 40;
const TS_MIN_FUNCTIONS: u64 = 20;
const TS_MIN_METANODES: u64 = 1;

#[test]
fn discover_all_writes_typescript_cfg_dashboard_bundle() {
    if !dist_embedded() {
        panic!(
            "dashboard/dist not embedded — run ./scripts/build-dashboard.sh && cargo build --release"
        );
    }

    let repo = ecommerce_typescript_repo_path();
    if !repo.is_dir() {
        eprintln!(
            "skip: typescript test repo not found at {} (set RGCTL_TYPESCRIPT_REPO)",
            repo.display()
        );
        return;
    }

    let output = run_discover_all(&repo, Some("typescript"));
    assert!(
        output.status.success(),
        "discover --all on ecommerce-typescript failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert_dashboard_bundle_all_analysis(&repo, TS_MIN_NODES, TS_MIN_METANODES);

    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(repo.join(".rgctl/dashboard/manifest.json")).unwrap(),
    )
    .unwrap();
    let functions = manifest["metrics"]["function_count"].as_u64().unwrap_or(0);
    assert!(
        functions >= TS_MIN_FUNCTIONS,
        "expected >= {TS_MIN_FUNCTIONS} functions, got {functions}"
    );

    let cfg_index: serde_json::Value = serde_json::from_slice(
        &std::fs::read(repo.join(".rgctl/dashboard/cfg_index.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cfg_index["available"], true);
    assert!(
        cfg_index["function_count"].as_u64().unwrap_or(0) > 0,
        "cfg_index should list analyzed TypeScript functions"
    );

    let calls = manifest["metrics"]["calls_count"].as_u64().unwrap_or(0);
    assert!(
        calls > 0,
        "expected call relations in TypeScript graph, got {calls}"
    );

    eprintln!(
        "ecommerce-typescript OK: {} nodes, {} functions, {} cfg functions, {} calls",
        manifest["graph"]["node_count"], functions, cfg_index["function_count"], calls
    );
}
