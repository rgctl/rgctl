//! CLI coverage for discover `--with-cfg` / `--with-taint` / `--with-security` (#34).

use crate::dashboard_harness;

use dashboard_harness::{copy_dir_all, rgctl_bin};
use std::path::Path;
use std::process::Command;

fn materialize() -> (tempfile::TempDir, std::path::PathBuf) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny_polyglot_repo");
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    copy_dir_all(&fixture, &repo).expect("copy fixture");
    let _ = std::fs::remove_dir_all(repo.join(".rgctl"));
    (tmp, repo)
}

fn run_discover(repo: &Path, extra: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(rgctl_bin());
    cmd.current_dir(repo).args([
        "-r",
        repo.to_str().unwrap(),
        "discover",
        ".",
        "--languages",
        "java,rust",
    ]);
    cmd.args(extra);
    cmd.output().expect("spawn rgctl discover")
}

fn assert_ok(output: &std::process::Output, label: &str) {
    assert!(
        output.status.success(),
        "{label} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn discover_all_flag_is_rejected() {
    let (_all_tmp, all_repo) = materialize();
    let output = run_discover(&all_repo, &["--all"]);
    assert!(
        !output.status.success(),
        "--all was removed (#34): discover must reject it rather than silently ignore it"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unexpected argument") && stderr.contains("--all"),
        "rejection must name --all, got: {stderr}"
    );
}

#[test]
fn discover_with_cfg_writes_archive_without_requiring_taint() {
    let (_tmp, repo) = materialize();
    let output = run_discover(&repo, &["--with-cfg"]);
    assert_ok(&output, "discover --with-cfg");
    assert!(
        repo.join(".rgctl/analysis/cfg_pdg.archive.bin").is_file()
            || repo.join(".rgctl/analysis").is_dir(),
        "CFG pass should create analysis artifacts"
    );
}

#[test]
fn discover_cfg_alias_still_works() {
    let (_tmp, repo) = materialize();
    let output = run_discover(&repo, &["--cfg"]);
    assert_ok(&output, "discover --cfg alias");
}

#[test]
fn ruby_plain_begin_supports_eager_and_lazy_cfg_and_slices() {
    let source =
        "def example\n enabled = false\n begin\n  enabled = true\n end\n consume(enabled)\nend\n";
    for eager in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        std::fs::write(repo.join("demo.rb"), source).unwrap();
        let mut discover = Command::new(rgctl_bin());
        discover
            .current_dir(repo)
            .args(["-f", "json", "discover", ".", "-l", "ruby"]);
        if eager {
            discover.arg("--with-cfg");
        }
        assert_ok(&discover.output().unwrap(), "Ruby begin discovery");
        let inspect = Command::new(rgctl_bin())
            .current_dir(repo)
            .args(["-f", "json", "inspect", "example", "cfg"])
            .output()
            .unwrap();
        assert_ok(&inspect, "Ruby begin CFG inspection");
        let cfg: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
        assert_eq!(cfg["layer"], "cfg");
        assert!(!cfg["nodes"].as_array().unwrap().is_empty());
        let slice = Command::new(rgctl_bin())
            .current_dir(repo)
            .args([
                "-f",
                "json",
                "slice",
                "demo.rb",
                "--function",
                "example",
                "--line",
                "6",
                "--variable",
                "enabled",
            ])
            .output()
            .unwrap();
        assert_ok(&slice, "Ruby begin backward slice");
        let result: serde_json::Value = serde_json::from_slice(&slice.stdout).unwrap();
        let lines = result["lines"].as_array().unwrap();
        assert!(lines.contains(&serde_json::json!(4)));
        assert!(lines.contains(&serde_json::json!(6)));
    }
}

#[test]
fn discover_with_dfg_loops_requires_cfg_pass() {
    let (_tmp, repo) = materialize();
    let output = run_discover(&repo, &["--with-dfg-loops", "--with-cfg"]);
    assert_ok(&output, "discover --with-dfg-loops --with-cfg");
}

#[test]
fn discover_with_ast_skeleton_requires_cfg_pass() {
    let (_tmp, repo) = materialize();
    let output = run_discover(&repo, &["--with-ast-skeleton", "--with-cfg"]);
    assert_ok(&output, "discover --with-ast-skeleton --with-cfg");
}

#[test]
fn discover_help_lists_with_flags_not_all() {
    let output = Command::new(rgctl_bin())
        .args(["discover", "--help"])
        .output()
        .expect("help");
    assert_ok(&output, "discover --help");
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("--with-cfg"));
    assert!(help.contains("--with-taint"));
    assert!(help.contains("--with-security"));
    assert!(
        !help.lines().any(|l| l.trim_start().starts_with("--all")),
        "help must not advertise --all:\n{help}"
    );
}

#[test]
fn cfg_cache_distinguishes_owners_and_rebuilds_identity_changes() {
    use rgctl_analysis::{
        AnalysisStorage,
        cfg_pdg_archive::{CfgPdgArchive, CfgPdgArchiveMmap},
    };
    use rgctl_graph::{SnapshotNodeStore, schema::NodeType};

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    let source = |owner: &str, value: u8| {
        format!(
            "class {owner} {{ int score(int v) {{ return v; }} }}\n\
         class Second {{ int score(int v) {{ return v; }} }}\n\
         class Trigger {{ int touch() {{ return {value}; }} }}\n"
        )
    };
    let write =
        |owner, value| std::fs::write(repo.join("Library.java"), source(owner, value)).unwrap();
    let discover = |flags: &[&str]| {
        let mut args = flags.to_vec();
        args.push("-v");
        let output = run_discover(repo, &args);
        assert_ok(&output, "owner cache discover");
        String::from_utf8(output.stdout).unwrap()
    };
    let check_coverage = || {
        let store = SnapshotNodeStore::open(&repo.join(".rgctl/graph.snapshot.bin")).unwrap();
        let col = store.columnar().unwrap();
        let archive = CfgPdgArchiveMmap::open(&CfgPdgArchive::default_path(repo)).unwrap();
        let storage = AnalysisStorage::new(repo.join(".rgctl/analysis"));
        let index = storage.load_analysis_index().unwrap();
        assert_eq!(index.len(), 3);
        for row in 0..col.node_count() {
            let node = col.materialize_node_at(row).unwrap();
            if node.node_type != NodeType::Function {
                continue;
            }
            let record = archive.load_record(node.id).unwrap().unwrap();
            assert_eq!(record.function_id, node.id);
            let analysis = storage.load_function(node.id).unwrap().unwrap();
            assert_eq!(analysis.function_id, node.id);
            assert_eq!(analysis.code_hash.as_deref(), node.code_hash.as_deref());
            assert_eq!(Some(record.code_hash.as_str()), node.code_hash.as_deref());
            assert!(index.values().any(|entry| entry.function_id == node.id));
            assert!(
                index
                    .values()
                    .any(|entry| { entry.function_id == node.id && entry.matches_source(&node) })
            );
        }
    };
    write("First", 0);
    discover(&["--with-cfg"]);
    check_coverage();
    let warm = discover(&["--with-cfg"]);
    assert!(
        warm.contains("CFG cache: 3 reused (3 unchanged), 0 recomputed"),
        "{warm}"
    );
    write("First", 1);
    discover(&["--with-fields"]);
    let edited = discover(&["--with-cfg"]);
    assert!(
        edited.contains("CFG cache: 2 reused (2 unchanged), 1 recomputed"),
        "{edited}"
    );
    check_coverage();
    // Keep the declaration width fixed to isolate owner identity. Changing the
    // width also moves the other functions' absolute CFG/PDG operand spans.
    write("Other", 1);
    discover(&["--with-fields"]);
    let renamed = discover(&["--with-cfg"]);
    assert!(
        renamed.contains("CFG cache: 2 reused (2 unchanged), 1 recomputed"),
        "{renamed}"
    );
    check_coverage();
    write("Renamed", 1);
    discover(&["--with-fields"]);
    let shifted = discover(&["--with-cfg"]);
    assert!(
        shifted.contains("CFG cache: 0 reused (0 unchanged), 3 recomputed"),
        "{shifted}"
    );
    check_coverage();
}
