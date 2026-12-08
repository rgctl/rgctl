fn discover_lifecycle(root: &std::path::Path, flags: &[&str]) {
    crate::command_output(
        std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
            .current_dir(root)
            .args(["discover", ".", "-l", "go"])
            .args(flags),
    );
}

fn structural_witness(root: &std::path::Path, body: &str) -> (bool, bool) {
    let view = crate::View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
    let method = view.endpoint("I.M", true).unwrap();
    let body = view.endpoint(body, true).unwrap();
    (
        view.implementation_check("W", "I").represented,
        view.edges
            .contains(&(body, method, rgctl_graph::schema::EdgeType::Overrides)),
    )
}

fn contract_candidate(
    root: &std::path::Path,
    body: &str,
) -> rgctl_analysis::go_reachability::GoReachabilityResult {
    let view = crate::View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
    let query = rgctl_analysis::go_reachability::GoReachability::open(root)
        .unwrap()
        .unwrap();
    query.assess(
        &[view.endpoint("I.M", true).unwrap()],
        view.endpoint(body, true).unwrap(),
    )
}

#[test]
fn incremental_new_go_import_rebuilds_downstream_embedded_method_set() {
    use rgctl_analysis::go_reachability::GoReachabilityResult::Candidate;
    let warm = crate::copy_fixture("review_lifecycle/new_import");
    let cold = crate::copy_fixture("review_lifecycle/new_import");
    let middle = warm.path().join("middle/main.go");
    std::fs::write(&middle, "package middle\ntype V struct{}\n").unwrap();
    discover_lifecycle(warm.path(), &["--with-cfg"]);
    assert_eq!(structural_witness(warm.path(), "Leaf.M"), (false, false));
    std::fs::copy(cold.path().join("middle/main.go"), &middle).unwrap();
    discover_lifecycle(cold.path(), &["--with-cfg"]);
    let expected = (true, true, Candidate);
    let (implements, overrides) = structural_witness(cold.path(), "Leaf.M");
    assert_eq!(
        (
            implements,
            overrides,
            contract_candidate(cold.path(), "Leaf.M")
        ),
        expected
    );
    discover_lifecycle(warm.path(), &["--files", "middle/main.go"]);
    let (implements, overrides) = structural_witness(warm.path(), "Leaf.M");
    discover_lifecycle(warm.path(), &["--with-cfg"]);
    assert_eq!(
        (
            implements,
            overrides,
            contract_candidate(warm.path(), "Leaf.M")
        ),
        expected
    );
}

#[test]
fn merging_go_snapshots_composes_cross_module_method_sets() {
    use rgctl_analysis::go_reachability::GoReachabilityResult::Candidate;
    let repos = crate::copy_fixture("review_lifecycle/cross_module");
    let app = repos.path().join("app");
    let dep = repos.path().join("dep");
    for repo in [&app, &dep] {
        discover_lifecycle(repo, &["--with-cfg"]);
    }
    let output = tempfile::tempdir().unwrap();
    // Merge consumes published graph artifacts; a source checkout is optional.
    std::fs::remove_file(app.join("main.go")).unwrap();
    std::fs::remove_file(dep.join("w.go")).unwrap();
    crate::command_output(
        std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
            .arg("merge")
            .arg(&app)
            .arg(&dep)
            .arg("--output-dir")
            .arg(output.path()),
    );
    let (implements, overrides) = structural_witness(output.path(), "W.M");
    assert_eq!(
        (
            implements,
            overrides,
            contract_candidate(output.path(), "W.M")
        ),
        (true, true, Candidate)
    );
    let view = crate::View::load(
        &output
            .path()
            .join(".rgctl")
            .join(rgctl_graph::SNAPSHOT_FILE),
    );
    assert!(!view.implementation_check("Other", "I").represented);
    assert!(!view.edges.contains(&(
        view.endpoint("Other.M", true).unwrap(),
        view.endpoint("I.M", true).unwrap(),
        rgctl_graph::schema::EdgeType::Overrides
    )));
}
