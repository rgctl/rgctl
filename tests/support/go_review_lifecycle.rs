use crate::reachability_lifecycle::{View, command_output, copy_fixture};

fn discover_lifecycle(root: &std::path::Path, flags: &[&str]) {
    command_output(
        std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
            .current_dir(root)
            .args(["discover", ".", "-l", "go"])
            .args(flags),
    );
}

fn structural_witness(root: &std::path::Path, body: &str) -> (bool, bool) {
    let view = View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
    let method = view.endpoint("I.M", true).unwrap();
    let body = view.endpoint(body, true).unwrap();
    (
        view.implements("W", "I"),
        view.edges
            .contains(&(body, method, rgctl_graph::schema::EdgeType::Overrides)),
    )
}

fn contract_candidate(
    root: &std::path::Path,
    body: &str,
) -> rgctl_analysis::reachability::ReachabilityAssessment {
    let view = View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
    let query = rgctl_lang_go::reachability::GoReachability::open(root)
        .unwrap()
        .unwrap();
    query.assess(
        &[view.endpoint("I.M", true).unwrap()],
        view.endpoint(body, true).unwrap(),
    )
}

#[test]
fn incremental_new_go_import_rebuilds_downstream_embedded_method_set() {
    use rgctl_analysis::reachability::ReachabilityAssessment::Candidate;
    let warm = copy_fixture("new_import");
    let cold = copy_fixture("new_import");
    let middle = warm.path().join("middle/main.go");
    std::fs::write(&middle, "package middle\ntype V struct{}\n").unwrap();
    discover_lifecycle(warm.path(), &["--with-operands"]);
    assert_eq!(structural_witness(warm.path(), "Leaf.M"), (false, false));
    std::fs::copy(cold.path().join("middle/main.go"), &middle).unwrap();
    discover_lifecycle(cold.path(), &["--with-operands"]);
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
    discover_lifecycle(warm.path(), &["--with-operands"]);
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
    use rgctl_analysis::reachability::ReachabilityAssessment::Candidate;
    let repos = copy_fixture("cross_module");
    let app = repos.path().join("app");
    let dep = repos.path().join("dep");
    for repo in [&app, &dep] {
        discover_lifecycle(repo, &["--with-operands"]);
    }
    let output = tempfile::tempdir().unwrap();
    // Merge consumes published graph artifacts; a source checkout is optional.
    std::fs::remove_file(app.join("main.go")).unwrap();
    std::fs::remove_file(dep.join("w.go")).unwrap();
    command_output(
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
    let view = View::load(
        &output
            .path()
            .join(".rgctl")
            .join(rgctl_graph::SNAPSHOT_FILE),
    );
    assert!(!view.implements("Other", "I"));
    assert!(!view.edges.contains(&(
        view.endpoint("Other.M", true).unwrap(),
        view.endpoint("I.M", true).unwrap(),
        rgctl_graph::schema::EdgeType::Overrides
    )));
}

#[test]
fn staged_merge_retries_the_go_embedding_whose_module_arrives_last() {
    use rgctl_analysis::reachability::ReachabilityAssessment::Candidate;

    let inputs = copy_fixture("cross_module");
    let app = inputs.path().join("app");
    let dep = inputs.path().join("dep");
    let other = inputs.path().join("unrelated");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("other.go"), "package other\nfunc Other() {}\n").unwrap();
    std::fs::write(app.join("main.go"), "package main\nimport \"example.org/project/dep\"\ntype I interface{ M(); Mark() }\ntype Outer struct{ dep.W }\nfunc(Outer) Mark() {}\nfunc main(){ var i I = Outer{}; i.M() }\n").unwrap();
    for root in [&app, &other, &dep] {
        discover_lifecycle(root, &["--with-operands"]);
    }
    let merge = |repos: &[&std::path::Path]| {
        let output = tempfile::tempdir().unwrap();
        command_output(
            std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .arg("merge")
                .args(repos)
                .arg("--output-dir")
                .arg(output.path()),
        );
        output
    };
    let joint = merge(&[&app, &other, &dep]);
    let partial = merge(&[&app, &other]);
    let staged = merge(&[partial.path(), &dep]);
    for graph in [joint.path(), staged.path()] {
        let view = View::load(&graph.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
        let body = view.endpoint("W.M", true).unwrap();
        let method = view.endpoint("I.M", true).unwrap();
        assert_eq!(
            (
                view.implements("Outer", "I"),
                view.edges
                    .contains(&(body, method, rgctl_graph::schema::EdgeType::Overrides)),
                contract_candidate(graph, "W.M")
            ),
            (true, true, Candidate),
            "Go embedding in {}",
            graph.display()
        );
    }
    // Repositories can share a basename, file, package and type name while
    // declaring different Go modules. Check the typed embedding destination.
    let decoy = inputs.path().join("shadow/dep");
    std::fs::create_dir_all(&decoy).unwrap();
    std::fs::write(
        decoy.join("go.mod"),
        "module unrelated.example/dep\n\ngo 1.23\n",
    )
    .unwrap();
    std::fs::write(
        decoy.join("w.go"),
        "package dep\ntype W struct{}\nfunc (W) Decoy() {}\n",
    )
    .unwrap();
    discover_lifecycle(&decoy, &["--with-operands"]);
    let wrong_only = merge(&[&app, &decoy]);
    let both = merge(&[&app, &decoy, &dep]);
    let embedded_owners = |root: &std::path::Path| {
        let view = View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
        let outer = view.endpoint("Outer", false).unwrap();
        view.edges
            .iter()
            .filter_map(|(from, to, kind)| {
                let node = view.nodes.get(to)?;
                (*from == outer
                    && *kind == rgctl_graph::schema::EdgeType::Extends
                    && node.name.as_str() == "W"
                    && node.node_type == rgctl_graph::schema::NodeType::Struct)
                    .then(|| {
                        node.file_path
                            .as_deref()
                            .unwrap()
                            .ends_with("/shadow/dep/w.go")
                    })
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        (
            embedded_owners(wrong_only.path()),
            embedded_owners(both.path())
        ),
        (vec![], vec![false])
    );
    assert_eq!(contract_candidate(both.path(), "W.M"), Candidate);
}

#[test]
fn source_free_merge_retains_each_build_selected_embedding() {
    use rgctl_graph::schema::EdgeType;
    let parts = copy_fixture("tagged_merge");
    let joint = copy_fixture("tagged_merge");
    let app = parts.path().join("app");
    let dep = parts.path().join("dep");
    let joint_app = joint.path().join("app");
    std::fs::rename(joint.path().join("dep"), joint_app.join("dep")).unwrap();
    std::fs::remove_file(joint_app.join("dep/go.mod")).unwrap();
    for repo in [&joint_app, &app, &dep] {
        discover_lifecycle(repo, &["--with-operands"]);
    }
    for repo in [&app, &dep] {
        for file in std::fs::read_dir(repo).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "go") {
                std::fs::remove_file(path).unwrap();
            }
        }
    }
    let merge = |repos: &[&std::path::Path]| {
        let output = tempfile::tempdir().unwrap();
        command_output(
            std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .arg("merge")
                .args(repos)
                .arg("--output-dir")
                .arg(output.path()),
        );
        output
    };
    let partial = merge(&[&app]);
    let direct = merge(&[&app, &dep]);
    let staged = merge(&[partial.path(), &dep]);
    for root in [joint_app.as_path(), direct.path(), staged.path()] {
        let view = View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
        let query = rgctl_lang_go::reachability::GoReachability::open(root)
            .unwrap()
            .unwrap();
        let mut actual = std::collections::BTreeSet::new();
        for (body, contract, kind) in &view.edges {
            if *kind != EdgeType::Overrides {
                continue;
            }
            let name = view.nodes[contract].qualified_name.as_deref().unwrap_or("");
            if !matches!(name, "I.M" | "I.N") {
                continue;
            }
            let node = &view.nodes[body];
            let body_name = node.qualified_name.as_deref().unwrap();
            if !matches!(body_name, "Branch.M" | "Choice.N") {
                continue;
            }
            let file = std::path::Path::new(node.file_path.as_deref().unwrap())
                .file_name()
                .unwrap();
            actual.insert((file.to_str().unwrap(), body_name, name));
            assert_eq!(
                query.assess(&[*contract], *body),
                rgctl_analysis::reachability::ReachabilityAssessment::Candidate
            );
        }
        assert_eq!(
            (view.implements("Outer", "I"), actual),
            (
                true,
                std::collections::BTreeSet::from([
                    ("a.go", "Branch.M", "I.M"),
                    ("b.go", "Branch.M", "I.M"),
                    ("a.go", "Choice.N", "I.N"),
                    ("b.go", "Choice.N", "I.N"),
                ])
            ),
            "build-selected Go embeddings in {}",
            root.display()
        );
    }
}

#[test]
fn incremental_go_marker_contract_and_new_concrete_type_match_cold_discovery() {
    for change_contract in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        std::fs::create_dir(path.join("api")).unwrap();
        std::fs::create_dir(path.join("worker")).unwrap();
        std::fs::write(
            path.join("go.mod"),
            "module example.org/marker\n\ngo 1.23\n",
        )
        .unwrap();
        let contract = path.join("api/api.go");
        let concrete = path.join("worker/worker.go");
        let marker = "package api\ntype I interface{}\ntype Numeric interface{~int}\n";
        let worker = "package worker\ntype W struct{}\n";
        let method =
            "package api\ntype I interface{M /* selector */ ()}\ntype Numeric interface{~int}\n";
        std::fs::write(&contract, if change_contract { method } else { marker }).unwrap();
        std::fs::write(
            &concrete,
            if change_contract {
                worker
            } else {
                "package worker\n"
            },
        )
        .unwrap();
        discover_lifecycle(path, &[]);
        let (changed, source) = if change_contract {
            ("api/api.go", marker)
        } else {
            ("worker/worker.go", worker)
        };
        std::fs::write(path.join(changed), source).unwrap();
        discover_lifecycle(path, &["--files", changed]);
        let memberships = || {
            let view = View::load(&path.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
            (view.implements("W", "I"), view.implements("W", "Numeric"))
        };
        let incremental = memberships();
        std::fs::remove_dir_all(path.join(".rgctl")).unwrap();
        discover_lifecycle(path, &[]);
        assert_eq!(memberships(), (true, false));
        assert_eq!(incremental, (true, false), "changed {changed}");
        std::fs::write(&contract, method).unwrap();
        discover_lifecycle(path, &["--files", "api/api.go"]);
        assert_eq!(memberships(), (false, false));
        if change_contract {
            // A method declaration remains a method when the receiver starts on
            // the next line. Move the same conformance into and out of scope
            // from both ends, without a source import between these packages.
            std::fs::write(
                &concrete,
                format!("{worker}func /* receiver */\n(W) M() {{}}\n"),
            )
            .unwrap();
            discover_lifecycle(path, &["--files", "worker/worker.go"]);
            let added_method = structural_witness(path, "W.M");
            std::fs::write(&contract, method.replace("M /* selector */", "Missing")).unwrap();
            discover_lifecycle(path, &["--files", "api/api.go"]);
            std::fs::write(&contract, method).unwrap();
            discover_lifecycle(path, &["--files", "api/api.go"]);
            let added_contract = structural_witness(path, "W.M");
            std::fs::remove_dir_all(path.join(".rgctl")).unwrap();
            discover_lifecycle(path, &[]);
            let cold = structural_witness(path, "W.M");
            assert_eq!(cold, (true, true));
            assert_eq!((added_method, added_contract), (cold, cold));
        }
    }
}

#[test]
fn go_signature_uses_the_imported_package_declaration_as_its_default_qualifier() {
    let repos = copy_fixture("cross_module");
    let app = repos.path().join("app");
    let dep = repos.path().join("dep");
    std::fs::write(app.join("go.mod"),
        "module example.org/project\n\ngo 1.23\nrequire example.org/project/dep/v2 v2.0.0\nreplace example.org/project/dep/v2 => ../dep\n").unwrap();
    std::fs::write(
        dep.join("go.mod"),
        "module example.org/project/dep/v2\n\ngo 1.23\n",
    )
    .unwrap();
    std::fs::write(app.join("main.go"), "package main\nimport \"example.org/project/dep/v2\"\ntype I interface{ M(paint.Token) }\nfunc FromDirect(){paint.B();paint.Generic[int](1)}\nfunc main(){ var i I=paint.W{}; i.M(paint.Token{}); FromDirect() }\n").unwrap();
    std::fs::write(
        dep.join("w.go"),
        "package paint\ntype W struct{}\nfunc(W) M(Token){}\nfunc B(){}\nfunc Generic[T any](t T){}\n",
    )
    .unwrap();
    std::fs::write(dep.join("token.go"), "package paint\ntype Token struct{}\n").unwrap();
    let joint = tempfile::tempdir().unwrap();
    let nested = joint.path().join("dep/v2");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(
        joint.path().join("go.mod"),
        "module example.org/project\n\ngo 1.23\n",
    )
    .unwrap();
    for file in ["w.go", "token.go"] {
        std::fs::copy(dep.join(file), nested.join(file)).unwrap();
    }
    std::fs::copy(app.join("main.go"), joint.path().join("main.go")).unwrap();
    let decoy = joint.path().join("decoy");
    std::fs::create_dir(&decoy).unwrap();
    std::fs::write(decoy.join("b.go"), "package decoy\nfunc B(){}\n").unwrap();
    for root in [joint.path(), &app, &dep] {
        discover_lifecycle(root, &["--with-operands"]);
    }
    for (root, file) in [(&app, "main.go"), (&dep, "w.go"), (&dep, "token.go")] {
        std::fs::remove_file(root.join(file)).unwrap();
    }
    let merged = tempfile::tempdir().unwrap();
    command_output(
        std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
            .arg("merge")
            .args([&app, &dep])
            .arg("--output-dir")
            .arg(merged.path()),
    );
    let calls = |root: &std::path::Path| {
        let view = View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
        let source = view.endpoint("FromDirect", true).unwrap();
        for name in ["paint.B", "paint.Generic"] {
            let target = view.endpoint(name, true).unwrap();
            assert!(
                view.edges
                    .contains(&(source, target, rgctl_graph::schema::EdgeType::Calls)),
                "missing direct call to {name} in {}",
                root.display()
            );
        }
        if let Some(decoy) = view.endpoint("decoy.B", true) {
            assert!(
                !view
                    .edges
                    .contains(&(source, decoy, rgctl_graph::schema::EdgeType::Calls))
            );
        }
    };
    // GOPATH may contain several source roots. The second root in this list
    // supplies both packages and contains no module manifest.
    let roots = tempfile::tempdir().unwrap();
    let gopath = roots.path().join("admitted");
    let src = gopath.join("src");
    let caller = src.join("example.org/project");
    let package = caller.join("dep/v2");
    std::fs::create_dir_all(&package).unwrap();
    for file in ["w.go", "token.go"] {
        std::fs::copy(nested.join(file), package.join(file)).unwrap();
    }
    std::fs::copy(joint.path().join("main.go"), caller.join("main.go")).unwrap();
    command_output(
        std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
            .current_dir(&src)
            .env("GO111MODULE", "off")
            .env(
                "GOPATH",
                std::env::join_paths([roots.path().join("empty"), gopath]).unwrap(),
            )
            .args(["discover", ".", "-l", "go", "--with-operands"]),
    );
    assert_eq!(
        structural_witness(&src, "W.M"),
        (true, true),
        "Go path source roots"
    );
    // With duplicated import paths, the first GOPATH root chooses the nominal
    // Token identity. A warm graph must publish the new owner when order changes.
    let other_root = roots.path().join("other");
    let alternative = other_root.join("src/example.org/project/dep/v2");
    std::fs::create_dir_all(&alternative).unwrap();
    for file in ["w.go", "token.go"] {
        std::fs::copy(nested.join(file), alternative.join(file)).unwrap();
    }
    let original_root = src.parent().unwrap();
    for (preferred, fallback, expected) in [
        (original_root, other_root.as_path(), "admitted"),
        (other_root.as_path(), original_root, "other"),
    ] {
        command_output(
            std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(roots.path())
                .env("GO111MODULE", "off")
                .env(
                    "GOPATH",
                    std::env::join_paths([preferred, fallback]).unwrap(),
                )
                .args(["discover", ".", "-l", "go"]),
        );
        let view = View::load(&roots.path().join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
        let contract = view.endpoint("I.M", true).unwrap();
        let winners: Vec<_> = view
            .edges
            .iter()
            .filter(|(_, to, kind)| {
                *to == contract && *kind == rgctl_graph::schema::EdgeType::Overrides
            })
            .map(|(from, _, _)| {
                let path = view.nodes[from].file_path.as_deref().unwrap();
                std::path::Path::new(path)
                    .ends_with(format!("{expected}/src/example.org/project/dep/v2/w.go"))
            })
            .collect();
        assert_eq!(winners, [true], "GOPATH should select {expected}");
    }
    // Discover each root independently, then merge after removing all source.
    // This time the preferred package arrives after its same-named alternative.
    let consumer = tempfile::tempdir().unwrap();
    std::fs::copy(caller.join("main.go"), consumer.path().join("main.go")).unwrap();
    for root in [consumer.path(), package.as_path(), alternative.as_path()] {
        command_output(
            std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .env("GO111MODULE", "off")
                .env(
                    "GOPATH",
                    std::env::join_paths([&other_root, original_root]).unwrap(),
                )
                .args(["discover", ".", "-l", "go", "--with-operands"]),
        );
    }
    std::fs::remove_file(consumer.path().join("main.go")).unwrap();
    for root in [&package, &alternative] {
        for file in ["w.go", "token.go"] {
            std::fs::remove_file(root.join(file)).unwrap();
        }
    }
    let merge = |inputs: &[&std::path::Path]| {
        let out = tempfile::tempdir().unwrap();
        command_output(
            std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .arg("merge")
                .args(inputs)
                .arg("--output-dir")
                .arg(out.path()),
        );
        out
    };
    let winners = |root: &std::path::Path| {
        use rgctl_graph::schema::EdgeType;
        let view = View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
        let caller = view.endpoint("FromDirect", true).unwrap();
        let contract = view.endpoint("I.M", true).unwrap();
        let mut calls = Vec::new();
        let mut methods = Vec::new();
        let mut membership = Vec::new();
        let iface = view.endpoint("I", false).unwrap();
        for &(from, to, kind) in &view.edges {
            let preferred = |id| {
                view.nodes[&id]
                    .file_path
                    .as_deref()
                    .unwrap()
                    .contains("/other/src/")
            };
            if kind == EdgeType::Calls && from == caller && view.nodes[&to].name.as_str() == "B" {
                calls.push(preferred(to));
            } else if kind == EdgeType::Overrides
                && to == contract
                && view.nodes[&from].name.as_str() == "M"
            {
                methods.push(preferred(from));
            } else if kind == EdgeType::Implements
                && to == iface
                && view.nodes[&from].name.as_str() == "W"
            {
                membership.push(preferred(from));
            }
        }
        calls.sort_unstable();
        methods.sort_unstable();
        membership.sort_unstable();
        (calls, methods, membership)
    };
    let direct = merge(&[consumer.path(), &package, &alternative]);
    let partial = merge(&[consumer.path(), &package]);
    let staged = merge(&[partial.path(), &alternative]);
    let selected = (vec![true], vec![true], vec![true]);
    assert_eq!(
        (
            winners(direct.path()),
            winners(partial.path()),
            winners(staged.path())
        ),
        (selected.clone(), (vec![], vec![], vec![]), selected),
        "source-free calls, overrides and membership must follow the caller's selected GOPATH root"
    );
    calls(joint.path());
    calls(merged.path());
    let memberships = |root: &std::path::Path| structural_witness(root, "W.M");
    assert_eq!(
        (memberships(joint.path()), memberships(merged.path())),
        ((true, true), (true, true))
    );
}

#[test]
fn scoped_updates_follow_go_package_arrival_and_removal_on_a_fixed_search_path() {
    use std::fs;
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let import = "src/example.org/paint/v2";
    let first = root.join("first");
    let second = root.join("second");
    // Keep both search roots present. Only the imported package directory changes.
    fs::create_dir_all(first.join("src")).unwrap();
    fs::create_dir_all(root.join("app")).unwrap();
    fs::create_dir_all(second.join(import)).unwrap();
    let package = "package paint\nfunc B(){}\n";
    fs::write(second.join(import).join("b.go"), package).unwrap();
    fs::write(root.join("app/main.go"), "package main\nimport \"example.org/paint/v2\"\nfunc Direct(){paint.B()}\nfunc main(){Direct()}\n").unwrap();
    let visit = |flags: &[&str]| {
        command_output(
            std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .env("GO111MODULE", "off")
                .env("GOPATH", std::env::join_paths([&first, &second]).unwrap())
                .args(["discover", ".", "-l", "go"])
                .args(flags),
        );
        let view = View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
        let caller = view.endpoint("Direct", true).unwrap();
        view.edges
            .iter()
            .filter(|(from, to, edge)| {
                *from == caller
                    && view.nodes[to].name == "B"
                    && *edge == rgctl_graph::schema::EdgeType::Calls
            })
            .map(|(_, to, _)| {
                let path = std::path::Path::new(view.nodes[to].file_path.as_deref().unwrap());
                if path.ends_with(format!("first/{import}/b.go")) {
                    "first"
                } else if path.ends_with(format!("second/{import}/b.go")) {
                    "second"
                } else {
                    "other"
                }
            })
            .collect::<Vec<_>>()
    };
    let before = visit(&[]);
    fs::create_dir_all(first.join(import)).unwrap();
    fs::write(first.join(import).join("b.go"), package).unwrap();
    let delta = format!("first/{import}/b.go");
    let added = visit(&["--files", &delta]);
    fs::remove_dir_all(first.join(import)).unwrap();
    let removed = visit(&["--files", &delta]);
    assert_eq!(
        [before, added, removed],
        [vec!["second"], vec!["first"], vec!["second"]]
    );
}

#[test]
fn synthesized_go_snapshots_keep_separate_resolution_contexts_across_updates() {
    use rgctl_incremental::{file_tracker::ChangeSet, updater::IncrementalUpdater};
    use std::fs;
    let source = tempfile::tempdir().unwrap();
    let root = source.path();
    let provider = root.join("dep/v2");
    fs::create_dir_all(&provider).unwrap();
    let module = |name: &str| {
        fs::write(
            root.join("go.mod"),
            format!("module example.org/{name}\n\ngo 1.23\n"),
        )
        .unwrap()
    };
    module("app");
    fs::write(
        root.join("app.go"),
        "package app\nimport \"example.org/app/dep/v2\"\ntype I interface{ M(paint.Token) }\n",
    )
    .unwrap();
    fs::write(
        provider.join("w.go"),
        "package paint\ntype Token struct{}\ntype W struct{}\nfunc(W) M(Token){}\n",
    )
    .unwrap();
    discover_lifecycle(root, &[]);
    let live = root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE);
    let stamp = root.join(".rgctl/extraction_semantics.json");
    let previous = (fs::read(&live).unwrap(), fs::read(&stamp).unwrap());
    let mut registry = rgctl_registry::LanguageRegistry::new();
    rgctl_lang_go::register(&mut registry);
    let updater = IncrementalUpdater::new(std::sync::Arc::new(registry));
    let scratch = tempfile::tempdir().unwrap();
    let matches_contract = |path: &std::path::Path| {
        let view = View::load(path);
        let body = view.endpoint("W.M", true).unwrap();
        let contract = view.endpoint("I.M", true).unwrap();
        view.edges
            .contains(&(body, contract, rgctl_graph::schema::EdgeType::Overrides))
    };
    assert!(matches_contract(&live));
    for initial in [
        ChangeSet::default(),
        ChangeSet {
            changed: vec!["app.go".into()],
            ..Default::default()
        },
    ] {
        let first = scratch.path().join("first.bin");
        let second = scratch.path().join("second.bin");
        let check = scratch.path().join("check.bin");
        let synth = |base: &std::path::Path, out: &std::path::Path, changes| {
            updater
                .apply_change_set_to_snapshot(
                    base,
                    out,
                    &scratch.path().join("work"),
                    root,
                    changes,
                )
                .unwrap()
        };
        synth(&live, &first, initial);
        module("different");
        synth(&first, &second, ChangeSet::default());
        module("app");
        let untouched = synth(&first, &check, ChangeSet::default());
        assert_eq!(
            (
                matches_contract(&first),
                matches_contract(&second),
                untouched.files_affected()
            ),
            (true, false, 0)
        );
        assert_eq!(
            (fs::read(&live).unwrap(), fs::read(&stamp).unwrap()),
            previous
        );
    }
}

#[test]
fn empty_interface_membership_is_projected_without_storing_pairs() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    std::fs::write(
        root.join("main.go"),
        "package demo\ntype Marker interface{}\ntype Embedded interface{Marker}\ntype Numeric interface{~int}\ntype Worker struct{}\ntype Backup struct{}\n",
    ).unwrap();
    discover_lifecycle(root, &[]);
    let view = View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
    let worker = view.endpoint("Worker", false).unwrap();
    let marker = view.endpoint("Marker", false).unwrap();
    let embedded = view.endpoint("Embedded", false).unwrap();

    for (symbol, direction, side, expected) in [
        ("Worker", "out", "target", ["Embedded", "Marker"]),
        ("Marker", "in", "source", ["Backup", "Worker"]),
        ("Embedded", "in", "source", ["Backup", "Worker"]),
    ] {
        let result = super::super::command_output(
            std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args([
                    "-f",
                    "json",
                    "relations",
                    symbol,
                    "--edge",
                    "implements",
                    "--direction",
                    direction,
                ]),
        );
        let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let actual: std::collections::BTreeSet<_> = json["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|edge| edge[side]["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            actual,
            expected.into_iter().collect(),
            "{symbol} {direction}"
        );
    }

    for contract in [marker, embedded] {
        assert!(!view.edges.contains(&(
            worker,
            contract,
            rgctl_graph::schema::EdgeType::Implements
        )));
    }
}

#[test]
fn go_embedded_any_resolves_in_its_package_scope() {
    use std::{fs, process::Command};

    for (shadowed, expected) in [(true, &["Worker"][..]), (false, &["Backup", "Worker"][..])] {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        fs::write(
            root.join("main.go"),
            "package demo\ntype Contract interface{ any }\ntype Backup struct{}\n\
             type Worker struct{}\nfunc (Worker) Run() {}\n",
        )
        .unwrap();
        if shadowed {
            fs::write(
                root.join("requirement.go"),
                "package demo\ntype any interface{ Run() }\n",
            )
            .unwrap();
        }
        discover_lifecycle(root, &[]);
        let result = command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args([
                    "-f",
                    "json",
                    "relations",
                    "Contract",
                    "--edge",
                    "implements",
                    "--direction",
                    "in",
                ]),
        );
        let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let actual: std::collections::BTreeSet<_> = json["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|edge| edge["source"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            actual,
            expected.iter().copied().collect(),
            "package-level any declared: {shadowed}"
        );
    }
}

#[test]
fn go_empty_interface_inventory_matches_projected_relations() {
    use std::{fs, process::Command};

    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    fs::write(
        root.join("main.go"),
        "package demo\ntype Marker interface{}\ntype Embedded interface{Marker}\n\
         type Worker struct{}\ntype Backup struct{}\n",
    )
    .unwrap();
    discover_lifecycle(root, &[]);
    let run = |args: &[&str]| {
        let output = command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args(["-f", "json"])
                .args(args),
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let relations = run(&["relations", "--edge", "implements", "--limit", "1"]);
    let inventory = run(&["inventory", "--by", "edge"]);
    let implements = inventory["counts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|bucket| bucket["key"] == "implements")
        .unwrap();

    // The limit bounds the rows returned while both views count the logical pairs.
    assert_eq!(relations["edges"].as_array().unwrap().len(), 1);
    assert_eq!(relations["total"], 4);
    assert_eq!(implements["count"], relations["total"]);
}

#[test]
fn incremental_go_selector_context_ignores_unrelated_comment_tokens() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    for dir in ["api", "impls", "unrelated"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    std::fs::write(
        root.join("go.mod"),
        "module example.org/narrow\n\ngo 1.23\n",
    )
    .unwrap();
    std::fs::write(
        root.join("api/api.go"),
        "package api\ntype Contract interface{Missing()}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("impls/worker.go"),
        "package impls\ntype Worker struct{}\nfunc (Worker) Run() {}\n",
    )
    .unwrap();
    let unrelated = "package unrelated\ntype Other interface{Close()}\ntype Local struct{}\nfunc (Local) Close() {}\n";
    std::fs::write(root.join("unrelated/other.go"), unrelated).unwrap();
    discover_lifecycle(root, &[]);
    std::fs::write(
        root.join("api/api.go"),
        "package api\n// Close describes an unrelated operation.\ntype Contract interface{Run()}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("unrelated/other.go"),
        format!("{unrelated}func Unexpected() {{}}\n"),
    )
    .unwrap();
    discover_lifecycle(root, &["--files", "api/api.go"]);
    let view = View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
    assert!(view.implements("Worker", "Contract"));
    assert_eq!(
        view.endpoint("Unexpected", true),
        None,
        "an unrelated file was selected for extraction"
    );
}
