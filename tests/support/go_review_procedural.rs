// Regression programs first added against the independently reviewed baseline.
fn procedural(case: &str) -> tempfile::TempDir {
    copy_fixture(&format!("review_procedural/{case}"))
}

fn procedure_candidate(case: &str, caller: &str, call: &str, target: &str, closed: bool) {
    let repo = procedural(case);
    let source = fs::read_to_string(repo.path().join("main.go")).unwrap();
    let mut view = discover(repo.path());
    if closed {
        view.combined = view.combined.take().map(|q| q.with_complete_callers());
    }
    require_candidate(&view, caller, target, &source, call);
}

#[test]
fn procedural_static_evidence_belongs_to_its_occurrence() {
    let repo = procedural("call_binding");
    let source = fs::read_to_string(repo.path().join("main.go")).unwrap();
    let view = discover(repo.path());
    require_candidate(&view, "Field", "B", &source, "a.F()");
    require_candidate(&view, "Qualified", "B", &source, "foreign.F()");
    require_candidate(&view, "Result", "B", &source, "f()");
    // The imported declaration can be outside a source-only inventory.
    fs::remove_dir_all(repo.path().join("foreign")).unwrap();
    require_candidate(
        &discover(repo.path()),
        "Qualified",
        "B",
        &source,
        "foreign.F()",
    );
}

#[test]
fn procedural_address_taken_in_capture_invalidates_outer_definition() {
    procedure_candidate("capture_pointer", "Invoke", "f()", "B", true);
}

#[test]
fn procedural_capture_keeps_lexical_binding_when_package_name_matches() {
    procedure_candidate("capture_shadow", "Invoke.$lambda$0", "Pick()};", "B", true);
}

#[test]
fn procedural_implicit_pointer_receiver_invalidates_function_cell() {
    for closed in [false, true] {
        procedure_candidate("implicit_receiver", "Invoke", "f(1,2,3)", "B", closed);
        procedure_candidate("implicit_receiver", "Stored", "f(4,5,6)", "C", closed);
    }
}

#[test]
fn procedural_unnamed_parameters_retain_native_arity() {
    procedure_candidate("unnamed_formals", "Invoke", "f(1,2,3)", "B", true);
}

#[test]
fn procedural_unnamed_variadic_parameter_remains_flexible() {
    procedure_candidate("variadic_formals", "Invoke", "f(1,2,3)", "B", true);
}

#[test]
fn procedural_method_named_init_remains_a_callable() {
    procedure_candidate("method_init", "Invoke", "methods[0]()", "W.init", true);
}

#[test]
fn procedural_bound_receiver_can_shadow_type_name() {
    for closed in [false, true] {
        procedure_candidate("bound_receiver", "W.Run", "f()", "B", closed);
        procedure_candidate("bound_receiver", "W.Run", "f()", "C", closed);
    }
}

#[test]
fn procedural_multiple_results_bind_all_actual_positions() {
    procedure_candidate("multi_arguments", "Apply", "f()", "B", true);
}

#[test]
fn procedural_reflection_call_keeps_convention_through_storage() {
    procedure_candidate(
        "reflect_storage",
        "Invoke",
        "calls[\"x\"](nil)",
        "Target",
        true,
    );
}

#[test]
fn procedural_reflection_call_can_be_supplied_by_omitted_caller() {
    let repo = procedural("reflect_external");
    fs::remove_file(repo.path().join("driver.go")).unwrap();
    let source = fs::read_to_string(repo.path().join("main.go")).unwrap();
    require_candidate(
        &discover(repo.path()),
        "Invoke",
        "Target",
        &source,
        "call(nil)",
    );
}

#[test]
fn procedural_reflection_bridge_survives_makefunc_storage() {
    procedure_candidate(
        "makefunc_storage",
        "Invoke",
        "ms[0](signature,Bridge)",
        "Bridge",
        true,
    );
}

#[test]
fn procedural_range_yield_survives_capture() {
    let repo = procedural("range_capture");
    let view = discover(repo.path());
    let from = view.endpoint("Sequence", true).unwrap();
    let target = view.endpoint("Visit", true).unwrap();
    assert_eq!(
        view.combined
            .unwrap()
            .with_complete_callers()
            .assess(&[from], target),
        Candidate
    );
}

#[test]
fn procedural_known_function_value_preserves_precision_and_safe_exclusions() {
    use rgctl_analysis::go_reachability::GoReachabilityResult::Excluded;
    let repo = tempfile::tempdir().unwrap();
    let source = "package main\nfunc A(){}\nfunc B(){}\nfunc Entry(){f:=A;f()}\nfunc Closed(){Leaf()}\nfunc Leaf(){}\n";
    fs::write(repo.path().join("main.go"), source).unwrap();
    let view = discover(repo.path());
    let entry = view.endpoint("Entry", true).unwrap();
    let b = view.endpoint("B", true).unwrap();
    let closed = view.endpoint("Closed", true).unwrap();
    let query = view.combined.unwrap().with_complete_callers();
    assert!(
        !query
            .invocation_candidates(entry, source.find("f()").unwrap() as u32)
            .contains(&b)
    );
    assert_eq!(query.assess(&[closed], b), Excluded);
}

#[test]
#[ignore = "requires Go toolchain for independent executable controls"]
fn procedural_programs_execute_the_required_targets() {
    let cases = [
        "call_binding",
        "capture_pointer",
        "capture_shadow",
        "implicit_receiver",
        "unnamed_formals",
        "variadic_formals",
        "method_init",
        "bound_receiver",
        "multi_arguments",
        "reflect_storage",
        "reflect_external",
        "makefunc_storage",
        "range_capture",
        "receive_write",
    ];
    for case in cases {
        let repo = procedural(case);
        let output = super::super::super::super::command_output(
            super::super::super::super::go_command()
                .current_dir(repo.path())
                .env("CGO_ENABLED", "0")
                .args(["run", "."]),
        );
        let actual = String::from_utf8(output.stderr).unwrap();
        assert!(actual.trim().ends_with("true"), "{case}: {actual}");
    }
}

#[test]
fn procedural_known_nil_callable_keeps_its_empty_target_set_until_a_write() {
    let repo = tempfile::tempdir().unwrap();
    let src = "package main\nfunc B(x int){}\nfunc Entry(){var f func(int);f(1)}\nfunc Reassign(){var f func(int);f=B;f(1)}\nfunc Set(p *func(int)){*p=B}\nfunc Escape(){var f func(int);Set(&f);f(1)}\nfunc Deferred(){var f func(int);defer func(){f(1)}();f=B}\nfunc Shadow(){nil:=B; f:=nil; f(2)}\n";
    fs::write(repo.path().join("main.go"), src).unwrap();
    let mut view = discover(repo.path());
    for closed in [false, true] {
        if closed {
            view.combined = view.combined.take().map(|q| q.with_complete_callers());
        }
        let query = view.combined.as_ref().unwrap();
        let b = view.endpoint("B", true).unwrap();
        let entry = view.endpoint("Entry", true).unwrap();
        assert!(
            !query
                .invocation_candidates(entry, src.find("f(1)").unwrap() as u32)
                .contains(&b)
        );
        let shadow = view.endpoint("Shadow", true).unwrap();
        assert!(
            query
                .invocation_candidates(shadow, src.find("f(2)").unwrap() as u32)
                .contains(&b),
            "the identifier nil is locally bound to B"
        );
        for caller in ["Reassign", "Escape", "Deferred"] {
            let from = view.endpoint(caller, true).unwrap();
            assert_eq!(query.assess(&[from], b), Candidate, "{caller}");
        }
    }
}

#[test]
fn procedural_channel_receive_assignment_invalidates_previous_function_value() {
    for closed in [false, true] {
        procedure_candidate("receive_write", "Invoke", "f()", "B", closed);
    }
}
