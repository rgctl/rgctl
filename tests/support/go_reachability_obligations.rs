//! Go proof obligations that run against persisted graphs with the Rust toolchain alone.
use super::{View, configured_pipeline, copy_fixture, fixture_expectations, fixture_snapshot};
use rgctl_graph::SNAPSHOT_FILE;
use rgctl_registry::LanguageRegistry;
use std::{fs, sync::Arc};

fn require_site(case: &str, caller: &str) {
    let cases = fixture_expectations();
    let fixture = &cases[case];
    let root = copy_fixture(fixture.directory.as_deref().unwrap_or(case));
    let files: Vec<_> = fixture
        .selected_files
        .as_ref()
        .expect("explicit compiler input")
        .difference(&fixture.omitted_files)
        .map(|f| root.path().join(f))
        .collect();
    let (view, _) = fixture_snapshot(root.path(), &files);
    let site = fixture
        .sites
        .iter()
        .find(|s| s.caller == caller)
        .expect("fixture call site");
    let targets = site
        .contract
        .as_ref()
        .map(|c| &fixture.contracts[c])
        .unwrap_or(&site.targets);
    assert!(!targets.is_empty(), "{case}: no required targets");
    let missing: Vec<_> = targets
        .iter()
        .filter(|target| {
            let pair = view.endpoint(caller, true).zip(view.endpoint(target, true));
            !view
                .path_check(
                    caller,
                    target,
                    &site.rule,
                    site.contract.as_deref(),
                    "candidate_execution_path",
                    pair,
                )
                .represented
        })
        .collect();
    assert!(
        missing.is_empty(),
        "{} {case}: {caller} must reach {missing:?}",
        site.rule
    );
}

#[test]
fn interface_dispatch_through_an_embedded_interface() {
    require_site("embedded_interface", "Invoke");
}

#[test]
fn function_value_received_from_a_channel() {
    require_site("function_transfers", "Receive");
}

#[test]
fn reflection_calls_the_function_supplied_to_make_func() {
    require_site("reflect_values", "UseMade");
}

#[test]
fn iterator_reaches_the_loop_body_through_yield() {
    require_site("iteration", "Sequence");
}

#[test]
fn local_dispatch_on_an_externally_supplied_interface() {
    require_site("returned_interface", "InvokeReturned");
}

#[test]
fn linux_build_keeps_its_factory_target() {
    require_site("linux_amd64", "Invoke");
}

#[test]
fn windows_build_keeps_its_factory_target() {
    require_site("windows_arm64", "Invoke");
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
                view.implementation_check(receiver, "Store").represented,
                "{revision}: {receiver} implements Store"
            );
            let method = format!("{receiver}.Save");
            for caller in ["Invoke", "Store.Save"] {
                let ids = view
                    .endpoint(caller, true)
                    .zip(view.endpoint(&method, true));
                let check = view.path_check(
                    caller,
                    &method,
                    "GO-P",
                    Some("Store.Save"),
                    "candidate_execution_path",
                    ids,
                );
                assert!(check.represented, "{revision}: {check:?}");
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
fn supplying_a_callback_is_distinct_from_invoking_it() {
    let repo = tempfile::tempdir().unwrap();
    let source = repo.path().join("main.go");
    fs::write(&source, "package main\nfunc Save() {}\nfunc Load() {}\nfunc Clear() {}\nfunc Invoke(f func()) { f() }\nfunc one() { Invoke(Save) }\nfunc two() { Invoke(Load) }\n").unwrap();
    let (view, _) = fixture_snapshot(repo.path(), &[source]);
    let id = |name| view.endpoint(name, true).unwrap();
    assert!(
        view.nodes
            .values()
            .all(|n| n.node_type != rgctl_graph::schema::NodeType::CallableSet)
    );
    for name in ["Save", "Load", "Clear"] {
        assert!(!view.edges.contains(&(
            id("Invoke"),
            id(name),
            rgctl_graph::schema::EdgeType::Calls
        )));
    }
    assert!(view.edges.contains(&(
        id("one"),
        id("Invoke"),
        rgctl_graph::schema::EdgeType::Calls
    )));
    for name in ["Save", "Load"] {
        assert!(
            view.path_check(
                "Invoke",
                name,
                "GO-F",
                None,
                "candidate_execution_path",
                Some((id("Invoke"), id(name)))
            )
            .represented
        );
    }
    assert!(
        !view
            .path_check(
                "Invoke",
                "Clear",
                "GO-F",
                None,
                "candidate_execution_path",
                Some((id("Invoke"), id("Clear")))
            )
            .represented
    );
}
