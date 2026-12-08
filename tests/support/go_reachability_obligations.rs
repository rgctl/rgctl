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
fn go_method_file_deletion_exposes_a_promoted_implementation() {
    check_promoted_method_after_file_deletion("Do()");
}

#[test]
fn go_method_file_deletion_restores_the_contract_to_body_candidate() {
    // Only Outer has Mark. A.Do cannot qualify through A independently.
    check_promoted_method_after_file_deletion("Do(); Mark()");
}

fn check_promoted_method_after_file_deletion(contract: &str) {
    use rgctl_analysis::go_reachability::{GoReachability, GoReachabilityResult::Candidate};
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
    discover(incremental.path(), &["--with-cfg"]);
    assert!(
        !snapshot(incremental.path())
            .implementation_check("Outer", "I")
            .represented
    );
    fs::remove_file(removed).unwrap();
    discover(incremental.path(), &["--files", "b.go"]);

    discover(clean.path(), &["--with-cfg"]);
    for root in [clean.path(), incremental.path()] {
        // Read the base facts before an archive refresh can change the snapshot.
        let view = snapshot(root);
        assert!(view.endpoint("B.Do", true).is_none());
        let body = view.endpoint("A.Do", true).unwrap();
        let method = view.endpoint("I.Do", true).unwrap();
        let implements = view.implementation_check("Outer", "I").represented;
        let overrides = view.edges.contains(&(body, method, EdgeType::Overrides));
        if root == incremental.path() {
            discover(root, &["--with-cfg"]);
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
fn supplying_a_callback_is_distinct_from_invoking_it() {
    let repo = tempfile::tempdir().unwrap();
    let source = repo.path().join("main.go");
    fs::write(&source, "package main\nfunc Save() {}\nfunc Load() {}\nfunc Clear() {}\nfunc Invoke(f func()) { f() }\nfunc one() { Invoke(Save) }\nfunc two() { Invoke(Load) }\n").unwrap();
    let (mut view, _) = fixture_snapshot(repo.path(), &[source]);
    view.combined = view.combined.take().map(|q| q.with_complete_callers());
    let id = |name| view.endpoint(name, true).unwrap();
    assert!(
        view.nodes
            .values()
            .all(|n| n.node_type != rgctl_graph::schema::NodeType::CallableSet)
    );
    assert!(view.edges.contains(&(
        id("one"),
        id("Save"),
        rgctl_graph::schema::EdgeType::References
    )));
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

#[test]
fn shadowed_and_indexed_calls_keep_their_procedural_candidates() {
    let repo = tempfile::tempdir().unwrap();
    let file = repo.path().join("shadow.go");
    let source = r#"package demo
func helper() {}
func Shadowed(callback func()) { if helper := callback; helper != nil { helper() } }
func Identity[T any](value T) T { return value }
func Indexed(Identity []func(int) int) int { return Identity[0](1) }
func IndexedIdentifier(Identity []func(int) int, int int) int { return Identity[int](1) }
"#;
    fs::write(&file, source).unwrap();
    let (view, _) = fixture_snapshot(repo.path(), &[file]);
    let id = |name| view.endpoint(name, true).unwrap();
    let query = view.combined.as_ref().unwrap();
    for (caller, spelling, expected) in [
        ("Shadowed", "helper() }", "helper"),
        ("Indexed", "Identity[0](1)", "Identity"),
        ("IndexedIdentifier", "Identity[int](1)", "Identity"),
    ] {
        let at = source.find(spelling).unwrap() as u32;
        assert!(
            query
                .invocation_candidates(id(caller), at)
                .contains(&id(expected)),
            "{caller} at {at}"
        );
    }
}

#[test]
fn go_methods_and_callable_values_resolve_across_files() {
    use rgctl_graph::schema::EdgeType;
    let repo = tempfile::tempdir().unwrap();
    let files = ["types.go", "methods.go"].map(|f| repo.path().join(f));
    fs::write(&files[0], "package demo\ntype Work struct{}\ntype Action interface { Do() }\nfunc Execute(a Action) { a.Do() }\nfunc Save() {}\nfunc Generic[T any](v T) {}\ntype Job struct { callbacks []func() }\nfunc Field(j Job) { j.callbacks[0]() }\nfunc Global() { active() }\nfunc Indexed(i int) { handlers[i]() }\n").unwrap();
    fs::write(&files[1], "package demo\nfunc (Work) Do() {}\nvar active = Save\nvar handlers = []func(){Save}\nfunc Explicit() { Generic[int](1) }\n").unwrap();
    let (view, _) = fixture_snapshot(repo.path(), &files);
    assert!(view.implementation_check("Work", "Action").represented);
    let id = |name| view.endpoint(name, true).unwrap();
    assert!(
        view.edges
            .contains(&(id("Work.Do"), id("Action.Do"), EdgeType::Overrides))
    );
    assert!(
        view.edges
            .contains(&(id("Explicit"), id("Generic"), EdgeType::Calls))
    );
    for caller in ["Indexed", "Field", "Global"] {
        assert!(
            !view
                .edges
                .contains(&(id(caller), id("Save"), EdgeType::Calls))
        );
        assert!(
            view.path_check(
                caller,
                "Save",
                "GO-F",
                None,
                "candidate_execution_path",
                Some((id(caller), id("Save")))
            )
            .represented,
            "{caller}"
        );
    }
}

#[test]
fn procedural_candidates_survive_refresh_and_merge_and_drop_removed_adapters() {
    use rgctl_analysis::go_reachability::GoReachability;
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
    discover(repo.path(), &["--with-cfg"]);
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
    discover(repo.path(), &["--with-cfg"]);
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
    discover(repo.path(), &["--with-cfg"]);
    check(repo.path(), false);
}

#[test]
fn absence_requires_complete_invocation_coverage_of_every_reached_body() {
    use rgctl_analysis::go_reachability::GoReachabilityResult::*;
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

mod witnesses {
    use super::*;
    use rgctl_analysis::go_reachability::{GoReachability, GoReachabilityResult::Candidate};
    use rgctl_graph::schema::EdgeType;
    use std::{path::Path, process::Command};

    fn discover(root: &Path) -> View {
        super::super::command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args(["discover", ".", "-l", "go", "--with-cfg"]),
        );
        let mut view = View::load(&root.join(".rgctl").join(SNAPSHOT_FILE));
        view.combined = GoReachability::open(root).unwrap();
        view
    }

    fn call_site(case: &str, caller: &str, call: &str, target: &str, initializer: bool) {
        let fixture = copy_fixture(&format!("witnesses/{case}"));
        let view = discover(fixture.path());
        let source = fs::read_to_string(fixture.path().join("main.go")).unwrap();
        let offset = source.find(call).unwrap() as u32;
        let from = view.endpoint(caller, !initializer).unwrap();
        let to = view.endpoint(target, true).unwrap();
        let combined = view.combined.unwrap();
        assert!(
            combined.invocation_candidates(from, offset).contains(&to),
            "{case}: {caller} must include {target} at {call}"
        );
        assert_eq!(combined.assess(&[from], to), Candidate);
        assert!(!view.edges.contains(&(from, to, EdgeType::Calls)));
    }

    mod remaining {
        use super::*;

        mod review_structural {
            use super::*;
            include!("go_review_structural.rs");
        }

        mod review_procedural {
            use super::*;
            include!("go_review_procedural.rs");
        }

        mod review_lifecycle {
            include!("go_review_lifecycle.rs");
        }

        #[test]
        fn review_package_initializers_keep_each_executable_declaration() {
            use rgctl_graph::schema::NodeType;
            let repo = tempfile::tempdir().unwrap();
            let source = "package main\nfunc First() int { return 1 }\nfunc Second() int { return 2 }\nvar _ = First()\nvar _ = Second()\nfunc init() { Second() }\nfunc init() { Second() }\nfunc main() {}\n";
            fs::write(repo.path().join("main.go"), source).unwrap();
            let view = discover(repo.path());
            let query = view.combined.as_ref().unwrap();
            for (site, name, kind, callee) in [
                ("_ = First()", "_", NodeType::Variable, "First"),
                ("_ = Second()", "_", NodeType::Variable, "Second"),
                ("func init()", "init", NodeType::Function, "Second"),
            ] {
                for (offset, _) in source.match_indices(site) {
                    let initializer = view
                        .nodes
                        .values()
                        .find(|n| {
                            n.node_type == kind
                                && n.name == name
                                && n.start_byte == Some(offset as u32)
                        })
                        .unwrap_or_else(|| panic!("missing {name} source origin at {offset}"));
                    let target = view.endpoint(callee, true).unwrap();
                    assert!(
                        view.edges
                            .contains(&(initializer.id, target, EdgeType::Calls))
                    );
                    assert_eq!(query.assess(&[initializer.id], target), Candidate);
                }
            }
        }

        fn reviewed(case: &str) -> tempfile::TempDir {
            copy_fixture(&format!("witnesses/review/{case}"))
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
        fn method_expression_binds_callback_in_a_complete_program() {
            let repo = reviewed("methodexpr");
            let src = fs::read_to_string(repo.path().join("main.go")).unwrap();
            let mut view = discover(repo.path());
            view.combined = view.combined.take().map(|q| q.with_complete_callers());
            for callback in ["A", "B"] {
                require_candidate(&view, "W.Invoke", callback, &src, "f()");
            }
        }

        #[test]
        #[ignore = "requires Go toolchain to execute the review programs"]
        fn reviewed_programs_execute_the_required_bodies() {
            let mut cases = std::collections::BTreeSet::new();
            for (case, tag, output) in [
                ("ptrwrite", "", "true"),
                ("deferresult", "", "true"),
                ("reflectformal", "", "true"),
                ("reflectreturn", "", "true"),
                ("arraylen", "", "true"),
                ("parens", "", "true"),
                ("iforder", "", "true"),
                ("nestedalias", "", "true"),
                ("provider-full", "", "true"),
                ("alternating-alias", "", "true"),
                ("adapter", "", "true"),
                ("sigalias", "", "W.M"),
                ("alternating-alias", "alpha", "true"),
                ("depth2", "", "1"),
                ("depth2", "alpha", "2"),
                ("cgo", "", "2"),
                ("cgo", "with_cgo", "1"),
                ("importvar", "", "true"),
                ("bareret", "", "true"),
                ("builtin", "", "true"),
                ("rawsig", "", "true"),
                ("impname", "", "true"),
                ("tagged", "", "true"),
                ("tagged", "alpha", "true"),
                ("makefunc", "", "true"),
                ("refcallvalue", "", "true"),
                ("qualified", "", "entered Writer.Save"),
                ("methodexpr", "", "entered B"),
                ("promoted", "", "Right.M"),
                ("promoted", "alpha", "Left.M"),
                ("partial", "", "true"),
                ("rename", "", "B"),
            ] {
                cases.insert(case.to_owned());
                let fixture = reviewed(case);
                let mut dir = fixture.path().to_owned();
                if case == "partial" {
                    fs::write(
                        dir.join("driver.go"),
                        "package main\nfunc main(){Invoke(B);println(Ran)}",
                    )
                    .unwrap();
                }
                if case == "rename" {
                    dir = dir.join("driver");
                    fs::create_dir(&dir).unwrap();
                    fs::write(dir.join("main.go"), "package main\nimport \"example.test/libs\"\nfunc main(){libs.W{}.Invoke(libs.B)}").unwrap();
                }
                let module = fixture.path().join("go.mod").exists();
                let run = super::super::super::command_output(
                    super::super::super::go_command()
                        .current_dir(dir)
                        .env(
                            "CGO_ENABLED",
                            if case == "cgo" && tag == "with_cgo" {
                                "1"
                            } else {
                                "0"
                            },
                        )
                        .env("GO111MODULE", if module { "on" } else { "off" })
                        .args(["run", "-tags", tag, "."]),
                );
                assert_eq!(
                    String::from_utf8(run.stderr).unwrap().trim(),
                    output,
                    "{case}"
                );
            }
            let fixtures = super::super::super::regression_root().join("witnesses/review");
            assert_eq!(
                cases,
                fs::read_dir(fixtures)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect()
            );
        }

        macro_rules! callback {
            ($test:ident, $case:literal, $caller:literal, $call:literal, $target:literal) => {
                #[test]
                fn $test() {
                    let repo = reviewed($case);
                    let src = fs::read_to_string(repo.path().join("main.go")).unwrap();
                    require_candidate(&discover(repo.path()), $caller, $target, &src, $call);
                }
            };
        }
        callback!(
            method_expression_receiver,
            "methodexpr",
            "W.Invoke",
            "f()",
            "B"
        );
        callback!(
            imported_callable_variable,
            "importvar",
            "Invoke",
            "shared.F()",
            "B"
        );
        callback!(named_bare_return, "bareret", "Invoke", "f()}", "B");
        callback!(
            reflection_bound_call,
            "refcallvalue",
            "Invoke",
            "dispatch(nil)",
            "B"
        );
        callback!(
            reflection_makefunc_value,
            "makefunc",
            "Invoke",
            "f(1, 2, 3)",
            "Bridge"
        );
        callback!(
            same_package_omitted_supplier,
            "partial",
            "Invoke",
            "f()",
            "B"
        );

        #[test]
        fn version_44_snapshot_recovers_missing_override_on_normal_discovery() {
            let repo = tempfile::tempdir().unwrap();
            let root = repo.path();
            let file = root.join("main.go");
            let source =
                "package demo\ntype I interface{ M(int) }\ntype W struct{}\nfunc (W) M(int) {}\n";
            fs::write(
                &file,
                source.replace("func (W) M(int)", "func (W) M(string)"),
            )
            .unwrap();
            let stale = discover(root);
            assert!(!stale.implementation_check("W", "I").represented);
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

        fn contract(
            view: &View,
            owner: &str,
            interface: &str,
            implementation: &str,
            declaration: &str,
        ) {
            assert!(
                view.implementation_check(owner, interface).represented,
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
        macro_rules! signature {
            ($test:ident, $case:literal, $owner:literal, $interface:literal, $body:literal, $member:literal) => {
                #[test]
                fn $test() {
                    let repo = reviewed($case);
                    contract(&discover(repo.path()), $owner, $interface, $body, $member);
                }
            };
        }
        signature!(builtin_aliases, "builtin", "W", "I", "W.M", "I.M");
        signature!(
            nested_function_parameter_names,
            "rawsig",
            "W",
            "I",
            "W.M",
            "I.M"
        );
        signature!(different_import_names, "impname", "W", "I", "W.M", "I.M");
        signature!(
            qualified_local_type,
            "qualified",
            "Writer",
            "Store",
            "Writer.Save",
            "Store.Save"
        );

        callback!(correctness_pointer_write, "ptrwrite", "Invoke", "f()", "B");
        callback!(
            correctness_deferred_result,
            "deferresult",
            "Invoke",
            "f()",
            "B"
        );
        callback!(
            correctness_reflect_formal,
            "reflectformal",
            "Dispatch",
            "call(nil)",
            "B"
        );
        callback!(
            correctness_reflect_return,
            "reflectreturn",
            "Dispatch",
            "call(nil)",
            "B"
        );
        callback!(
            correctness_supplied_makefunc,
            "adapter",
            "Invoke",
            "f(1, 2, 3)",
            "Bridge"
        );
        signature!(
            correctness_array_constant,
            "arraylen",
            "W",
            "I",
            "W.M",
            "I.M"
        );
        signature!(
            correctness_parenthesized_type,
            "parens",
            "W",
            "I",
            "W.M",
            "I.M"
        );
        signature!(
            correctness_interface_order,
            "iforder",
            "W",
            "I",
            "W.M",
            "I.M"
        );
        signature!(
            correctness_composite_alias,
            "nestedalias",
            "W",
            "I",
            "W.M",
            "I.M"
        );
        signature!(
            correctness_nested_parameter_alias,
            "sigalias",
            "W",
            "I",
            "W.M",
            "I.M"
        );

        #[test]
        fn correctness_partial_imported_variable() {
            let repo = reviewed("provider-full");
            let src = fs::read_to_string(repo.path().join("main.go")).unwrap();
            require_candidate(&discover(repo.path()), "Invoke", "B", &src, "foreign.F()");
            let partial = tempfile::tempdir().unwrap();
            fs::write(partial.path().join("main.go"), &src).unwrap();
            fs::copy(repo.path().join("go.mod"), partial.path().join("go.mod")).unwrap();
            require_candidate(
                &discover(partial.path()),
                "Invoke",
                "B",
                &src,
                "foreign.F()",
            );
        }

        #[test]
        fn correctness_tagged_alias_chains() {
            let repo = reviewed("alternating-alias");
            let view = discover(repo.path());
            for owner in ["W", "V"] {
                contract(&view, owner, "I", &format!("{owner}.M"), "I.M");
            }
        }

        #[test]
        fn correctness_conditional_promotion_depth() {
            let repo = reviewed("depth2");
            let view = discover(repo.path());
            for body in ["Shallow.M", "DeepBody.M"] {
                contract(&view, "W", "I", body, "I.M");
            }
        }

        #[test]
        fn correctness_implicit_cgo_constraint() {
            let repo = reviewed("cgo");
            let view = discover(repo.path());
            for body in ["L.M", "R.M"] {
                contract(&view, "W", "Contract", body, "Contract.M");
            }
        }

        #[test]
        fn co_admitted_promotions_remain_ambiguous() {
            let repo = reviewed("promoted");
            let right = repo.path().join("right.go");
            let src = fs::read_to_string(&right).unwrap();
            fs::write(right, src.replace("!alpha", "alpha")).unwrap();
            let main = repo.path().join("main.go");
            let src = fs::read_to_string(&main).unwrap();
            fs::write(main, src.replace("Invoke(W{})", "")).unwrap();
            let view = discover(repo.path());
            assert!(!view.implementation_check("W", "I").represented);
        }

        #[test]
        fn qualified_makefunc_value_includes_its_adapter() {
            let repo = reviewed("makefunc");
            let file = repo.path().join("main.go");
            let src = fs::read_to_string(&file)
                .unwrap()
                .replace("import .", "import r")
                .replace("[]Value", "[]r.Value")
                .replace(":= MakeFunc", ":= r.MakeFunc")
                .replace("mk(TypeOf", "mk(r.TypeOf");
            fs::write(file, &src).unwrap();
            require_candidate(
                &discover(repo.path()),
                "Invoke",
                "Bridge",
                &src,
                "f(1, 2, 3)",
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
        fn tagged_aliases_keep_both_witnesses() {
            let repo = reviewed("tagged");
            let view = discover(repo.path());
            for owner in ["W", "V"] {
                contract(&view, owner, "I", &format!("{owner}.M"), "I.M");
            }
        }

        #[test]
        fn mutually_exclusive_promotions_keep_both_witnesses() {
            let repo = reviewed("promoted");
            let view = discover(repo.path());
            for body in ["Left.M", "Right.M"] {
                contract(&view, "W", "I", body, "I.M");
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
    }

    #[test]
    fn indirect_supplier() {
        call_site("formal", "Invoke", "f()", "B", false);
    }
    #[test]
    fn interface_and_direct_calls_supply_callbacks_to_the_same_method() {
        let repo = tempfile::tempdir().unwrap();
        let source = r#"package main

type I interface{ apply(func()) }
type W struct{}

func (W) apply(f func()) { f() }
func A()                 { println("A") }
func B()                 { println("B") }
func direct(w W)         { w.apply(A) }
func indirect(i I)       { i.apply(B) }
func main()              { direct(W{}); indirect(W{}) }
"#;
        fs::write(repo.path().join("main.go"), source).unwrap();
        let view = discover(repo.path());
        let id = |name| view.endpoint(name, true).unwrap();
        let method = id("W.apply");
        let contract = id("I.apply");
        assert!(
            view.edges
                .contains(&(id("direct"), method, EdgeType::Calls))
        );
        assert!(
            view.edges
                .contains(&(id("indirect"), contract, EdgeType::Calls))
        );
        assert!(
            view.edges
                .contains(&(method, contract, EdgeType::Overrides))
        );

        let query = view.combined.as_ref().unwrap();
        let offset = source.find("f()").unwrap() as u32;
        let candidates = query.invocation_candidates(method, offset);
        for name in ["A", "B"] {
            let callback = id(name);
            assert!(!view.edges.contains(&(method, callback, EdgeType::Calls)));
            assert!(
                candidates.contains(&callback),
                "W.apply's f() is missing {name}; candidates: {:?}",
                candidates
                    .iter()
                    .map(|id| view.nodes[id].name.as_str())
                    .collect::<Vec<_>>()
            );
            assert_eq!(query.assess(&[method], callback), Candidate);
        }
    }

    #[test]
    fn outside_supplier() {
        call_site("boundary/client", "Invoke", "f()", "B", false);
    }
    #[test]
    fn deferred_callback() {
        call_site("deferred", "Launch", "f()", "B", false);
    }
    #[test]
    fn dot_imported_reflection_adapter() {
        call_site("reflection", "Invoke", "f(1, 2, 3)", "Bridge", false);
    }
    #[test]
    fn package_initializer() {
        call_site("initial_callback", "Trigger", "callback()", "B", true);
    }

    fn check_contract(view: &View, receiver: &str, expected_owners: usize) {
        let contract = view.endpoint("Contract", false).unwrap();
        let method = view.endpoint("Contract.M", true).unwrap();
        let body = view.endpoint(&format!("{receiver}.M"), true).unwrap();
        let owners: Vec<_> = view
            .nodes
            .values()
            .filter(|n| n.name.as_str() == receiver)
            .collect();
        assert_eq!(owners.len(), expected_owners);
        for owner in owners {
            assert!(
                view.edges
                    .contains(&(owner.id, contract, EdgeType::Implements)),
                "{receiver} in {:?} must implement Contract",
                owner.file_path
            );
        }
        assert!(view.edges.contains(&(body, method, EdgeType::Overrides)));
        assert_eq!(
            view.combined.as_ref().unwrap().assess(&[method], body),
            Candidate
        );
    }

    #[test]
    fn alias_contract_stays_visible_across_a_dot_import() {
        let fixture = tempfile::tempdir().unwrap();
        fs::create_dir(fixture.path().join("api")).unwrap();
        fs::write(
            fixture.path().join("go.mod"),
            "module example.test/app\n\ngo 1.25\n",
        )
        .unwrap();
        fs::write(
            fixture.path().join("api/types.go"),
            "package api\ntype X struct{}\ntype Alias = X\ntype Contract interface { M(Alias) }\n",
        )
        .unwrap();
        fs::write(fixture.path().join("main.go"), "package main\nimport . \"example.test/app/api\"\ntype Worker struct{}\nfunc (Worker) M(Alias) {}\nvar _ Contract = Worker{}\nfunc main() {}\n").unwrap();
        check_contract(&discover(fixture.path()), "Worker", 1);
    }

    #[test]
    fn callback_supplied_through_a_returned_function() {
        let fixture = tempfile::tempdir().unwrap();
        let src = "package main\nfunc A() {}\nfunc B() {}\nfunc Invoke(f func()) { f() }\nfunc Factory() func(func()) { return Invoke }\nfunc main() { Invoke(A); Factory()(B) }\n";
        fs::write(fixture.path().join("main.go"), src).unwrap();
        let view = discover(fixture.path());
        let caller = view.endpoint("Invoke", true).unwrap();
        let body = view.endpoint("B", true).unwrap();
        assert!(
            view.combined
                .unwrap()
                .invocation_candidates(caller, src.find("f()").unwrap() as u32)
                .contains(&body)
        );
    }

    #[test]
    fn alias_equivalent_signature() {
        let fixture = copy_fixture("witnesses/interface");
        check_contract(&discover(fixture.path()), "Worker", 1);
    }

    #[test]
    fn build_union_preserves_alternative_method_bodies() {
        let fixture = copy_fixture("witnesses/union");
        fs::write(
            fixture.path().join("alpha.go"),
            "//go:build alpha\n\npackage main\ntype W struct{}\nfunc (W) M() {}\n",
        )
        .unwrap();
        fs::write(
            fixture.path().join("method.go"),
            "//go:build !alpha\n\npackage main\nfunc (W) M() {}\n",
        )
        .unwrap();
        let view = discover(fixture.path());
        let contract = view.endpoint("Contract", false).unwrap();
        let member = view.endpoint("Contract.M", true).unwrap();
        let owners: Vec<_> = view
            .nodes
            .values()
            .filter(|n| n.name.as_str() == "W")
            .collect();
        let bodies: Vec<_> = view
            .nodes
            .values()
            .filter(|n| n.name.as_str() == "M" && n.id != member)
            .collect();
        assert_eq!((owners.len(), bodies.len()), (2, 2));
        for owner in owners {
            assert!(
                view.edges
                    .contains(&(owner.id, contract, EdgeType::Implements))
            );
        }
        for body in bodies {
            assert!(view.edges.contains(&(body.id, member, EdgeType::Overrides)));
        }
    }

    #[test]
    fn build_union_keeps_each_implementation() {
        for omit in [Some("alpha.go"), Some("other.go"), None] {
            let fixture = copy_fixture("witnesses/union");
            if let Some(file) = omit {
                fs::remove_file(fixture.path().join(file)).unwrap();
            }
            check_contract(
                &discover(fixture.path()),
                "W",
                if omit.is_none() { 2 } else { 1 },
            );
        }
    }

    #[test]
    #[ignore = "requires Go toolchain to execute the regression programs"]
    fn go_executes_each_required_target() {
        for (case, tags, output) in [
            ("formal", "", "true"),
            ("boundary", "", "true"),
            ("deferred", "", "true"),
            ("reflection", "", "true"),
            ("initial_callback", "", "true 1"),
            ("interface", "", "true"),
            ("union", "", "worker"),
            ("union", "alpha", "worker"),
        ] {
            let repo = copy_fixture(&format!("witnesses/{case}"));
            let result = super::super::command_output(
                Command::new("go")
                    .current_dir(repo.path())
                    .env("GOTOOLCHAIN", "local")
                    .env("GOWORK", "off")
                    .env("GOPROXY", "off")
                    .args(["run", "-tags", tags, "."]),
            );
            assert_eq!(
                String::from_utf8(result.stderr).unwrap().trim(),
                output,
                "{case}"
            );
        }
    }
}
