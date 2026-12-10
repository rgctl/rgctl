//! Go-specific archive, cache and incremental lifecycle checks.
use super::{View, configured_pipeline, copy_fixture, fixture_snapshot};
use rgctl_analysis::reachability::ReachabilityAssessment::Candidate;
use rgctl_graph::{SNAPSHOT_FILE, schema::EdgeType};
use rgctl_lang_go::reachability::GoReachability;
use rgctl_registry::LanguageRegistry;
use std::{fs, path::Path, process::Command, sync::Arc};

#[path = "go_review_lifecycle.rs"]
mod review;

fn reviewed(case: &str) -> tempfile::TempDir {
    copy_fixture(case)
}

#[test]
fn go_incremental_interface_update_preserves_existing_and_new_candidates() {
    use rgctl_incremental::{FileTracker, IncrementalUpdater};
    use std::io::Write;

    let repo = copy_fixture("interface");
    let root = repo.path();
    let source = root.join("main.go");
    let files = [source.clone()];
    let artifacts = root.join(".rgctl");
    fs::create_dir(&artifacts).unwrap();
    let snapshot = artifacts.join(SNAPSHOT_FILE);
    let pipeline = configured_pipeline(2, true);
    let (stats, _) = pipeline
        .process_files_to_snapshot(root, &files, &snapshot, None)
        .unwrap();
    let mut tracker = FileTracker::new(root);
    tracker
        .index_files_with_mapping(&files, stats.node_path_mapping, Some(&stats.file_hashes))
        .unwrap();
    tracker.save().unwrap();

    fn requires(view: &View, revision: &str, receivers: &[&str]) {
        for receiver in receivers {
            assert!(
                view.implements(receiver, "Store"),
                "{revision}: {receiver} implements Store"
            );
            let method = format!("{receiver}.Save");
            for caller in ["Invoke", "Store.Save"] {
                let source = view.endpoint(caller, true).unwrap();
                let target = view.endpoint(&method, true).unwrap();
                assert!(
                    view.candidates
                        .reachable(&source.to_string())
                        .contains(&target.to_string()),
                    "{revision}: missing graph path {caller} -> {method}"
                );
            }
        }
    }

    let old = ["SQLStore", "MemoryStore", "UnusedStore"];
    requires(&View::load(&snapshot), "initial", &old);
    writeln!(
        fs::OpenOptions::new().append(true).open(&source).unwrap(),
        "\ntype Added struct{{}}\nfunc (*Added) Save() {{}}"
    )
    .unwrap();

    let mut registry = LanguageRegistry::new();
    rgctl_lang_go::register(&mut registry);
    IncrementalUpdater::new(Arc::new(registry))
        .update_repo_files(root, &["main.go".to_owned()])
        .unwrap();
    let fresh_path = artifacts.join("fresh.snapshot");
    configured_pipeline(1, false)
        .process_files_to_snapshot(root, &files, &fresh_path, None)
        .unwrap();
    let revised = ["SQLStore", "MemoryStore", "UnusedStore", "Added"];
    requires(&View::load(&fresh_path), "clean revised source", &revised);
    requires(
        &View::load(&snapshot),
        "incremental revised source",
        &revised,
    );
}

#[test]
fn go_method_file_deletion_exposes_a_promoted_implementation() {
    check_promoted_method_after_file_deletion("Do()");
}

#[test]
fn go_method_file_deletion_restores_the_contract_to_body_candidate() {
    // Only Outer has Mark. A.Do cannot qualify through A independently.
    check_promoted_method_after_file_deletion("Do(); Mark()");
}

fn check_promoted_method_after_file_deletion(contract: &str) {
    use rgctl_analysis::reachability::ReachabilityAssessment::Candidate;
    use rgctl_graph::schema::EdgeType;
    use std::{path::Path, process::Command};

    let incremental = tempfile::tempdir().unwrap();
    let clean = tempfile::tempdir().unwrap();
    let discover = |root: &Path, flags: &[&str]| {
        super::command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args(["discover", ".", "-l", "go"])
                .args(flags),
        );
    };
    let snapshot = |root: &Path| View::load(&root.join(".rgctl").join(SNAPSHOT_FILE));
    for root in [incremental.path(), clean.path()] {
        fs::write(root.join("types.go"), format!(
            "package demo\ntype I interface {{ {contract} }}\ntype A struct{{}}\ntype B struct{{}}\ntype Outer struct{{ A; B }}\nfunc (Outer) Mark() {{}}\n"
        )).unwrap();
        fs::write(root.join("a.go"), "package demo\nfunc (A) Do() {}\n").unwrap();
        fs::write(
            root.join("invoke.go"),
            "package demo\nfunc Invoke(i I) { i.Do() }\n",
        )
        .unwrap();
    }
    let removed = incremental.path().join("b.go");
    fs::write(&removed, "package demo\nfunc (B) Do() {}\n").unwrap();
    discover(incremental.path(), &["--with-operands"]);
    assert!(!snapshot(incremental.path()).implements("Outer", "I"));
    fs::remove_file(removed).unwrap();
    discover(incremental.path(), &["--files", "b.go"]);

    discover(clean.path(), &["--with-operands"]);
    for root in [clean.path(), incremental.path()] {
        // Read the base facts before an archive refresh can change the snapshot.
        let view = snapshot(root);
        assert!(view.endpoint("B.Do", true).is_none());
        let body = view.endpoint("A.Do", true).unwrap();
        let method = view.endpoint("I.Do", true).unwrap();
        let implements = view.implements("Outer", "I");
        let overrides = view.edges.contains(&(body, method, EdgeType::Overrides));
        if root == incremental.path() {
            discover(root, &["--with-operands"]);
        }
        let combined = GoReachability::open(root).unwrap().unwrap();
        assert_eq!(
            (implements, overrides, combined.assess(&[method], body)),
            (true, true, Candidate),
            "promoted Do after deleting b.go in {}",
            root.display()
        );
    }
}

#[test]
fn procedural_candidates_survive_refresh_and_merge_and_drop_removed_adapters() {
    use std::{path::Path, process::Command};
    let repo = tempfile::tempdir().unwrap();
    let main = repo.path().join("main.go");
    let src = "package main\nimport r \"reflect\"\nfunc Bridge([]r.Value) []r.Value { return nil }\nfunc Invoke(f func(int,int,int)) { f(1,2,3) }\nfunc main() { var f func(int,int,int); f = r.MakeFunc(r.TypeOf(f), Bridge).Interface().(func(int,int,int)); Invoke(f) }\n";
    fs::write(&main, src).unwrap();
    let offset = src.find("f(1,2,3)").unwrap() as u32;
    fn discover(root: &Path, args: &[&str]) {
        let result = Command::new(env!("CARGO_BIN_EXE_rgctl"))
            .current_dir(root)
            .args(["discover", ".", "-l", "go"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let check = |root: &Path, expected| {
        let snapshot = rgctl_graph::SnapshotNodeStore::open_from_repo(root).unwrap();
        let view = GoReachability::open(root).unwrap().unwrap();
        let id = |name| snapshot.find_nodes_by_name(name).unwrap()[0].id;
        let includes_bridge = |q: &GoReachability| {
            q.invocation_candidates(id("Invoke"), offset)
                .contains(&id("Bridge"))
        };
        // A caller outside this inventory can supply a generated function
        // backed by the included Bridge, even after the local factory is removed.
        assert!(includes_bridge(&view));
        assert_eq!(includes_bridge(&view.with_complete_callers()), expected);
    };
    discover(repo.path(), &[]);
    assert!(GoReachability::open(repo.path()).unwrap().is_none());
    discover(repo.path(), &["--with-operands"]);
    check(repo.path(), true);

    let old = rgctl_analysis::CfgPdgArchiveMmap::open_if_exists(repo.path())
        .unwrap()
        .unwrap();
    fs::write(
        repo.path().join("idle.go"),
        "package main\nfunc Idle() {}\n",
    )
    .unwrap();
    discover(repo.path(), &["--files", "idle.go"]);
    let revised = rgctl_graph::SnapshotNodeStore::open_from_repo(repo.path()).unwrap();
    assert!(GoReachability::from_snapshot(&revised, &old).is_err());
    discover(repo.path(), &["--with-operands"]);
    check(repo.path(), true);

    let output = tempfile::tempdir().unwrap();
    let merged = Command::new(env!("CARGO_BIN_EXE_rgctl"))
        .arg("merge")
        .arg(repo.path())
        .arg("--output-dir")
        .arg(output.path())
        .output()
        .unwrap();
    assert!(
        merged.status.success(),
        "{}",
        String::from_utf8_lossy(&merged.stderr)
    );
    check(output.path(), true);

    fs::write(
        &main,
        src.replace(
            "f = r.MakeFunc(r.TypeOf(f), Bridge).Interface().(func(int,int,int)); ",
            "",
        ),
    )
    .unwrap();
    discover(repo.path(), &["--with-operands"]);
    check(repo.path(), false);
}

#[test]
fn absence_requires_complete_invocation_coverage_of_every_reached_body() {
    use rgctl_analysis::reachability::ReachabilityAssessment::*;
    let repo = tempfile::tempdir().unwrap();
    let file = repo.path().join("main.go");
    fs::write(&file, "package main\nfunc Entry() { Leaf() }\nfunc Leaf() {}\nfunc Other() {}\nfunc Open(f func()) { f() }\nfunc Supply() { Open(Leaf) }\n").unwrap();
    let (mut view, _) = fixture_snapshot(repo.path(), &[file]);
    view.combined = view.combined.take().map(|q| q.with_complete_callers());
    let id = |s| view.endpoint(s, true).unwrap();
    let query = view.combined.as_ref().unwrap();
    assert_eq!(query.assess(&[id("Entry")], id("Leaf")), Candidate);
    assert_eq!(query.assess(&[id("Entry")], id("Other")), Excluded);
    assert_eq!(
        query.assess(&[id("Entry"), id("Open")], id("Other")),
        Unknown
    );
    assert_eq!(query.assess(&[id("Entry")], uuid::Uuid::nil()), Unknown);
}

fn discover(root: &Path) -> View {
    super::command_output(
        Command::new(env!("CARGO_BIN_EXE_rgctl"))
            .current_dir(root)
            .args(["discover", ".", "-l", "go", "--with-operands"]),
    );
    let mut view = View::load(&root.join(".rgctl").join(SNAPSHOT_FILE));
    view.combined = GoReachability::open(root).unwrap();
    view
}

#[test]
fn version_44_snapshot_recovers_missing_override_on_normal_discovery() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let file = root.join("main.go");
    let source = "package demo\ntype I interface{ M(int) }\ntype W struct{}\nfunc (W) M(int) {}\n";
    fs::write(
        &file,
        source.replace("func (W) M(int)", "func (W) M(string)"),
    )
    .unwrap();
    let stale = discover(root);
    assert!(!stale.implements("W", "I"));
    drop(stale);
    let artifacts = root.join(".rgctl");
    let snapshot = artifacts.join(SNAPSHOT_FILE);
    let fields = artifacts.join("materialized_fields.digest");
    let old_snapshot = fs::read(&snapshot).unwrap();
    let old_fields = fs::read(&fields).unwrap();

    // Keep the current source inventory and file hashes. Install an
    // internally consistent older graph which lacks this typed edge.
    fs::write(&file, source).unwrap();
    contract(&discover(root), "W", "I", "W.M", "I.M");
    fs::write(snapshot, old_snapshot).unwrap();
    fs::write(fields, old_fields).unwrap();
    fs::write(
        artifacts.join("extraction_semantics.json"),
        br#"{"version":44}"#,
    )
    .unwrap();
    contract(&discover(root), "W", "I", "W.M", "I.M");
}

fn contract(view: &View, owner: &str, interface: &str, implementation: &str, declaration: &str) {
    assert!(
        view.implements(owner, interface),
        "{owner} implements {interface}"
    );
    let body = view.endpoint(implementation, true).unwrap();
    let member = view.endpoint(declaration, true).unwrap();
    assert!(
        view.edges.contains(&(body, member, EdgeType::Overrides)),
        "{implementation} overrides {declaration}"
    );
    assert_eq!(
        view.combined.as_ref().unwrap().assess(&[member], body),
        Candidate
    );
}

#[test]
fn cfg_archive_contains_only_executable_go_variables() {
    let repo = reviewed("importvar");
    let view = discover(repo.path());
    let archive = rgctl_analysis::CfgPdgArchiveMmap::open_if_exists(repo.path())
        .unwrap()
        .unwrap();
    for (name, executable) in [("F", true), ("Ran", false)] {
        let variable = view
            .nodes
            .values()
            .find(|n| {
                n.node_type == rgctl_graph::schema::NodeType::Variable
                    && n.name.as_str() == name
                    && n.file_path
                        .as_deref()
                        .is_some_and(|file| file.ends_with("shared/f.go"))
            })
            .unwrap();
        assert_eq!(archive.contains(variable.id), executable, "{name}");
    }
}

#[test]
fn package_rename_preserves_warm_and_cold_candidates() {
    let warm = reviewed("rename");
    let cold = reviewed("rename");
    let path = warm.path().join("main.go");
    let src = fs::read_to_string(&path).unwrap();
    fs::write(&path, src.replace("package libs", "package main")).unwrap();
    discover(warm.path());
    fs::write(&path, &src).unwrap();
    for root in [warm.path(), cold.path()] {
        require_candidate(&discover(root), "W.Invoke", "B", &src, "f()");
    }
}

#[test]
fn repeated_supplies_have_bounded_query_cost() {
    use std::time::{Duration, Instant};
    fn median(suppliers: usize) -> Duration {
        let repo = tempfile::tempdir().unwrap();
        let source = format!(
            "package main\nfunc A() {{}}\nfunc Target(int,int,int) {{}}\nfunc use(f func()) {{ {} }}\nfunc main() {{ {} }}\n",
            "f();".repeat(512),
            "use(A);".repeat(suppliers)
        );
        fs::write(repo.path().join("main.go"), source).unwrap();
        let view = discover(repo.path());
        let root = view.endpoint("use", true).unwrap();
        let target = view.endpoint("Target", true).unwrap();
        let query = view.combined.unwrap();
        let mut samples = [Duration::ZERO; 5];
        for elapsed in &mut samples {
            let start = Instant::now();
            for _ in 0..3 {
                std::hint::black_box(query.assess(&[root], target));
            }
            *elapsed = start.elapsed();
        }
        samples.sort_unstable();
        samples[2]
    }
    let one = median(1);
    let many = median(1024);
    assert!(
        many < one * 12 + Duration::from_millis(2),
        "one supply {one:?}, repeated supply {many:?}"
    );
}

fn require_candidate(view: &View, caller: &str, target: &str, source: &str, call: &str) {
    let caller = view.endpoint(caller, true).unwrap();
    let target = view.endpoint(target, true).unwrap();
    let query = view.combined.as_ref().unwrap();
    assert!(
        query
            .invocation_candidates(caller, source.find(call).unwrap() as u32)
            .contains(&target),
        "missing target at {call}"
    );
    assert_eq!(query.assess(&[caller], target), Candidate);
}

#[test]
fn reachability_cli_reports_exact_assessments_in_both_formats() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let source = "package demo\nfunc Entry() { Leaf() }\nfunc Leaf() {}\nfunc Other() {}\n";
    fs::write(root.join("sole.go"), source).unwrap();
    let view = discover(root);
    let entry = view.endpoint("Entry", true).unwrap().to_string();
    let leaf = view.endpoint("Leaf", true).unwrap().to_string();
    let other = view.endpoint("Other", true).unwrap().to_string();
    let check = |target: &str, expected: &str| {
        let args = ["cpg", "reachability", "--from", &entry, "--to", target];
        let human = super::command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args(args),
        );
        assert_eq!(String::from_utf8(human.stdout).unwrap().trim(), expected);
        let json = super::command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args(["-f", "json"])
                .args(args),
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&json.stdout).unwrap(),
            serde_json::json!({
                "schema_version": 1, "from": entry, "to": target, "assessment": expected
            })
        );
    };
    let offset = source.find("Leaf()").unwrap();
    let check_site = |at: usize, available: bool, targets: &[&str]| {
        let output = super::command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args([
                    "-f",
                    "json",
                    "cpg",
                    "reachability",
                    "--from",
                    &entry,
                    "--at",
                    &at.to_string(),
                ]),
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
            serde_json::json!({
                "schema_version": 1, "from": entry, "at": at,
                "available": available, "targets": targets
            })
        );
    };
    check(&leaf, "candidate");
    check(&other, "excluded");
    check_site(offset, true, &[&leaf]);
    check_site(offset + 1, false, &[]);

    let archive = rgctl_analysis::CfgPdgArchive::default_path(root);
    let old_archive = fs::read(&archive).unwrap();
    fs::write(root.join("sole.go"), format!("{source}func Added() {{}}\n")).unwrap();
    discover(root);
    check_site(offset, true, &[&leaf]);
    fs::write(&archive, old_archive).unwrap();
    check(&leaf, "unknown");
    check_site(offset, false, &[]);

    fs::remove_file(archive).unwrap();
    check(&other, "unknown");
    check_site(offset, false, &[]);
}

#[test]
fn reachability_site_uses_verified_interface_implementations() {
    let repo = tempfile::tempdir().unwrap();
    let source = r#"package demo
type Store interface { Save() int }
type Mem struct{}
type SQL struct{}
type Wrong struct{}
func (Mem) Save() int { return 1 }
func (SQL) Save() int { return 2 }
func (Wrong) Save(x int) int { return x }
func Invoke(s Store) int { return s.Save() }
func Mixed(s Store, w Wrong) int { return s.Save() + w.Save(3) }
"#;
    fs::write(repo.path().join("main.go"), source).unwrap();
    let view = discover(repo.path());
    let endpoint = |name| view.endpoint(name, true).unwrap().to_string();
    let query = |caller: &str, at: usize| {
        let output = super::command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(repo.path())
                .args([
                    "-f",
                    "json",
                    "cpg",
                    "reachability",
                    "--from",
                    caller,
                    "--at",
                    &at.to_string(),
                ]),
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let caller = endpoint("Invoke");
    let at = source.find("s.Save()").unwrap();
    let mut targets = [endpoint("Mem.Save"), endpoint("SQL.Save")];
    targets.sort_unstable();
    assert_eq!(
        query(&caller, at),
        serde_json::json!({
            "schema_version": 1, "from": caller, "at": at, "available": true,
            "structural_dispatch": true, "targets": targets
        })
    );

    let mixed = endpoint("Mixed");
    for at in [
        source.rfind("s.Save()").unwrap(),
        source.find("w.Save(3)").unwrap(),
    ] {
        let reply = query(&mixed, at);
        assert_eq!(reply["available"], true);
        assert!(reply.get("structural_dispatch").is_none(), "{reply}");
    }
}

#[test]
fn reachability_site_distinguishes_local_closure_origins_from_opaque_callbacks() {
    let repo = tempfile::tempdir().unwrap();
    let source = r#"package demo
func Decoy() int { return 0 }
func Invoke(base int) int {
    local := func() int { return base + 1 }
    return local()
}
func Callback(supplied func() int) int { return supplied() }
"#;
    fs::write(repo.path().join("main.go"), source).unwrap();
    let view = discover(repo.path());
    let runtime = view.combined.as_ref().unwrap();
    let endpoint = |name| view.endpoint(name, true).unwrap();
    let invoke = runtime
        .invocation_at(endpoint("Invoke"), source.find("local()").unwrap() as u32)
        .expect("the local invocation is indexed");
    assert!(invoke.resolved_bindings);
    assert_eq!(invoke.targets, [endpoint("$lambda$0")]);
    let callback = runtime
        .invocation_at(
            endpoint("Callback"),
            source.find("supplied()").unwrap() as u32,
        )
        .expect("the callback is indexed");
    assert!(!callback.resolved_bindings);
}

#[test]
fn supplying_a_callback_keeps_references_separate_from_direct_calls() {
    let repo = tempfile::tempdir().unwrap();
    let file = repo.path().join("main.go");
    fs::write(
        &file,
        "package demo\nfunc Save() {}\nfunc Invoke(f func()) { f() }\nfunc Caller() { Invoke(Save) }\n",
    )
    .unwrap();
    let (view, _) = fixture_snapshot(repo.path(), &[file]);
    let result = |name| view.endpoint(name, true).unwrap();
    assert!(
        view.edges
            .contains(&(result("Caller"), result("Save"), EdgeType::References))
    );
    assert!(
        view.edges
            .contains(&(result("Caller"), result("Invoke"), EdgeType::Calls))
    );
    assert!(
        !view
            .edges
            .contains(&(result("Invoke"), result("Save"), EdgeType::Calls))
    );
}
