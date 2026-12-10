use std::collections::BTreeSet;

use rgctl::analysis::{
    CfgEdgeType, ControlFlowGraph, DominatorTree, ForwardSlicer, PolicyViolation,
    ProgramDependenceGraph, SliceCriterion, StatementKind, TaintAnalyzer, build_cfg_for_function,
};

fn control_edges(
    pdg: &ProgramDependenceGraph,
    required: &[(&str, &str)],
    forbidden: &[(&str, &str)],
) {
    let label = |id| pdg.nodes[&id].statement.text.trim().trim_end_matches(';');
    let statements: BTreeSet<_> = pdg
        .nodes
        .values()
        .filter(|node| !matches!(node.statement.kind, StatementKind::Parameter(_)))
        .map(|node| label(node.id))
        .collect();
    for &(from, to) in required.iter().chain(forbidden) {
        assert!(
            statements.contains(from) && statements.contains(to),
            "missing endpoint for {from:?} -> {to:?}: {statements:?}"
        );
    }

    let observed: BTreeSet<_> = pdg
        .control_deps
        .iter()
        .filter(|edge| {
            !matches!(
                pdg.nodes[&edge.controller].statement.kind,
                StatementKind::Parameter(_)
            )
        })
        .map(|edge| (label(edge.controller), label(edge.dependent)))
        .collect();
    let missing: Vec<_> = required
        .iter()
        .filter(|edge| !observed.contains(edge))
        .collect();
    let unexpected: Vec<_> = forbidden
        .iter()
        .filter(|edge| observed.contains(edge))
        .collect();
    assert!(
        missing.is_empty() && unexpected.is_empty(),
        "missing: {missing:?}; forbidden: {unexpected:?}; observed: {observed:?}"
    );
}

fn build(language: &str, source: &str) -> (ControlFlowGraph, ProgramDependenceGraph) {
    let cfg = build_cfg_for_function(language, source, "example").expect("build CFG");
    let pdg = ProgramDependenceGraph::build(&cfg, source.as_bytes()).expect("build PDG");
    (cfg, pdg)
}

fn reachable_exits(cfg: &ControlFlowGraph) -> usize {
    let reachable = cfg.reachable_blocks();
    cfg.exits
        .iter()
        .filter(|block| reachable.contains(block))
        .count()
}

#[test]
fn straight_line_has_no_control_dependencies() {
    let (_, pdg) = build("rust", "fn example() { first(); second(); }");
    assert!(pdg.control_deps.is_empty(), "{:?}", pdg.control_deps);
}

#[test]
fn go_if_else_controls_both_arms_and_neither_controls_the_join() {
    let (_, pdg) = build(
        "go",
        r#"package example

func example(flag bool) {
    if flag {
        left()
    } else {
        right()
    }
    joined()
}
"#,
    );
    control_edges(
        &pdg,
        &[("flag", "left()"), ("flag", "right()")],
        &[
            ("flag", "joined()"),
            ("left()", "joined()"),
            ("right()", "joined()"),
            ("left()", "right()"),
            ("right()", "left()"),
        ],
    );
}

#[test]
fn go_if_without_else_does_not_control_the_fallthrough_after_the_join() {
    let (_, pdg) = build(
        "go",
        r#"package example

func example(flag bool) {
    if flag {
        left()
    }
    joined()
}
"#,
    );
    control_edges(
        &pdg,
        &[("flag", "left()")],
        &[("flag", "joined()"), ("left()", "joined()")],
    );
}

const NESTED_BRANCH: &str = r#"fn example(flag: bool, other: bool) {
    if flag {
        if other {
            spin();
        }
        log();
    }
}
"#;

#[test]
fn nested_branch_has_only_direct_control_edges() {
    let (_, pdg) = build("rust", NESTED_BRANCH);
    control_edges(
        &pdg,
        &[("flag", "other"), ("flag", "log()"), ("other", "spin()")],
        &[("flag", "spin()"), ("other", "log()"), ("spin()", "log()")],
    );
}

#[test]
fn forward_slice_follows_nested_control_dependencies_transitively() {
    let (cfg, pdg) = build("rust", NESTED_BRANCH);
    let outer = pdg
        .nodes
        .values()
        .find(|node| node.statement.kind == StatementKind::Branch && node.statement.text == "flag")
        .expect("outer predicate");
    let slice = ForwardSlicer::new(&pdg, &cfg)
        .slice(SliceCriterion {
            variable: "flag".into(),
            line: outer.statement.line,
        })
        .expect("slice from outer predicate");
    let statements: BTreeSet<_> = slice
        .statements
        .iter()
        .map(|id| pdg.nodes[id].statement.text.as_str())
        .collect();
    assert!(
        statements
            .iter()
            .any(|text| text.trim_end_matches(';') == "spin()"),
        "the outer branch transitively controls spin through the inner branch: {statements:?}"
    );
}

#[test]
fn nested_guards_with_multiple_returns_keep_direct_controllers() {
    let (_, pdg) = build(
        "rust",
        r#"fn example(flag: bool, other: bool) -> i32 {
    if flag {
        if other {
            return 1;
        }
        return 2;
    }
    return 3;
}
"#,
    );
    control_edges(
        &pdg,
        &[
            ("flag", "other"),
            ("flag", "return 3"),
            ("other", "return 1"),
            ("other", "return 2"),
        ],
        &[
            ("flag", "return 1"),
            ("flag", "return 2"),
            ("other", "return 3"),
        ],
    );
}

#[test]
fn branch_controls_the_non_returning_arm_and_the_return() {
    let (cfg, pdg) = build(
        "rust",
        r#"fn example(flag: bool) -> i32 {
    if flag {
        loop {
            std::hint::spin_loop();
        }
    }
    1
}
"#,
    );
    assert!(cfg.has_cycle(), "the fixture must contain a loop");
    assert!(
        reachable_exits(&cfg) > 0,
        "the false arm must be able to return"
    );
    control_edges(
        &pdg,
        &[("flag", "std::hint::spin_loop()"), ("flag", "1")],
        &[("std::hint::spin_loop()", "1")],
    );
}

#[test]
fn branch_controls_both_arms_when_neither_can_return() {
    let (cfg, pdg) = build(
        "rust",
        r#"fn example(flag: bool) {
    if flag {
        loop {
            left();
        }
    } else {
        loop {
            right();
        }
    }
}
"#,
    );
    assert_eq!(reachable_exits(&cfg), 0);
    control_edges(
        &pdg,
        &[("flag", "left()"), ("flag", "right()")],
        &[("left()", "right()"), ("right()", "left()")],
    );
}

#[test]
fn branches_inside_a_non_returning_loop_keep_their_join_boundaries() {
    let (cfg, pdg) = build(
        "rust",
        r#"fn example(flag: bool, other: bool) {
    loop {
        if flag {
            if other {
                spin();
            }
            log();
        }
        tick();
    }
}
"#,
    );
    assert_eq!(reachable_exits(&cfg), 0);
    control_edges(
        &pdg,
        &[("flag", "other"), ("flag", "log()"), ("other", "spin()")],
        &[
            ("flag", "spin()"),
            ("other", "log()"),
            ("spin()", "log()"),
            ("flag", "tick()"),
            ("other", "tick()"),
            ("log()", "tick()"),
            ("tick()", "flag"),
        ],
    );
}

#[test]
fn continue_and_fallthrough_are_distinct_paths_back_to_the_loop_header() {
    let (cfg, pdg) = build(
        "rust",
        r#"fn example(retry: bool) {
    loop {
        if retry {
            requeue();
            continue;
        }
        complete_step();
    }
}
"#,
    );
    assert_eq!(reachable_exits(&cfg), 0);
    let header = pdg
        .nodes
        .values()
        .find(|node| node.statement.kind == StatementKind::Branch && node.statement.text == "retry")
        .expect("loop predicate")
        .block;
    assert_eq!(
        cfg.edges
            .iter()
            .filter(|edge| { edge.to == header && edge.edge_type == CfgEdgeType::Jump })
            .count(),
        2,
        "the continue and fallthrough paths must each have a back edge"
    );
    control_edges(
        &pdg,
        &[("retry", "requeue()"), ("retry", "complete_step()")],
        &[
            ("requeue()", "complete_step()"),
            ("complete_step()", "retry"),
            ("continue", "retry"),
        ],
    );
}

fn assert_taint(source: &str, sanitizer_dominates_sink: bool) {
    let (cfg, pdg) = build("python", source);
    let dom = DominatorTree::build(&cfg);
    let shared_pdg = ProgramDependenceGraph::build_with_dominator(&cfg, source.as_bytes(), &dom)
        .expect("build PDG with a precomputed forward dominator tree");
    for (build_path, mut analyzer) in [
        ("standalone", TaintAnalyzer::new(&pdg, &cfg)),
        (
            "shared forward dominance",
            TaintAnalyzer::with_dominator(&shared_pdg, &cfg, dom),
        ),
    ] {
        analyzer.detect_patterns("python");
        let flows = analyzer.analyze();
        assert!(
            !flows.is_empty(),
            "{build_path}: expected a source-to-sink flow"
        );
        let result = analyzer.analyze_with_policy();
        if sanitizer_dominates_sink {
            assert!(
                result.is_ok() && flows.iter().all(|flow| !flow.is_vulnerable()),
                "{build_path}: sanitizer before the sink must cover both arms: {result:?}"
            );
        } else {
            assert!(
                matches!(result, Err(PolicyViolation::SanitizationBypass { .. }))
                    && flows.iter().any(|flow| flow.is_vulnerable()),
                "{build_path}: sanitizer in one arm must leave the other arm uncovered: {result:?}"
            );
        }
    }
}

#[test]
fn taint_keeps_the_bypass_when_only_one_arm_sanitizes() {
    assert_taint(
        r#"def example(request, flag):
    user = request.GET['user']
    if flag:
        user = int(user)
    else:
        audit(user)
    cursor.execute(user)
"#,
        false,
    );
}

#[test]
fn taint_accepts_sanitizer_at_the_join_before_the_sink() {
    assert_taint(
        r#"def example(request, flag):
    user = request.GET['user']
    if flag:
        audit(user)
    else:
        record(user)
    user = int(user)
    cursor.execute(user)
"#,
        true,
    );
}

#[test]
fn taint_does_not_propagate_along_control_edges_alone() {
    let (cfg, pdg) = build(
        "python",
        r#"def example(request):
    user = request.GET['user']
    if user:
        cursor.execute("constant")
        return 1
    return 0
"#,
    );
    control_edges(&pdg, &[("user", r#"cursor.execute("constant")"#)], &[]);
    let mut analyzer = TaintAnalyzer::new(&pdg, &cfg);
    analyzer.detect_patterns("python");
    assert!(
        analyzer.analyze().is_empty(),
        "the user controls execution of the sink without supplying its argument"
    );
}
