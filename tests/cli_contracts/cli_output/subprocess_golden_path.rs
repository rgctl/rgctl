//! CLI subprocess golden-path tests — Layer 2 (narrow end-to-end regressions).
//!
//! Spawns `CARGO_BIN_EXE_rgctl` against a temp copy of
//! `tests/fixtures/tiny_polyglot_repo`. Uses default graph storage under
//! `{repo}/.rgctl/` (unlike `all_commands_sanity.rs`, which forces `-d sandbox_graph.db`).
//!
//! | Test | Regression guarded |
//! |------|-------------------|
//! | `discover_json_emits_telemetry_on_stdout` | JSON discover = one stdout object, no progress text |
//! | `discover_initializes_tiny_polyglot_repo` | Text discover materializes graph artifacts |
//! | `blast_radius_json_exit_zero_after_discover` | Java v2 target metadata after ingest |
//! | `blast_radius_policy_violation_fails_closed_with_exit_one` | Policy breach → exit 1 + valid JSON |
//! | `blast_radius_fast_path_under_150ms` | T0 SQLite fast path on warm `publishEvent` cache |
//! | `blast_radius_with_slices_populates_handoffs` | `--with-slices` emits non-empty `gatekeeping.handoffs` |
//! | `blast_radius_with_slices_under_30s_after_cfg_discover` | T3 slice path with CFG archive (`br.slice.total_ms`) |
//!
//! Full command matrix: `all_commands_sanity.rs` + `docs/cli-io-sanity-qe.md`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn rgctl_bin() -> PathBuf {
    option_env!("CARGO_BIN_EXE_rgctl")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/rgctl"))
}

fn fixture_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny_polyglot_repo")
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn materialize_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    copy_dir_all(&fixture_root(), dir.path()).expect("copy tiny_polyglot_repo fixture");
    dir
}

fn run_rgctl(repo: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(rgctl_bin());
    cmd.current_dir(repo).arg("-r").arg(repo);
    cmd.args(args);
    cmd.output().expect("spawn rgctl")
}

fn called_order_service_process_id(repo: &Path) -> String {
    let output = run_rgctl(
        repo,
        &[
            "-f",
            "json",
            "find",
            "process",
            "--exact",
            "--type",
            "function",
            "--file",
            "OrderService.java",
        ],
    );
    assert!(output.status.success(), "overload lookup failed");
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let declarations = data["entities"].as_array().expect("overload declarations");
    assert_eq!(
        declarations.len(),
        2,
        "both overloads must survive extraction"
    );
    assert!(declarations.iter().any(|entity| {
        entity["signature"]
            .as_str()
            .is_some_and(|signature| signature.contains("process()"))
    }));
    let called = declarations
        .iter()
        .find(|entity| {
            entity["signature"]
                .as_str()
                .is_some_and(|signature| signature.contains("process(String orderId)"))
        })
        .expect("String overload called by OrderController");
    called["id"]
        .as_str()
        .expect("exact overload UUID")
        .to_owned()
}

#[test]
fn discover_json_emits_telemetry_on_stdout() {
    let dir = materialize_fixture();
    let repo = dir.path();

    let output = run_rgctl(
        repo,
        &["-f", "json", "discover", ".", "--languages", "java,rust"],
    );

    assert!(
        output.status.success(),
        "discover -f json failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("[✓] Indexed"),
        "human progress should not appear on stdout in json mode"
    );

    let doc: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("discover stdout must be valid JSON");
    assert_eq!(doc.get("schema_version").and_then(|v| v.as_u64()), Some(2));
    assert_eq!(
        doc.get("command").and_then(|v| v.as_str()),
        Some("discover")
    );

    let metrics = doc.get("metrics").unwrap().as_object().unwrap();
    assert!(
        metrics
            .get("files_discovered")
            .and_then(|v| v.as_u64())
            .unwrap()
            >= 4
    );
    assert!(
        metrics
            .get("files_indexed")
            .and_then(|v| v.as_u64())
            .unwrap()
            >= 4
    );
    assert!(
        metrics
            .get("nodes_generated")
            .and_then(|v| v.as_u64())
            .unwrap()
            > 0
    );
    assert!(
        metrics
            .get("edges_generated")
            .and_then(|v| v.as_u64())
            .unwrap()
            > 0
    );
    assert!(
        metrics
            .get("duration_ms")
            .and_then(|v| v.as_u64())
            .is_some()
    );
}

#[test]
fn discover_initializes_tiny_polyglot_repo() {
    let dir = materialize_fixture();
    let repo = dir.path();

    let output = run_rgctl(repo, &["discover", ".", "--languages", "java,rust"]);

    assert!(
        output.status.success(),
        "discover failed: status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let graph_db = repo.join(".rgctl/graph.db");
    let snapshot = repo.join(".rgctl/graph.snapshot.bin");
    assert!(
        graph_db.exists() || snapshot.exists(),
        "discover should materialize graph artifacts under .rgctl/"
    );
}

#[test]
fn blast_radius_json_exit_zero_after_discover() {
    let dir = materialize_fixture();
    let repo = dir.path();

    let discover = run_rgctl(repo, &["discover", ".", "--languages", "java,rust"]);
    assert!(discover.status.success(), "discover setup failed");
    let process_id = called_order_service_process_id(repo);

    let output = run_rgctl(
        repo,
        &[
            "-f",
            "json",
            "blast-radius",
            &process_id,
            "--class",
            "OrderService",
        ],
    );

    assert!(
        output.status.success(),
        "blast-radius failed: status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let doc: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("blast-radius stdout must be valid JSON");

    assert_eq!(doc.get("schema_version").and_then(|v| v.as_u64()), Some(2));
    for key in ["target", "metrics", "topology", "gatekeeping"] {
        assert!(doc.get(key).is_some(), "blast-radius JSON missing '{key}'");
    }

    let target = doc.get("target").unwrap().as_object().unwrap();
    assert_eq!(
        target.get("language").and_then(|v| v.as_str()),
        Some("java")
    );
    assert_eq!(
        target.get("canonical_fqn").and_then(|v| v.as_str()),
        Some("OrderService::process")
    );
    assert!(
        target.get("signature").and_then(|v| v.as_str()).is_some(),
        "Java overload should include signature text"
    );
}

#[test]
fn blast_radius_policy_violation_fails_closed_with_exit_one() {
    let dir = materialize_fixture();
    let repo = dir.path();

    let discover = run_rgctl(repo, &["discover", ".", "--languages", "java,rust"]);
    assert!(discover.status.success(), "discover setup failed");
    let process_id = called_order_service_process_id(repo);

    let policy_path = repo.join("strict_policy.json");
    fs::write(&policy_path, r#"{"max_impact_nodes": 0}"#).expect("write policy file");

    let output = run_rgctl(
        repo,
        &[
            "-f",
            "json",
            "blast-radius",
            &process_id,
            "--class",
            "OrderService",
            "--policy-file",
            policy_path.to_str().expect("policy path utf8"),
        ],
    );

    assert_eq!(
        output.status.code(),
        Some(1),
        "policy breach must fail closed with exit code 1; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let doc: serde_json::Value = serde_json::from_str(stdout.trim())
        .expect("violated blast-radius stdout must be valid JSON");
    assert_eq!(
        doc["gatekeeping"]["policy_status"].as_str(),
        Some("VIOLATED")
    );
}

#[test]
fn blast_radius_with_slices_populates_handoffs() {
    let dir = materialize_fixture();
    let repo = dir.path();

    let discover = run_rgctl(repo, &["discover", ".", "--languages", "java,rust"]);
    assert!(discover.status.success(), "discover setup failed");

    let output = run_rgctl(
        repo,
        &[
            "-f",
            "json",
            "blast-radius",
            "publishEvent",
            "--with-slices",
        ],
    );

    assert!(
        output.status.success(),
        "blast-radius --with-slices failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let doc: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim())
            .expect("blast-radius stdout must be valid JSON");
    let handoffs = doc["gatekeeping"]["handoffs"]
        .as_array()
        .expect("handoffs array");
    assert!(!handoffs.is_empty());
    assert_eq!(handoffs[0]["callee"].as_str(), Some("publishEvent"));
}

#[test]
fn blast_radius_with_slices_under_30s_after_cfg_discover() {
    let dir = materialize_fixture();
    let repo = dir.path();

    let discover = run_rgctl(
        repo,
        &["discover", ".", "--languages", "java,rust", "--cfg"],
    );
    assert!(
        discover.status.success(),
        "discover --cfg failed: stderr={}",
        String::from_utf8_lossy(&discover.stderr)
    );
    assert!(
        repo.join(".rgctl/analysis/cfg_pdg.archive.bin").exists(),
        "discover --cfg should write cfg_pdg archive"
    );

    let start = Instant::now();
    let output = run_rgctl(
        repo,
        &[
            "-f",
            "json",
            "blast-radius",
            "publishEvent",
            "--with-slices",
        ],
    );
    let latency = start.elapsed();

    assert!(
        output.status.success(),
        "blast-radius --with-slices failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        latency < Duration::from_secs(30),
        "br.slice.total_ms regression: {latency:?} >= 30s"
    );

    let doc: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim())
            .expect("blast-radius stdout must be valid JSON");
    let handoffs = doc["gatekeeping"]["handoffs"]
        .as_array()
        .expect("handoffs array");
    assert!(!handoffs.is_empty());
}

#[test]
fn blast_radius_fast_path_under_150ms() {
    let dir = materialize_fixture();
    let repo = dir.path();

    let discover = run_rgctl(repo, &["discover", ".", "--languages", "java,rust"]);
    assert!(discover.status.success(), "discover setup failed");

    let start = Instant::now();
    let output = run_rgctl(repo, &["-f", "json", "blast-radius", "publishEvent"]);
    let latency = start.elapsed();

    assert!(
        output.status.success(),
        "blast-radius fast path failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        latency < Duration::from_millis(150),
        "br.query.fast_path_ms regression: {latency:?} >= 150ms"
    );

    let doc: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim())
            .expect("blast-radius stdout must be valid JSON");
    assert_eq!(doc["target"]["symbol"].as_str(), Some("publishEvent"));
    assert!(doc.get("topology").is_some());
}

#[test]
fn check_policy_violation_fails_closed_with_exit_one() {
    let dir = materialize_fixture();
    let repo = dir.path();

    let discover = run_rgctl(repo, &["discover", ".", "--languages", "java,rust"]);
    assert!(discover.status.success(), "discover setup failed");

    let policy_path = repo.join("strict_policy.json");
    fs::write(&policy_path, r#"{"max_impact_nodes": 0}"#).expect("write policy file");

    let output = run_rgctl(
        repo,
        &[
            "-f",
            "json",
            "check",
            "--policy-file",
            policy_path.to_str().expect("policy path utf8"),
        ],
    );

    assert_eq!(
        output.status.code(),
        Some(1),
        "check policy breach must fail closed with exit code 1; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let doc: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("violated check stdout must be valid JSON");
    assert_eq!(doc.get("passed").and_then(|v| v.as_bool()), Some(false));
    let violations = doc["violations"].as_array().expect("violations array");
    assert!(!violations.is_empty());
    assert!(
        violations.iter().any(|v| {
            v.get("symbol")
                .and_then(|s| s.as_str())
                .is_some_and(|s| s == "publishEvent")
        }),
        "expected publishEvent violation, got {violations:?}"
    );
}

fn init_git_repo(dir: &Path) {
    for args in [
        ["init", "-b", "main"],
        ["config", "user.email", "test@example.com"],
        ["config", "user.name", "test"],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("spawn git");
        assert!(out.status.success(), "git {:?} failed", args);
    }
}

fn git_commit_all(dir: &Path, message: &str) {
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git add");
    let out = Command::new("git")
        .args(["-c", "commit.gpgsign=false", "commit", "-m", message])
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git commit");
    assert!(out.status.success(), "git commit failed");
}

#[test]
fn pr_check_json_passes_when_only_existing_violations() {
    use rgctl_graph::backend::GraphBackend;
    use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
    use rgctl_graph::write_columnar_from_nodes_edges;

    let dir = materialize_fixture();
    let repo = dir.path();
    init_git_repo(repo);
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/pkg.rs"), "fn target_fn() {}\n").unwrap();

    let write_snapshot = |path: &Path, callers: usize| {
        let mut backend = rgctl_graph::backend::MemoryBackend::new();
        let target = Node::new(NodeType::Function, "target_fn").with_file_path("src/pkg.rs");
        let target_id = target.id;
        backend.insert_node(target).unwrap();
        for i in 0..callers {
            let caller =
                Node::new(NodeType::Function, format!("caller{i}")).with_file_path("src/pkg.rs");
            let caller_id = caller.id;
            backend.insert_node(caller).unwrap();
            backend
                .insert_edge(Edge::new(caller_id, target_id, EdgeType::Calls))
                .unwrap();
        }
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_columnar_from_nodes_edges(
            backend.all_nodes().unwrap(),
            backend.all_edges().unwrap(),
            path,
        )
        .unwrap();
    };

    fs::create_dir_all(repo.join(".rgctl")).unwrap();
    write_snapshot(&repo.join(".rgctl/graph.snapshot.bin"), 6);
    git_commit_all(repo, "base");

    fs::write(
        repo.join("src/pkg.rs"),
        "fn target_fn() { /* changed */ }\n",
    )
    .unwrap();
    write_snapshot(&repo.join(".rgctl/graph.snapshot.bin"), 6);
    git_commit_all(repo, "head");

    fs::create_dir_all(repo.join(".rgctl-base/.rgctl")).unwrap();
    write_snapshot(&repo.join(".rgctl-base/.rgctl/graph.snapshot.bin"), 6);

    let policy_path = repo.join("pr_policy.json");
    fs::write(
        &policy_path,
        r#"{"max_impact_nodes": 5, "scope": {"new_violations_only": true}}"#,
    )
    .expect("write policy");

    let output = run_rgctl(
        repo,
        &[
            "-f",
            "json",
            "pr-check",
            "--policy-file",
            policy_path.to_str().unwrap(),
            "--base-ref",
            "HEAD~1",
            "--head-ref",
            "HEAD",
            "--full-snapshots",
        ],
    );
    assert!(
        output.status.success(),
        "pr-check pass failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("pr-check stdout json");
    assert_eq!(doc["schema_version"].as_str(), Some("2"));
    assert_eq!(doc["passed"].as_bool(), Some(true));
    assert!(
        doc["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["classification"].as_str() == Some("existing"))
    );
}

#[test]
fn pr_check_json_fails_on_new_temporal_violation() {
    use rgctl_graph::backend::GraphBackend;
    use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
    use rgctl_graph::write_columnar_from_nodes_edges;

    let dir = materialize_fixture();
    let repo = dir.path();
    init_git_repo(repo);
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/pkg.rs"), "fn target_fn() {}\n").unwrap();

    let write_snapshot = |path: &Path, callers: usize| {
        let mut backend = rgctl_graph::backend::MemoryBackend::new();
        let target = Node::new(NodeType::Function, "target_fn").with_file_path("src/pkg.rs");
        let target_id = target.id;
        backend.insert_node(target).unwrap();
        for i in 0..callers {
            let caller =
                Node::new(NodeType::Function, format!("caller{i}")).with_file_path("src/pkg.rs");
            let caller_id = caller.id;
            backend.insert_node(caller).unwrap();
            backend
                .insert_edge(Edge::new(caller_id, target_id, EdgeType::Calls))
                .unwrap();
        }
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_columnar_from_nodes_edges(
            backend.all_nodes().unwrap(),
            backend.all_edges().unwrap(),
            path,
        )
        .unwrap();
    };

    fs::create_dir_all(repo.join(".rgctl")).unwrap();
    write_snapshot(&repo.join(".rgctl/graph.snapshot.bin"), 0);
    git_commit_all(repo, "base");

    fs::write(
        repo.join("src/pkg.rs"),
        "fn target_fn() { /* changed */ }\n",
    )
    .unwrap();
    write_snapshot(&repo.join(".rgctl/graph.snapshot.bin"), 6);
    git_commit_all(repo, "head");

    fs::create_dir_all(repo.join(".rgctl-base/.rgctl")).unwrap();
    write_snapshot(&repo.join(".rgctl-base/.rgctl/graph.snapshot.bin"), 0);

    let policy_path = repo.join("pr_policy.json");
    fs::write(
        &policy_path,
        r#"{"max_impact_nodes": 5, "scope": {"new_violations_only": true}}"#,
    )
    .expect("write policy");

    let output = run_rgctl(
        repo,
        &[
            "-f",
            "json",
            "pr-check",
            "--policy-file",
            policy_path.to_str().unwrap(),
            "--base-ref",
            "HEAD~1",
            "--head-ref",
            "HEAD",
            "--full-snapshots",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let doc: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("pr-check stdout json");
    assert_eq!(doc["passed"].as_bool(), Some(false));
    assert!(
        doc["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["classification"].as_str() == Some("new"))
    );
}
