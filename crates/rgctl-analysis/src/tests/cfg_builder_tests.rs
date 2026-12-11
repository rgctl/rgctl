use super::*;
use crate::cfg::CfgEdgeType;

#[test]
fn annotate_deep_statements_cfg_does_not_overflow() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../example/llvm-project/clang/test/Index/annotate-deep-statements.cpp"
    );
    if !std::path::Path::new(path).exists() {
        return;
    }
    let source = std::fs::read_to_string(path).unwrap();
    let cfg = build_cfg_for_function("cpp", &source, "foo").unwrap();
    assert!(!cfg.blocks.is_empty());
    let dom = crate::DominatorTree::build(&cfg);
    let pdg = crate::ProgramDependenceGraph::build_with_dominator_options(
        &cfg,
        source.as_bytes(),
        &dom,
        crate::PdgBuildOptions::default(),
    )
    .unwrap();
    assert!(!pdg.nodes.is_empty());

    let parsed = ParsedSourceFile::parse("cpp", source.as_bytes()).unwrap();
    assert!(parsed.contains("foo"));
    let cfg2 = parsed.build_cfg("cpp", source.as_bytes(), "foo").unwrap();
    assert!(!cfg2.blocks.is_empty());
}

#[test]
fn test_rust_if_else_cfg() {
    let code = r#"
fn example(x: i32) -> i32 {
    if x > 0 {
        return x;
    } else {
        return -x;
    }
}
"#;
    let cfg = build_cfg_for_function("rust", code, "example").unwrap();
    assert!(cfg.blocks.len() >= 4);
    let if_true = cfg
        .edges
        .iter()
        .filter(|e| e.edge_type == CfgEdgeType::IfTrue)
        .count();
    assert!(if_true >= 1);
}

#[test]
fn test_overload_span_lookup_avoids_reparse_fallback() {
    let code = r#"
public class Overloads {
    public int foo(int x) {
        return x + 1;
    }
    public int foo(String s) {
        return s.length();
    }
}
"#;
    let parsed = ParsedSourceFile::parse("java", code.as_bytes()).unwrap();
    assert!(parsed.contains("foo"));
    let _ = parsed.tree(); // expose tree API

    // Locate each overload's span from the index.
    let locs = &parsed.locations_by_name["foo"];
    assert!(
        locs.len() >= 2,
        "expected two foo overloads, got {}",
        locs.len()
    );
    let mut texts_by_span = Vec::new();
    for loc in locs {
        let cfg = parsed
            .build_cfg_for_node_span("java", code.as_bytes(), "foo", loc.start_line, loc.end_line)
            .unwrap();
        let texts: Vec<String> = cfg
            .blocks
            .values()
            .flat_map(|b| b.statements.iter().map(|s| s.text.clone()))
            .collect();
        texts_by_span.push(texts);
    }
    assert!(
        texts_by_span.iter().any(|texts| {
            texts
                .iter()
                .any(|t| t.contains("x + 1") || t.contains("x+1"))
        }),
        "int overload CFG missing, got {texts_by_span:?}"
    );
    assert!(
        texts_by_span.iter().any(|texts| {
            texts
                .iter()
                .any(|t| t.contains("length") || t.contains("s."))
        }),
        "String overload CFG missing, got {texts_by_span:?}"
    );
    assert_ne!(
        texts_by_span[0], texts_by_span[1],
        "overloads must resolve to distinct CFGs without whole-file re-parse collision"
    );
}

fn non_exit_empty_blocks(cfg: &ControlFlowGraph) -> Vec<BlockId> {
    cfg.blocks
        .values()
        .filter(|b| b.statements.is_empty() && !cfg.exits.contains(&b.id))
        .map(|b| b.id)
        .collect()
}

#[test]
fn test_issue_121_sequential_guard_clauses_no_empty_blocks() {
    // Issue #121: process(x, y) with two if-without-else then return z.
    let code = r#"
fn process(x: i32, y: i32, mut z: i32) -> i32 {
    if x > 0 {
        z = z + 1;
    }
    if y > 0 {
        z = z + 2;
    }
    z
}
"#;
    let cfg = build_cfg_for_function("rust", code, "process").unwrap();
    assert_eq!(
        cfg.blocks.len(),
        7,
        "expected formal entry plus 6 body blocks after empty contraction, got {}:\n{}",
        cfg.blocks.len(),
        cfg.to_dot()
    );
    let empties = non_exit_empty_blocks(&cfg);
    assert!(
        empties.is_empty(),
        "non-exit empty blocks remain: {empties:?}\n{}",
        cfg.to_dot()
    );

    let first_cond = rust_block_ids(&cfg, "x > 0")[0];
    let second_cond = rust_block_ids(&cfg, "y > 0")[0];
    assert!(
        cfg.edges.iter().any(|e| {
            e.from == first_cond && e.to == second_cond && e.edge_type == CfgEdgeType::IfFalse
        }),
        "IfFalse from first guard must land on second condition, edges={:?}",
        cfg.edges
    );
}

#[test]
fn test_nested_if_without_else_no_empty_blocks() {
    let code = r#"
fn nested(a: bool, b: bool) -> i32 {
    if a {
        if b {
            return 1;
        }
    }
    0
}
"#;
    let cfg = build_cfg_for_function("rust", code, "nested").unwrap();
    let empties = non_exit_empty_blocks(&cfg);
    assert!(
        empties.is_empty(),
        "non-exit empty blocks remain: {empties:?}\n{}",
        cfg.to_dot()
    );
    assert!(
        cfg.edges
            .iter()
            .any(|e| e.edge_type == CfgEdgeType::IfFalse),
        "nested if-without-else must keep IfFalse edges"
    );
}

#[test]
fn test_early_return_guard_clauses_direct_iffalse() {
    let code = r#"
fn guards(a: bool, b: bool) -> i32 {
    if a {
        return 1;
    }
    if b {
        return 2;
    }
    3
}
"#;
    let cfg = build_cfg_for_function("rust", code, "guards").unwrap();
    let empties = non_exit_empty_blocks(&cfg);
    assert!(
        empties.is_empty(),
        "non-exit empty blocks remain: {empties:?}\n{}",
        cfg.to_dot()
    );
    let a_cond = rust_block_ids(&cfg, "a")[0];
    let b_cond = rust_block_ids(&cfg, "b")[0];
    assert!(
        cfg.edges
            .iter()
            .any(|e| { e.from == a_cond && e.to == b_cond && e.edge_type == CfgEdgeType::IfFalse }),
        "first guard IfFalse must target second condition"
    );
}

#[test]
fn test_short_circuit_if_without_else_wires_false_to_merge() {
    let code = r#"
fn sc(a: bool, b: bool) -> i32 {
    if a && b {
        return 1;
    }
    0
}
"#;
    let cfg = build_cfg_for_function("rust", code, "sc").unwrap();
    let empties = non_exit_empty_blocks(&cfg);
    assert!(
        empties.is_empty(),
        "non-exit empty blocks remain: {empties:?}\n{}",
        cfg.to_dot()
    );
    let false_edges = cfg
        .edges
        .iter()
        .filter(|e| e.edge_type == CfgEdgeType::IfFalse)
        .count();
    assert!(
        false_edges >= 2,
        "short-circuit && should emit IfFalse from both sides, got {false_edges}"
    );
}

#[test]
fn test_empty_while_body_preserves_back_edge() {
    let code = r#"
fn spin(cond: bool) {
    while cond {}
}
"#;
    let cfg = build_cfg_for_function("rust", code, "spin").unwrap();
    assert!(cfg.has_cycle(), "empty while body must keep loop back-edge");
    let jump_backs = cfg
        .edges
        .iter()
        .filter(|e| e.edge_type == CfgEdgeType::Jump)
        .count();
    assert!(
        jump_backs >= 1,
        "empty loop body must not be infinitely contracted away"
    );
}

#[test]
fn test_rust_loop_has_cycle() {
    let code = r#"
fn loop_example(n: i32) -> i32 {
    let mut sum = 0;
    for i in 0..n {
        sum += i;
    }
    sum
}
"#;
    let cfg = build_cfg_for_function("rust", code, "loop_example").unwrap();
    assert!(cfg.has_cycle());
}

#[test]
fn deep_cpp_call_chain_cfg_does_not_overflow() {
    let depth = 3000;
    let chain = (0..depth).fold(String::from("s()"), |acc, _| format!("{acc}()"));
    let code = format!("int s() {{ return 0; }}\nint deep() {{ return {chain}; }}");
    let cfg = build_cfg_for_function("cpp", &code, "deep").unwrap();
    assert!(!cfg.blocks.is_empty());
}

fn rust_texts(cfg: &ControlFlowGraph) -> Vec<String> {
    cfg.blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.text.clone()))
        .collect()
}

fn rust_kinds(cfg: &ControlFlowGraph) -> Vec<StatementKind> {
    cfg.blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.kind))
        .collect()
}

fn rust_block_ids(cfg: &ControlFlowGraph, needle: &str) -> Vec<BlockId> {
    cfg.blocks
        .values()
        .filter(|b| {
            b.statements
                .iter()
                .any(|s| !matches!(s.kind, StatementKind::Parameter(_)) && s.text.contains(needle))
        })
        .map(|b| b.id)
        .collect()
}

#[test]
fn test_rust_short_circuit_and() {
    let code = r#"
fn sc(a: bool, b: bool) -> i32 {
    if a && b {
        return 1;
    }
    0
}
"#;
    let cfg = build_cfg_for_function("rust", code, "sc").unwrap();
    let texts = rust_texts(&cfg);
    assert!(
        texts.iter().any(|t| t.trim() == "a"),
        "&& left must be its own branch, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.trim() == "b"),
        "&& right must be its own branch, got {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("a && b")),
        "must not keep a && b as one blob, got {texts:?}"
    );
}

#[test]
fn test_rust_if_let_branches() {
    let code = r#"
fn il(opt: Option<i32>) -> i32 {
    if let Some(x) = opt {
        return x;
    }
    0
}
"#;
    let cfg = build_cfg_for_function("rust", code, "il").unwrap();
    assert!(
        cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue)
            && cfg
                .edges
                .iter()
                .any(|e| e.edge_type == CfgEdgeType::IfFalse),
        "if let must split true/false"
    );
    assert!(
        rust_kinds(&cfg).iter().any(|k| *k == StatementKind::Return),
        "if-let body return must lower"
    );
    assert!(
        !rust_texts(&cfg)
            .iter()
            .any(|t| t.trim_start().starts_with("if let Some")),
        "if let must not stay opaque, got {:?}",
        rust_texts(&cfg)
    );
}

#[test]
fn test_rust_match_arms_and_guards() {
    let code = r#"
fn m(opt: Option<i32>) -> i32 {
    match opt {
        Some(v) if v > 0 => return v,
        Some(v) => return v + 1,
        None => return 0,
    }
}
"#;
    let cfg = build_cfg_for_function("rust", code, "m").unwrap();
    let returns = rust_kinds(&cfg)
        .iter()
        .filter(|k| **k == StatementKind::Return)
        .count();
    assert!(
        returns >= 3,
        "each arm return must lower, kinds={:?}",
        rust_kinds(&cfg)
    );
    assert!(
        !rust_texts(&cfg)
            .iter()
            .any(|t| t.contains("Some(v) if v > 0 =>") && t.contains("None")),
        "match must not stay one blob, got {:?}",
        rust_texts(&cfg)
    );
    // Guard condition should appear as its own branch text.
    assert!(
        rust_texts(&cfg)
            .iter()
            .any(|t| t.contains("v > 0") || t.trim() == "v > 0"),
        "match guard must lower, got {:?}",
        rust_texts(&cfg)
    );
    let ret_edges = cfg
        .edges
        .iter()
        .filter(|e| e.edge_type == CfgEdgeType::Return)
        .count();
    assert!(ret_edges >= 3, "Return edges from arms, got {ret_edges}");
}

#[test]
fn test_rust_try_operator_early_return() {
    let code = r#"
fn t() -> Result<i32, ()> {
    let y = foo()?;
    Ok(y)
}
fn foo() -> Result<i32, ()> { Ok(1) }
"#;
    let cfg = build_cfg_for_function("rust", code, "t").unwrap();
    let texts = rust_texts(&cfg);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("foo()?") || t.contains("?")),
        "? must appear as branch, got {texts:?}"
    );
    assert!(
        cfg.edges.iter().any(|e| {
            matches!(
                e.edge_type,
                CfgEdgeType::Return | CfgEdgeType::Exception | CfgEdgeType::IfFalse
            )
        }),
        "? error path must early-exit"
    );
    // Success path should still reach Ok(y) / trailing result.
    assert!(
        texts
            .iter()
            .any(|t| t.contains("Ok(y)") || t.contains("let y")),
        "success path must continue after ?, got {texts:?}"
    );
}

#[test]
fn test_rust_infinite_loop_no_false_exit() {
    let code = r#"
fn forever() -> i32 {
    loop {
        break 1;
    }
}
"#;
    let cfg = build_cfg_for_function("rust", code, "forever").unwrap();
    assert!(cfg.has_cycle() || rust_texts(&cfg).iter().any(|t| t.contains("break")));
    // Header must not offer a false edge out of an infinite loop.
    let break_blocks = rust_block_ids(&cfg, "break");
    assert!(!break_blocks.is_empty(), "break must lower");
    assert!(
        cfg.edges
            .iter()
            .any(|e| break_blocks.contains(&e.from) && e.edge_type == CfgEdgeType::Jump),
        "break must Jump to loop exit"
    );
}

#[test]
fn test_rust_for_in_value_and_cycle() {
    let code = r#"
fn sum(n: i32) -> i32 {
    let mut t = 0;
    for i in 0..n {
        t += i;
    }
    t
}
"#;
    let cfg = build_cfg_for_function("rust", code, "sum").unwrap();
    assert!(cfg.has_cycle());
    let texts = rust_texts(&cfg);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("0..n") || t.contains("for")),
        "iterator value must appear, got {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("t += i") || t.contains("t+=i")),
        "body must lower, got {texts:?}"
    );
}

#[test]
fn test_rust_labeled_break_continue() {
    let code = r#"
fn nested(n: i32) -> i32 {
    let mut s = 0;
    'outer: for i in 0..n {
        loop {
            if i == 0 {
                continue 'outer;
            }
            if i < 0 {
                break 'outer;
            }
            s += 1;
            break;
        }
    }
    s
}
"#;
    let cfg = build_cfg_for_function("rust", code, "nested").unwrap();
    let cont = rust_block_ids(&cfg, "continue 'outer");
    let brk = rust_block_ids(&cfg, "break 'outer");
    assert!(
        !cont.is_empty() && !brk.is_empty(),
        "labeled jumps must lower"
    );
    // continue 'outer should Jump to outer for header (not inner loop).
    assert!(
        cont.iter().any(|c| {
            cfg.edges
                .iter()
                .any(|e| e.from == *c && e.edge_type == CfgEdgeType::Jump)
        }),
        "continue 'outer must Jump"
    );
    assert!(
        brk.iter().any(|b| {
            cfg.edges
                .iter()
                .any(|e| e.from == *b && e.edge_type == CfgEdgeType::Jump)
        }),
        "break 'outer must Jump"
    );
    // Different targets: continue → header cycle path, break → exit (no shared sole target required,
    // but they must not both only target the same empty set).
    let cont_tgts: Vec<_> = cfg
        .edges
        .iter()
        .filter(|e| cont.contains(&e.from) && e.edge_type == CfgEdgeType::Jump)
        .map(|e| e.to)
        .collect();
    let brk_tgts: Vec<_> = cfg
        .edges
        .iter()
        .filter(|e| brk.contains(&e.from) && e.edge_type == CfgEdgeType::Jump)
        .map(|e| e.to)
        .collect();
    assert!(
        cont_tgts.iter().any(|t| !brk_tgts.contains(t))
            || brk_tgts.iter().any(|t| !cont_tgts.contains(t)),
        "continue and break 'outer must target different blocks"
    );
}

#[test]
fn test_rust_panic_macro_exits() {
    let code = r#"
fn boom() {
    panic!("x");
}
"#;
    let cfg = build_cfg_for_function("rust", code, "boom").unwrap();
    assert!(
        rust_texts(&cfg).iter().any(|t| t.contains("panic")),
        "panic! must appear, got {:?}",
        rust_texts(&cfg)
    );
    assert!(
        cfg.edges.iter().any(|e| {
            matches!(
                e.edge_type,
                CfgEdgeType::Exception | CfgEdgeType::Return | CfgEdgeType::Jump
            )
        }),
        "panic! must terminate"
    );
}

#[test]
fn test_rust_await_splits_block() {
    let code = r#"
async fn aw() -> i32 {
    let x = async { 1 }.await;
    x
}
"#;
    let cfg = build_cfg_for_function("rust", code, "aw").unwrap();
    assert!(
        rust_texts(&cfg).iter().any(|t| t.contains("await")),
        "await must appear, got {:?}",
        rust_texts(&cfg)
    );
    assert!(
        cfg.blocks.len() >= 3,
        "await should split basic blocks, blocks={}",
        cfg.blocks.len()
    );
}

#[test]
fn test_rust_while_let_cycle() {
    let code = r#"
fn wl() -> i32 {
    let mut t = 0;
    while let Some(x) = None::<i32> {
        t += x;
    }
    t
}
"#;
    let cfg = build_cfg_for_function("rust", code, "wl").unwrap();
    assert!(cfg.has_cycle(), "while let must cycle");
    assert!(
        rust_texts(&cfg)
            .iter()
            .any(|t| t.contains("t += x") || t.contains("t+=x")),
        "while-let body must lower"
    );
}

#[test]
fn test_python_if_cfg() {
    let code = r#"
def example(x):
    if x > 0:
        return x
    else:
        return -x
"#;
    let cfg = build_cfg_for_function("python", code, "example").unwrap();
    assert!(cfg.blocks.len() >= 4);
}

#[test]
fn test_go_method_if_cfg() {
    let code = r#"
package handler

func (h *AuthHandler) Login(c *gin.Context) {
    if c == nil {
        return
    }
    return
}
"#;
    let cfg = build_cfg_for_function("go", code, "Login").unwrap();
    assert!(cfg.blocks.len() >= 4);
    let if_true = cfg
        .edges
        .iter()
        .filter(|e| e.edge_type == CfgEdgeType::IfTrue)
        .count();
    assert!(if_true >= 1);
}

#[test]
fn test_go_for_loop_has_cycle() {
    let code = r#"
package demo

func Sum(n int) int {
    total := 0
    for i := 0; i < n; i++ {
        total += i
    }
    return total
}
"#;
    let cfg = build_cfg_for_function("go", code, "Sum").unwrap();
    assert!(cfg.has_cycle());
}

fn go_stmt_texts(cfg: &ControlFlowGraph) -> Vec<String> {
    let mut out = Vec::new();
    for b in cfg.blocks.values() {
        for s in &b.statements {
            out.push(s.text.clone());
        }
    }
    out
}

fn go_stmt_kinds(cfg: &ControlFlowGraph) -> Vec<StatementKind> {
    let mut out = Vec::new();
    for b in cfg.blocks.values() {
        for s in &b.statements {
            out.push(s.kind);
        }
    }
    out
}

#[test]
fn test_go_if_initializer_before_condition() {
    let code = r#"
package demo

func IfInit(err error) int {
    if e := err; e != nil {
        return 1
    }
    return 0
}
"#;
    let cfg = build_cfg_for_function("go", code, "IfInit").unwrap();
    let texts = go_stmt_texts(&cfg);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("e := err") || t.contains("e:=err")),
        "if initializer must be its own CFG statement, got {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("e != nil") || t.contains("e!=nil")),
        "condition should appear as branch text, got {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.trim_start().starts_with("if e :=")),
        "whole if_statement should not be one Branch blob, got {texts:?}"
    );
    assert!(
        cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::Return),
        "return in then-branch must create Return edge"
    );
}

#[test]
fn test_go_for_clause_init_cond_update_and_continue() {
    let code = r#"
package demo

func Sum(n int) int {
    total := 0
    for i := 0; i < n; i++ {
        if i == 1 {
            continue
        }
        total += i
    }
    return total
}
"#;
    let cfg = build_cfg_for_function("go", code, "Sum").unwrap();
    let texts = go_stmt_texts(&cfg);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("i := 0") || t.contains("i:=0")),
        "for init must be visited, got {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("i < n") || t.contains("i<n")),
        "for condition must be header branch, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("i++")),
        "for update must appear, got {texts:?}"
    );
    assert!(cfg.has_cycle(), "for must still cycle");

    // continue must target update (or a block that reaches update), not skip update forever.
    let continue_blocks: Vec<_> = cfg
        .blocks
        .values()
        .filter(|b| {
            b.statements
                .iter()
                .any(|s| s.kind == StatementKind::Jump && s.text.contains("continue"))
        })
        .collect();
    assert!(!continue_blocks.is_empty(), "expected continue statement");
    let update_blocks: Vec<_> = cfg
        .blocks
        .values()
        .filter(|b| b.statements.iter().any(|s| s.text.contains("i++")))
        .map(|b| b.id)
        .collect();
    assert!(!update_blocks.is_empty());
    let mut reaches_update = false;
    for b in &continue_blocks {
        for e in &cfg.edges {
            if e.from == b.id && update_blocks.contains(&e.to) {
                reaches_update = true;
            }
        }
    }
    assert!(
        reaches_update,
        "continue must jump to update block containing i++"
    );
}

#[test]
fn test_go_switch_case_bodies_emit_returns() {
    let code = r#"
package demo

func Pick(x int) int {
    switch x {
    case 1:
        return 10
    case 2:
        return 20
    default:
        return 0
    }
}
"#;
    let cfg = build_cfg_for_function("go", code, "Pick").unwrap();
    let kinds = go_stmt_kinds(&cfg);
    assert!(
        kinds
            .iter()
            .filter(|k| **k == StatementKind::Return)
            .count()
            >= 3,
        "each case return must be a Return statement, got {kinds:?}"
    );
    let returns = cfg
        .edges
        .iter()
        .filter(|e| e.edge_type == CfgEdgeType::Return)
        .count();
    assert!(
        returns >= 3,
        "expected Return edges from case bodies, got {returns}"
    );
    assert!(
        !go_stmt_texts(&cfg)
            .iter()
            .any(|t| t.trim_start().starts_with("case 1:")),
        "case arms must not remain opaque Expression blobs"
    );
}

#[test]
fn test_go_switch_initializer_visited() {
    let code = r#"
package demo

func Pick(err error) int {
    switch e := err; e {
    case nil:
        return 0
    default:
        return 1
    }
}
"#;
    let cfg = build_cfg_for_function("go", code, "Pick").unwrap();
    let texts = go_stmt_texts(&cfg);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("e := err") || t.contains("e:=err")),
        "switch initializer must be visited, got {texts:?}"
    );
    assert!(
        go_stmt_kinds(&cfg)
            .iter()
            .any(|k| *k == StatementKind::Return),
        "case body returns must be lowered"
    );
}

fn block_ids_containing(cfg: &ControlFlowGraph, needle: &str) -> Vec<BlockId> {
    cfg.blocks
        .values()
        .filter(|b| b.statements.iter().any(|s| s.text.contains(needle)))
        .map(|b| b.id)
        .collect()
}

fn has_edge_from_text_to_text(cfg: &ControlFlowGraph, from_needle: &str, to_needle: &str) -> bool {
    let froms = block_ids_containing(cfg, from_needle);
    let tos = block_ids_containing(cfg, to_needle);
    cfg.edges.iter().any(|e| {
        froms.contains(&e.from)
            && tos.contains(&e.to)
            && matches!(e.edge_type, CfgEdgeType::Jump | CfgEdgeType::Next)
    })
}

#[test]
fn test_go_fallthrough_edges_to_next_case() {
    let code = r#"
package demo

func Ft(x int) int {
    switch x {
    case 1:
        x = x + 1
        fallthrough
    case 2:
        return x
    default:
        return 0
    }
}
"#;
    let cfg = build_cfg_for_function("go", code, "Ft").unwrap();
    assert!(
        go_stmt_texts(&cfg)
            .iter()
            .any(|t| t.contains("fallthrough")),
        "fallthrough must be a CFG statement"
    );
    assert!(
        has_edge_from_text_to_text(&cfg, "fallthrough", "return x")
            || has_edge_from_text_to_text(&cfg, "x = x + 1", "return x"),
        "fallthrough must connect case 1 body into case 2 body, edges={:?}",
        cfg.edges
            .iter()
            .map(|e| format!("{:?}", e.edge_type))
            .collect::<Vec<_>>()
    );
    // Case 1 must not only merge-exit past case 2 without a jump into it.
    let ft_blocks = block_ids_containing(&cfg, "fallthrough");
    let merge_only = cfg
        .edges
        .iter()
        .any(|e| ft_blocks.contains(&e.from) && e.edge_type == CfgEdgeType::Next);
    assert!(
        !merge_only || has_edge_from_text_to_text(&cfg, "fallthrough", "return x"),
        "fallthrough should Jump into next case, not only Next-merge"
    );
}

#[test]
fn test_go_goto_and_label() {
    let code = r#"
package demo

func Jump(flag bool) int {
    if flag {
        goto Done
    }
    x := 1
Done:
    return x
}
"#;
    let cfg = build_cfg_for_function("go", code, "Jump").unwrap();
    assert!(
        go_stmt_texts(&cfg).iter().any(|t| t.contains("goto Done")),
        "goto must appear as Jump statement, got {:?}",
        go_stmt_texts(&cfg)
    );
    let froms = block_ids_containing(&cfg, "goto Done");
    let tos = block_ids_containing(&cfg, "return x");
    let jump = cfg.edges.iter().any(|e| {
        froms.contains(&e.from) && tos.contains(&e.to) && e.edge_type == CfgEdgeType::Jump
    });
    assert!(
        jump,
        "goto Done must Jump to the labeled return block, edges={:?}",
        cfg.edges
    );
    assert!(
        go_stmt_kinds(&cfg)
            .iter()
            .any(|k| *k == StatementKind::Return),
        "labeled return must be lowered as Return, not opaque label blob"
    );
}

#[test]
fn test_go_short_circuit_and_or() {
    let code = r#"
package demo

func AndOr(a, b, c bool) int {
    if a && b {
        return 1
    }
    if a || c {
        return 2
    }
    return 0
}
"#;
    let cfg = build_cfg_for_function("go", code, "AndOr").unwrap();
    let texts = go_stmt_texts(&cfg);
    assert!(
        texts.iter().any(|t| t == "a" || t.trim() == "a"),
        "&& left operand should be its own branch, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == "b" || t.trim() == "b"),
        "&& right operand should be its own branch, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == "c" || t.trim() == "c"),
        "|| right operand should be its own branch, got {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("a && b")),
        "whole a && b must not remain a single Branch blob, got {texts:?}"
    );
    let if_true = cfg
        .edges
        .iter()
        .filter(|e| e.edge_type == CfgEdgeType::IfTrue)
        .count();
    // a&&b and a||c each need multiple conditional edges
    assert!(
        if_true >= 4,
        "short-circuit should create multiple IfTrue edges, got {if_true}"
    );
}

fn can_reach(cfg: &ControlFlowGraph, from: BlockId, to: BlockId) -> bool {
    use std::collections::{HashSet, VecDeque};
    let mut seen = HashSet::new();
    let mut q = VecDeque::from([from]);
    while let Some(n) = q.pop_front() {
        if n == to {
            return true;
        }
        if !seen.insert(n) {
            continue;
        }
        for e in &cfg.edges {
            if e.from == n {
                q.push_back(e.to);
            }
        }
    }
    false
}

#[test]
fn test_go_labeled_break_and_continue() {
    let code = r#"
package demo

func Nested() int {
    n := 0
Outer:
    for i := 0; i < 3; i++ {
        for j := 0; j < 3; j++ {
            if j == 1 {
                continue Outer
            }
            if j == 2 {
                break Outer
            }
            n++
        }
    }
    return n
}
"#;
    let cfg = build_cfg_for_function("go", code, "Nested").unwrap();
    let cont = block_ids_containing(&cfg, "continue Outer");
    let brk = block_ids_containing(&cfg, "break Outer");
    let updates = block_ids_containing(&cfg, "i++");
    assert!(!cont.is_empty() && !brk.is_empty() && !updates.is_empty());

    // continue Outer must reach outer update (i++), not only inner j++.
    let reaches_outer_update = cont.iter().any(|c| {
        updates.iter().any(|u| can_reach(&cfg, *c, *u))
            && cfg.edges.iter().any(|e| {
                e.from == *c && e.edge_type == CfgEdgeType::Jump && updates.contains(&e.to)
            })
    });
    assert!(
        reaches_outer_update,
        "continue Outer must Jump directly to outer i++ update"
    );

    // break Outer must not Jump to an inner-only exit that still runs outer update.
    // It should Jump to a block from which i++ is NOT reached (loop exit).
    let break_skips_update = brk.iter().any(|b| {
        cfg.edges.iter().any(|e| {
            e.from == *b
                && e.edge_type == CfgEdgeType::Jump
                && !updates
                    .iter()
                    .any(|u| can_reach(&cfg, e.to, *u) && e.to != *u)
                && updates.iter().all(|u| e.to != *u)
        })
    });
    assert!(
        break_skips_update,
        "break Outer must Jump to outer exit (not outer update)"
    );
}

#[test]
fn test_go_defer_runs_before_return_exit() {
    let code = r#"
package demo

func cleanup() {}

func WithDefer() {
    defer cleanup()
    return
}
"#;
    let cfg = build_cfg_for_function("go", code, "WithDefer").unwrap();
    let texts = go_stmt_texts(&cfg);
    assert!(
        texts.iter().any(|t| t.contains("defer")),
        "defer must be recorded, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("cleanup")),
        "deferred call must appear on unwind path, got {texts:?}"
    );
    let rets = block_ids_containing(&cfg, "return");
    let cleanups: Vec<_> = cfg
        .blocks
        .values()
        .filter(|b| {
            b.statements
                .iter()
                .any(|s| s.text.contains("cleanup") && !s.text.contains("defer"))
        })
        .map(|b| b.id)
        .collect();
    assert!(!rets.is_empty() && !cleanups.is_empty());
    // From return block, must reach a cleanup invocation before / on the way to a Return edge target.
    let ok = rets.iter().any(|r| {
        cleanups.iter().any(|c| {
            can_reach(&cfg, *r, *c) || {
                // cleanup block may be after return stmt via Next, then Return edge
                cfg.edges.iter().any(|e| e.from == *r && e.to == *c)
            }
        })
    });
    assert!(ok, "return must route into deferred cleanup before exit");
    assert!(
        cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::Return),
        "must still have a Return edge to exit"
    );
}

#[test]
fn test_go_defer_lifo_and_panic_unwind() {
    let code = r#"
package demo

func a() {}
func b() {}

func PanicDefer() {
    defer a()
    defer b()
    panic("boom")
}
"#;
    let cfg = build_cfg_for_function("go", code, "PanicDefer").unwrap();
    let texts = go_stmt_texts(&cfg);
    assert!(
        texts.iter().any(|t| t.contains("panic")),
        "panic must appear, got {texts:?}"
    );
    // LIFO: b before a on unwind — find path panic -> b-call -> a-call
    let panic_blocks = block_ids_containing(&cfg, "panic");
    let b_blocks: Vec<_> = cfg
        .blocks
        .values()
        .filter(|b| {
            b.statements
                .iter()
                .any(|s| s.text.contains("b()") && !s.text.contains("defer"))
        })
        .map(|b| b.id)
        .collect();
    let a_blocks: Vec<_> = cfg
        .blocks
        .values()
        .filter(|b| {
            b.statements
                .iter()
                .any(|s| s.text.contains("a()") && !s.text.contains("defer"))
        })
        .map(|b| b.id)
        .collect();
    assert!(!panic_blocks.is_empty() && !b_blocks.is_empty() && !a_blocks.is_empty());
    let lifo = panic_blocks.iter().any(|p| {
        b_blocks
            .iter()
            .any(|b| can_reach(&cfg, *p, *b) && a_blocks.iter().any(|a| can_reach(&cfg, *b, *a)))
    });
    assert!(
        lifo,
        "panic must unwind defers LIFO (b then a), texts={texts:?}"
    );
}

#[test]
fn test_go_switch_cfg() {
    let code = r#"
package demo

func Pick(x int) int {
    switch x {
    case 1:
        return 10
    case 2:
        return 20
    default:
        return 0
    }
}
"#;
    let cfg = build_cfg_for_function("go", code, "Pick").unwrap();
    assert!(cfg.blocks.len() >= 5);
    let branches = cfg
        .edges
        .iter()
        .filter(|e| e.edge_type == CfgEdgeType::IfTrue)
        .count();
    assert!(branches >= 2);
}

#[test]
fn test_go_select_cfg() {
    let code = r#"
package demo

func Wait(ch chan int, done chan struct{}) int {
    select {
    case v := <-ch:
        return v
    default:
        return -1
    }
}
"#;
    let cfg = build_cfg_for_function("go", code, "Wait").unwrap();
    assert!(cfg.blocks.len() >= 4);
}

#[test]
fn test_go_range_for_cfg() {
    let code = r#"
package demo

func Keys(m map[string]int) int {
    n := 0
    for k := range m {
        n += len(k)
    }
    return n
}
"#;
    let cfg = build_cfg_for_function("go", code, "Keys").unwrap();
    assert!(cfg.has_cycle());
}

#[test]
fn test_csharp_if_else_cfg() {
    let code = r#"
public class Demo {
    public int Abs(int x) {
        if (x > 0) {
            return x;
        }
        return -x;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Abs").unwrap();
    assert!(cfg.blocks.len() >= 4);
    assert!(cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue));
}

#[test]
fn test_csharp_loop_has_cycle() {
    let code = r#"
public class Demo {
    public int Sum(int n) {
        var total = 0;
        for (int i = 0; i < n; i++) {
            total += i;
        }
        return total;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Sum").unwrap();
    assert!(cfg.has_cycle());
}

fn cs_texts(cfg: &ControlFlowGraph) -> Vec<String> {
    cfg.blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.text.clone()))
        .collect()
}

fn cs_kinds(cfg: &ControlFlowGraph) -> Vec<StatementKind> {
    cfg.blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.kind))
        .collect()
}

fn cs_block_ids(cfg: &ControlFlowGraph, needle: &str) -> Vec<BlockId> {
    cfg.blocks
        .values()
        .filter(|b| b.statements.iter().any(|s| s.text.contains(needle)))
        .map(|b| b.id)
        .collect()
}

#[test]
fn test_csharp_short_circuit_and() {
    let code = r#"
public class Demo {
    public int Sc(bool a, bool b) {
        if (a && b) { return 1; }
        return 0;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Sc").unwrap();
    let texts = cs_texts(&cfg);
    assert!(texts.iter().any(|t| t.trim() == "a"), "got {texts:?}");
    assert!(texts.iter().any(|t| t.trim() == "b"), "got {texts:?}");
}

#[test]
fn test_csharp_for_continue_to_update() {
    let code = r#"
public class Demo {
    public int Sum(int n) {
        int total = 0;
        for (int i = 0; i < n; i++) {
            if (i == 1) { continue; }
            total += i;
        }
        return total;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Sum").unwrap();
    let cont = cs_block_ids(&cfg, "continue");
    let updates = cs_block_ids(&cfg, "i++");
    assert!(
        cont.iter().any(|c| {
            cfg.edges.iter().any(|e| {
                e.from == *c && updates.contains(&e.to) && e.edge_type == CfgEdgeType::Jump
            })
        }),
        "continue must Jump to i++"
    );
}

#[test]
fn test_csharp_foreach_cycle() {
    let code = r#"
public class Demo {
    public int Fe(int[] a) {
        int t = 0;
        foreach (var v in a) {
            t += v;
        }
        return t;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Fe").unwrap();
    assert!(cfg.has_cycle(), "foreach must cycle");
    assert!(
        cs_texts(&cfg)
            .iter()
            .any(|t| t.contains("t += v") || t.contains("t+=v")),
        "body must lower, got {:?}",
        cs_texts(&cfg)
    );
    assert!(
        !cs_texts(&cfg)
            .iter()
            .any(|t| t.trim_start().starts_with("foreach")),
        "foreach must not stay opaque, got {:?}",
        cs_texts(&cfg)
    );
}

#[test]
fn test_csharp_switch_sections_and_when() {
    let code = r#"
public class Demo {
    public int Sw(int x) {
        switch (x) {
            case 1:
                return 10;
            case int i when i > 0:
                return i;
            default:
                return 0;
        }
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Sw").unwrap();
    assert!(
        cs_kinds(&cfg)
            .iter()
            .filter(|k| **k == StatementKind::Return)
            .count()
            >= 3,
        "section returns must lower, kinds={:?}",
        cs_kinds(&cfg)
    );
    assert!(
        cs_texts(&cfg)
            .iter()
            .any(|t| t.contains("i > 0") || t.trim() == "i > 0"),
        "when guard must lower, got {:?}",
        cs_texts(&cfg)
    );
}

#[test]
fn test_csharp_switch_expression_arms() {
    let code = r#"
public class Demo {
    public string Se(int x) {
        return x switch {
            > 0 => "pos",
            _ => "neg"
        };
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Se").unwrap();
    assert!(
        cfg.edges
            .iter()
            .filter(|e| e.edge_type == CfgEdgeType::IfTrue)
            .count()
            >= 1,
        "switch expression needs arm fan-out"
    );
    assert!(
        !cs_texts(&cfg)
            .iter()
            .any(|t| t.contains("> 0 =>") && t.contains("_ =>")),
        "must not stay one blob, got {:?}",
        cs_texts(&cfg)
    );
}

#[test]
fn test_csharp_null_coalescing() {
    let code = r#"
public class Demo {
    public string Nc(string a, string b) {
        return a ?? b;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Nc").unwrap();
    assert!(
        cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue)
            && cfg
                .edges
                .iter()
                .any(|e| e.edge_type == CfgEdgeType::IfFalse),
        "?? must split"
    );
    assert!(
        cs_texts(&cfg)
            .iter()
            .any(|t| t.contains("a") || t.contains("??")),
        "?? operands must appear, got {:?}",
        cs_texts(&cfg)
    );
}

#[test]
fn test_csharp_null_conditional() {
    let code = r#"
public class Demo {
    public int Na(Demo d) {
        return d?.GetHashCode() ?? 0;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Na").unwrap();
    assert!(
        cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue)
            && cfg
                .edges
                .iter()
                .any(|e| e.edge_type == CfgEdgeType::IfFalse),
        "?. must split"
    );
}

#[test]
fn test_csharp_try_catch_when_finally() {
    let code = r#"
public class Demo {
    public int Tw() {
        try {
            throw new System.Exception();
        } catch (System.Exception e) when (e != null) {
            return 1;
        } finally {
            System.Console.WriteLine("cleanup");
        }
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Tw").unwrap();
    assert!(
        cfg.edges
            .iter()
            .any(|e| e.edge_type == CfgEdgeType::Exception),
        "try/catch Exception edge"
    );
    assert!(
        cs_texts(&cfg)
            .iter()
            .any(|t| t.contains("cleanup") || t.contains("WriteLine")),
        "finally must appear on throw/return path, got {:?}",
        cs_texts(&cfg)
    );
    assert!(
        cs_texts(&cfg)
            .iter()
            .any(|t| t.contains("e != null") || t.contains("e!=null")),
        "catch when filter must lower, got {:?}",
        cs_texts(&cfg)
    );
}

#[test]
fn test_csharp_using_dispose_on_return() {
    let code = r#"
public class Demo {
    public int Us() {
        using (var r = new System.IO.StringReader("")) {
            return 1;
        }
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Us").unwrap();
    assert!(
        cs_texts(&cfg)
            .iter()
            .any(|t| t.contains("Dispose") || t.contains("r.Dispose")),
        "using must emit Dispose on exit, got {:?}",
        cs_texts(&cfg)
    );
    let ret = cs_block_ids(&cfg, "return 1");
    let disp = cs_block_ids(&cfg, "Dispose");
    assert!(!ret.is_empty() && !disp.is_empty());
    assert!(
        ret.iter().any(|r| {
            disp.iter().any(|d| {
                use std::collections::{HashSet, VecDeque};
                let mut seen = HashSet::new();
                let mut q = VecDeque::from([*r]);
                while let Some(n) = q.pop_front() {
                    if n == *d {
                        return true;
                    }
                    if !seen.insert(n) {
                        continue;
                    }
                    for e in &cfg.edges {
                        if e.from == n {
                            q.push_back(e.to);
                        }
                    }
                }
                false
            })
        }),
        "return must reach Dispose"
    );
}

#[test]
fn test_csharp_lock_exit_on_return() {
    let code = r#"
public class Demo {
    public int Lk(object o) {
        lock (o) {
            return 1;
        }
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Lk").unwrap();
    assert!(
        cs_texts(&cfg)
            .iter()
            .any(|t| t.contains("Monitor.Exit") || t.contains("Exit")),
        "lock must emit Monitor.Exit, got {:?}",
        cs_texts(&cfg)
    );
}

#[test]
fn test_csharp_await_splits_block() {
    let code = r#"
public class Demo {
    public async System.Threading.Tasks.Task<int> Aw() {
        await System.Threading.Tasks.Task.Delay(1);
        return 1;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Aw").unwrap();
    assert!(
        cs_texts(&cfg).iter().any(|t| t.contains("await")),
        "await must appear, got {:?}",
        cs_texts(&cfg)
    );
    assert!(cfg.blocks.len() >= 3, "await should split blocks");
}

#[test]
fn test_csharp_yield_return_and_break() {
    let code = r#"
public class Demo {
    public System.Collections.Generic.IEnumerable<int> Y() {
        yield return 1;
        yield break;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Y").unwrap();
    assert!(
        cs_texts(&cfg).iter().any(|t| t.contains("yield return")),
        "yield return must appear, got {:?}",
        cs_texts(&cfg)
    );
    assert!(
        cfg.edges.iter().any(|e| {
            matches!(
                e.edge_type,
                CfgEdgeType::Return | CfgEdgeType::Exception | CfgEdgeType::Jump
            )
        }),
        "yield break must terminate"
    );
}

#[test]
fn test_csharp_goto_and_label() {
    let code = r#"
public class Demo {
    public int G(int x) {
        if (x < 0) { goto done; }
        x++;
        done:
        return x;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "G").unwrap();
    let froms = cs_block_ids(&cfg, "goto done");
    assert!(!froms.is_empty());
    assert!(
        cfg.edges
            .iter()
            .any(|e| froms.contains(&e.from) && e.edge_type == CfgEdgeType::Jump),
        "goto must Jump"
    );
}

#[test]
fn test_csharp_using_declaration_dispose() {
    let code = r#"
public class Demo {
    public int Ud() {
        using var r = new System.IO.StringReader("");
        return 1;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Ud").unwrap();
    assert!(
        cs_texts(&cfg)
            .iter()
            .any(|t| t.contains("Dispose") || t.contains("r.Dispose")),
        "using declaration must Dispose on exit, got {:?}",
        cs_texts(&cfg)
    );
    let ret = cs_block_ids(&cfg, "return 1");
    let disp = cs_block_ids(&cfg, "Dispose");
    assert!(!ret.is_empty() && !disp.is_empty());
    assert!(
        ret.iter().any(|r| {
            disp.iter().any(|d| {
                use std::collections::{HashSet, VecDeque};
                let mut seen = HashSet::new();
                let mut q = VecDeque::from([*r]);
                while let Some(n) = q.pop_front() {
                    if n == *d {
                        return true;
                    }
                    if !seen.insert(n) {
                        continue;
                    }
                    for e in &cfg.edges {
                        if e.from == n {
                            q.push_back(e.to);
                        }
                    }
                }
                false
            })
        }),
        "return must reach Dispose"
    );
}

#[test]
fn test_csharp_goto_case_and_default() {
    let code = r#"
public class Demo {
    public int Gc(int x) {
        switch (x) {
            case 1:
                goto case 2;
            case 2:
                goto default;
            default:
                return 0;
        }
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Gc").unwrap();
    let goto_case = cs_block_ids(&cfg, "goto case 2");
    let goto_def = cs_block_ids(&cfg, "goto default");
    let case2 = cs_block_ids(&cfg, "goto default");
    let ret0 = cs_block_ids(&cfg, "return 0");
    assert!(!goto_case.is_empty() && !goto_def.is_empty());
    assert!(
        goto_case.iter().any(|g| {
            cfg.edges
                .iter()
                .any(|e| e.from == *g && e.edge_type == CfgEdgeType::Jump && case2.contains(&e.to))
        }),
        "goto case 2 must Jump into case 2 block"
    );
    assert!(
        goto_def.iter().any(|g| {
            ret0.iter().any(|r| {
                cfg.edges
                    .iter()
                    .any(|e| e.from == *g && e.to == *r && e.edge_type == CfgEdgeType::Jump)
                    || {
                        use std::collections::{HashSet, VecDeque};
                        let mut seen = HashSet::new();
                        let mut q = VecDeque::from([*g]);
                        while let Some(n) = q.pop_front() {
                            if n == *r {
                                return true;
                            }
                            if !seen.insert(n) {
                                continue;
                            }
                            for e in &cfg.edges {
                                if e.from == n && e.edge_type == CfgEdgeType::Jump {
                                    q.push_back(e.to);
                                }
                            }
                        }
                        false
                    }
            })
        }),
        "goto default must reach default body"
    );
}

#[test]
fn test_csharp_local_function_is_subcfg() {
    let code = r#"
public class Demo {
    public int Lf() {
        int Inner(int y) {
            return y + 1;
        }
        return Inner(1);
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Lf").unwrap();
    assert!(
        cs_texts(&cfg)
            .iter()
            .any(|t| t.contains("Inner") && t.contains("y + 1") || t.contains("return y + 1")),
        "local function body must be lowered, got {:?}",
        cs_texts(&cfg)
    );
    let parent_ret = cs_block_ids(&cfg, "return Inner(1)");
    let inner_ret = cs_block_ids(&cfg, "return y + 1");
    assert!(!parent_ret.is_empty() && !inner_ret.is_empty());
    // Parent sequential flow must not enter Inner's body before calling it.
    assert!(
        !parent_ret.iter().any(|p| {
            inner_ret
                .iter()
                .any(|i| cfg.edges.iter().any(|e| e.from == *p && e.to == *i))
        }),
        "parent return must not fall into Inner body"
    );
    // Inner body should not be reachable from entry via Next-only path through parent return.
    let entry = cfg.entry;
    assert!(
        !inner_ret.iter().any(|i| {
            use std::collections::{HashSet, VecDeque};
            let mut seen = HashSet::new();
            let mut q = VecDeque::from([entry]);
            while let Some(n) = q.pop_front() {
                if n == *i {
                    return true;
                }
                if !seen.insert(n) {
                    continue;
                }
                for e in &cfg.edges {
                    if e.from == n
                        && matches!(
                            e.edge_type,
                            CfgEdgeType::Next | CfgEdgeType::IfTrue | CfgEdgeType::IfFalse
                        )
                    {
                        q.push_back(e.to);
                    }
                }
            }
            false
        }),
        "Inner body must be a disconnected sub-CFG (not on parent Next path)"
    );
}

#[test]
fn test_csharp_lambda_is_subcfg() {
    let code = r#"
public class Demo {
    public System.Func<int,int> Lam() {
        return x => {
            if (x > 0) { return x; }
            return -x;
        };
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Lam").unwrap();
    assert!(
        cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue),
        "lambda body if must lower, edges={:?}",
        cfg.edges.iter().map(|e| e.edge_type).collect::<Vec<_>>()
    );
    assert!(
        cs_kinds(&cfg)
            .iter()
            .filter(|k| **k == StatementKind::Return)
            .count()
            >= 2,
        "lambda returns must lower, kinds={:?}",
        cs_kinds(&cfg)
    );
}

#[test]
fn test_csharp_await_suspend_and_resume() {
    let code = r#"
public class Demo {
    public async System.Threading.Tasks.Task<int> Aw() {
        await System.Threading.Tasks.Task.Delay(1);
        return 1;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Aw").unwrap();
    let await_blocks = cs_block_ids(&cfg, "await");
    assert!(!await_blocks.is_empty());
    assert!(
        await_blocks.iter().any(|a| {
            cfg.edges
                .iter()
                .any(|e| e.from == *a && e.edge_type == CfgEdgeType::IfTrue)
                && cfg.edges.iter().any(|e| {
                    e.from == *a
                        && matches!(e.edge_type, CfgEdgeType::IfFalse | CfgEdgeType::Return)
                })
        }),
        "await must split resume (IfTrue) vs suspend (IfFalse/Return)"
    );
}

#[test]
fn test_csharp_await_in_var_declaration() {
    let code = r#"
public class Demo {
    public async System.Threading.Tasks.Task<int> Aw() {
        var t = await System.Threading.Tasks.Task.FromResult(1);
        return t;
    }
}
"#;
    let cfg = build_cfg_for_function("csharp", code, "Aw").unwrap();
    assert!(
        cs_texts(&cfg).iter().any(|t| t.contains("await")),
        "await in var init must appear, got {:?}",
        cs_texts(&cfg)
    );
    assert!(
        cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue)
            && cfg
                .edges
                .iter()
                .any(|e| e.edge_type == CfgEdgeType::IfFalse),
        "var await must suspend/resume split"
    );
}

#[test]
fn test_c_if_else_cfg() {
    let code = r#"
int abs_val(int x) {
    if (x > 0) {
        return x;
    }
    return -x;
}
"#;
    let cfg = build_cfg_for_function("c", code, "abs_val").unwrap();
    assert!(cfg.blocks.len() >= 4);
    assert!(cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue));
}

#[test]
fn test_c_for_loop_has_cycle() {
    let code = r#"
int sum_n(int n) {
    int total = 0;
    for (int i = 0; i < n; i++) {
        total += i;
    }
    return total;
}
"#;
    let cfg = build_cfg_for_function("c", code, "sum_n").unwrap();
    assert!(cfg.has_cycle());
}

#[test]
fn test_c_switch_cfg() {
    let code = r#"
int classify(int x) {
    switch (x) {
        case 1: return 10;
        case 2: return 20;
        default: return 0;
    }
}
"#;
    let cfg = build_cfg_for_function("c", code, "classify").unwrap();
    assert!(cfg.blocks.len() >= 4);
}

fn c_texts(cfg: &ControlFlowGraph) -> Vec<String> {
    cfg.blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.text.clone()))
        .collect()
}

fn c_kinds(cfg: &ControlFlowGraph) -> Vec<StatementKind> {
    cfg.blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.kind))
        .collect()
}

fn c_block_ids(cfg: &ControlFlowGraph, needle: &str) -> Vec<BlockId> {
    cfg.blocks
        .values()
        .filter(|b| b.statements.iter().any(|s| s.text.contains(needle)))
        .map(|b| b.id)
        .collect()
}

#[test]
fn test_c_short_circuit_and() {
    let code = r#"
int sc(int a, int b) {
    if (a && b) {
        return 1;
    }
    return 0;
}
"#;
    let cfg = build_cfg_for_function("c", code, "sc").unwrap();
    let texts = c_texts(&cfg);
    assert!(
        texts.iter().any(|t| t.trim() == "a"),
        "&& left must split, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.trim() == "b"),
        "&& right must split, got {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("a && b")),
        "must not keep (a && b) as one blob, got {texts:?}"
    );
}

#[test]
fn test_c_for_init_cond_update_continue() {
    let code = r#"
int sum(int n) {
    int total = 0;
    for (int i = 0; i < n; i++) {
        if (i == 1) {
            continue;
        }
        total += i;
    }
    return total;
}
"#;
    let cfg = build_cfg_for_function("c", code, "sum").unwrap();
    let texts = c_texts(&cfg);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("i = 0") || t.contains("i=0")),
        "for init, got {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("i < n") || t.contains("i<n")),
        "for condition, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("i++")),
        "for update, got {texts:?}"
    );
    assert!(cfg.has_cycle());
    let cont = c_block_ids(&cfg, "continue");
    let updates = c_block_ids(&cfg, "i++");
    assert!(
        cont.iter().any(|c| {
            cfg.edges.iter().any(|e| {
                e.from == *c && updates.contains(&e.to) && e.edge_type == CfgEdgeType::Jump
            })
        }),
        "continue must Jump to i++"
    );
}

#[test]
fn test_c_do_while_cycle() {
    let code = r#"
int dw(int n) {
    int i = 0;
    do {
        i++;
    } while (i < n);
    return i;
}
"#;
    let cfg = build_cfg_for_function("c", code, "dw").unwrap();
    assert!(cfg.has_cycle(), "do-while must cycle");
    assert!(
        c_texts(&cfg).iter().any(|t| t.contains("i++")),
        "body must lower"
    );
    assert!(
        c_texts(&cfg)
            .iter()
            .any(|t| t.contains("i < n") || t.contains("i<n")),
        "condition must be on header, got {:?}",
        c_texts(&cfg)
    );
}

#[test]
fn test_c_switch_fallthrough_and_returns() {
    let code = r#"
int sw(int x) {
    int y = 0;
    switch (x) {
        case 1:
            y = 10;
        case 2:
            y = 20;
            break;
        default:
            return 0;
    }
    return y;
}
"#;
    let cfg = build_cfg_for_function("c", code, "sw").unwrap();
    assert!(
        !c_texts(&cfg)
            .iter()
            .any(|t| t.trim_start().starts_with("switch")),
        "switch must not be opaque, got {:?}",
        c_texts(&cfg)
    );
    assert!(
        c_texts(&cfg)
            .iter()
            .any(|t| t.contains("y = 10") || t.contains("y=10")),
        "case 1 body must lower, got {:?}",
        c_texts(&cfg)
    );
    assert!(
        c_texts(&cfg)
            .iter()
            .any(|t| t.contains("y = 20") || t.contains("y=20")),
        "case 2 body must lower, got {:?}",
        c_texts(&cfg)
    );
    let c1 = c_block_ids(&cfg, "y = 10");
    let c1b = c_block_ids(&cfg, "y=10");
    let froms: Vec<_> = c1.into_iter().chain(c1b).collect();
    let c2 = c_block_ids(&cfg, "y = 20");
    let c2b = c_block_ids(&cfg, "y=20");
    let tos: Vec<_> = c2.into_iter().chain(c2b).collect();
    assert!(
        froms.iter().any(|f| {
            tos.iter().any(|t| {
                cfg.edges
                    .iter()
                    .any(|e| e.from == *f && e.to == *t && e.edge_type == CfgEdgeType::Jump)
            })
        }),
        "case 1 must fall through (Jump) into case 2"
    );
    assert!(
        c_kinds(&cfg).iter().any(|k| *k == StatementKind::Return),
        "default return must lower"
    );
}

#[test]
fn test_c_goto_and_label() {
    let code = r#"
int g(int x) {
    if (x < 0) {
        goto done;
    }
    x = x + 1;
done:
    return x;
}
"#;
    let cfg = build_cfg_for_function("c", code, "g").unwrap();
    assert!(
        c_texts(&cfg).iter().any(|t| t.contains("goto done")),
        "goto must appear, got {:?}",
        c_texts(&cfg)
    );
    let froms = c_block_ids(&cfg, "goto done");
    let rets = c_block_ids(&cfg, "return x");
    assert!(!froms.is_empty() && !rets.is_empty());
    assert!(
        froms.iter().any(|f| {
            rets.iter().any(|r| {
                cfg.edges.iter().any(|e| e.from == *f && e.to == *r) || {
                    use std::collections::{HashSet, VecDeque};
                    let mut seen = HashSet::new();
                    let mut q = VecDeque::from([*f]);
                    while let Some(n) = q.pop_front() {
                        if n == *r {
                            return true;
                        }
                        if !seen.insert(n) {
                            continue;
                        }
                        for e in &cfg.edges {
                            if e.from == n {
                                q.push_back(e.to);
                            }
                        }
                    }
                    false
                }
            })
        }),
        "goto done must reach labeled return"
    );
    // Unreachable assignment after goto should not be required on the goto path.
    assert!(
        cfg.edges
            .iter()
            .any(|e| froms.contains(&e.from) && e.edge_type == CfgEdgeType::Jump),
        "goto must Jump"
    );
}

#[test]
fn test_c_ternary_branches() {
    let code = r#"
int t(int y) {
    return y ? y : -1;
}
"#;
    let cfg = build_cfg_for_function("c", code, "t").unwrap();
    assert!(
        cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue)
            && cfg
                .edges
                .iter()
                .any(|e| e.edge_type == CfgEdgeType::IfFalse),
        "ternary must split"
    );
    // Condition should be its own branch text (not only the whole ternary as one stmt).
    assert!(
        c_texts(&cfg).iter().any(|t| t.trim() == "y"),
        "ternary condition must lower, got {:?}",
        c_texts(&cfg)
    );
}

#[test]
fn test_c_abort_and_exit_terminate() {
    let code = r#"
void boom(void) {
    abort();
}
"#;
    let cfg = build_cfg_for_function("c", code, "boom").unwrap();
    assert!(
        c_texts(&cfg).iter().any(|t| t.contains("abort")),
        "abort must appear"
    );
    assert!(
        cfg.edges.iter().any(|e| {
            matches!(
                e.edge_type,
                CfgEdgeType::Exception | CfgEdgeType::Return | CfgEdgeType::Jump
            )
        }),
        "abort must terminate"
    );

    let code2 = r#"
void bye(void) {
    exit(1);
}
"#;
    let cfg2 = build_cfg_for_function("c", code2, "bye").unwrap();
    assert!(
        cfg2.edges.iter().any(|e| {
            matches!(
                e.edge_type,
                CfgEdgeType::Exception | CfgEdgeType::Return | CfgEdgeType::Jump
            )
        }),
        "exit must terminate"
    );
}

#[test]
fn test_c_setjmp_longjmp_approx() {
    let code = r#"
int sj(void) {
    if (setjmp(buf) == 0) {
        longjmp(buf, 1);
    }
    return 1;
}
"#;
    let cfg = build_cfg_for_function("c", code, "sj").unwrap();
    assert!(
        c_texts(&cfg).iter().any(|t| t.contains("setjmp")),
        "setjmp must appear, got {:?}",
        c_texts(&cfg)
    );
    assert!(
        c_texts(&cfg).iter().any(|t| t.contains("longjmp")),
        "longjmp must appear, got {:?}",
        c_texts(&cfg)
    );
    let sj = c_block_ids(&cfg, "setjmp");
    let lj = c_block_ids(&cfg, "longjmp");
    assert!(!sj.is_empty() && !lj.is_empty());
    assert!(
        lj.iter().any(|l| {
            sj.iter().any(|s| {
                cfg.edges.iter().any(|e| {
                    e.from == *l
                        && e.to == *s
                        && matches!(e.edge_type, CfgEdgeType::Jump | CfgEdgeType::Exception)
                })
            })
        }),
        "longjmp must edge back to a setjmp site"
    );
}

#[test]
fn test_cpp_if_else_cfg() {
    let code = r#"
int abs_val(int x) {
    if (x > 0) {
        return x;
    }
    return -x;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "abs_val").unwrap();
    assert!(cfg.blocks.len() >= 4);
    assert!(cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue));
}

#[test]
fn test_cpp_range_for_has_cycle() {
    // Classic indexed for (kept for regression).
    let code = r#"
int sum_vec(int* arr, int n) {
    int total = 0;
    for (int i = 0; i < n; i++) {
        total += arr[i];
    }
    return total;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "sum_vec").unwrap();
    assert!(cfg.has_cycle());
}

fn cpp_texts(cfg: &ControlFlowGraph) -> Vec<String> {
    cfg.blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.text.clone()))
        .collect()
}

fn cpp_kinds(cfg: &ControlFlowGraph) -> Vec<StatementKind> {
    cfg.blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.kind))
        .collect()
}

fn cpp_block_ids(cfg: &ControlFlowGraph, needle: &str) -> Vec<BlockId> {
    cfg.blocks
        .values()
        .filter(|b| b.statements.iter().any(|s| s.text.contains(needle)))
        .map(|b| b.id)
        .collect()
}

#[test]
fn test_cpp_short_circuit_and() {
    let code = r#"
int sc(bool a, bool b) {
    if (a && b) {
        return 1;
    }
    return 0;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "sc").unwrap();
    let texts = cpp_texts(&cfg);
    assert!(
        texts.iter().any(|t| t.trim() == "a"),
        "&& left must split, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.trim() == "b"),
        "&& right must split, got {texts:?}"
    );
}

#[test]
fn test_cpp_if_init_before_condition() {
    let code = r#"
int demo(int x) {
    if (int y = x; y > 0) {
        return y;
    }
    return 0;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "demo").unwrap();
    let texts = cpp_texts(&cfg);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("int y = x") || t.contains("y = x")),
        "C++17 if initializer must appear before condition, got {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("y > 0") || t.trim() == "y > 0"),
        "condition value must be its own branch, got {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("int y = x; y > 0")),
        "must not keep whole condition_clause as one blob, got {texts:?}"
    );
}

#[test]
fn test_cpp_switch_init_and_cases() {
    let code = r#"
int sw(int x) {
    switch (int z = x; z) {
        case 1:
            return 10;
        case 2:
            return 20;
        default:
            return 0;
    }
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "sw").unwrap();
    let texts = cpp_texts(&cfg);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("int z = x") || t.contains("z = x")),
        "switch initializer must appear, got {texts:?}"
    );
    assert!(
        cpp_kinds(&cfg)
            .iter()
            .filter(|k| **k == StatementKind::Return)
            .count()
            >= 3,
        "case returns must lower, kinds={:?}",
        cpp_kinds(&cfg)
    );
}

#[test]
fn test_cpp_switch_fallthrough() {
    let code = r#"
int sw(int x) {
    int y = 0;
    switch (x) {
        case 1:
            y = 10;
        case 2:
            y = 20;
            break;
        default:
            return 0;
    }
    return y;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "sw").unwrap();
    let c1 = cpp_block_ids(&cfg, "y = 10");
    let c2 = cpp_block_ids(&cfg, "y = 20");
    assert!(!c1.is_empty() && !c2.is_empty(), "case bodies must lower");
    assert!(
        c1.iter().any(|f| {
            c2.iter().any(|t| {
                cfg.edges
                    .iter()
                    .any(|e| e.from == *f && e.to == *t && e.edge_type == CfgEdgeType::Jump)
            })
        }),
        "case 1 must fall through into case 2"
    );
}

#[test]
fn test_cpp_for_range_loop() {
    let code = r#"
int range_sum(int* a, int n) {
    int t = 0;
    for (int v : a) {
        t += v;
    }
    return t;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "range_sum").unwrap();
    assert!(cfg.has_cycle(), "range-for must cycle");
    assert!(
        cpp_texts(&cfg)
            .iter()
            .any(|t| t.contains("t += v") || t.contains("t+=v")),
        "body must lower, got {:?}",
        cpp_texts(&cfg)
    );
    assert!(
        !cpp_texts(&cfg)
            .iter()
            .any(|t| t.trim_start().starts_with("for (int v")),
        "range-for must not stay opaque, got {:?}",
        cpp_texts(&cfg)
    );
}

#[test]
fn test_cpp_try_catch_throw() {
    let code = r#"
int throws() {
    try {
        throw 1;
    } catch (int e) {
        return e;
    }
    return 0;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "throws").unwrap();
    assert!(
        cfg.edges
            .iter()
            .any(|e| e.edge_type == CfgEdgeType::Exception),
        "try/catch needs Exception edge"
    );
    assert!(
        cpp_texts(&cfg).iter().any(|t| t.contains("throw")),
        "throw must appear, got {:?}",
        cpp_texts(&cfg)
    );
    assert!(
        cpp_kinds(&cfg).iter().any(|k| *k == StatementKind::Return),
        "catch return must lower"
    );
}

#[test]
fn test_cpp_ternary_branches() {
    let code = r#"
int t(int y) {
    return y ? y : -1;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "t").unwrap();
    assert!(
        cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue)
            && cfg
                .edges
                .iter()
                .any(|e| e.edge_type == CfgEdgeType::IfFalse),
        "ternary must split"
    );
    assert!(
        cpp_texts(&cfg).iter().any(|t| t.trim() == "y"),
        "ternary condition must lower, got {:?}",
        cpp_texts(&cfg)
    );
}

#[test]
fn test_cpp_goto_and_label() {
    let code = r#"
int g(int x) {
    if (x < 0) {
        goto done;
    }
    x = x + 1;
done:
    return x;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "g").unwrap();
    let froms = cpp_block_ids(&cfg, "goto done");
    assert!(!froms.is_empty(), "goto must appear");
    assert!(
        cfg.edges
            .iter()
            .any(|e| froms.contains(&e.from) && e.edge_type == CfgEdgeType::Jump),
        "goto must Jump"
    );
}

#[test]
fn test_cpp_co_await_splits_block() {
    let code = r#"
task coro() {
    co_await something();
    co_return 1;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "coro").unwrap();
    assert!(
        cpp_texts(&cfg)
            .iter()
            .any(|t| t.contains("co_await") || t.contains("await")),
        "co_await must appear, got {:?}",
        cpp_texts(&cfg)
    );
    assert!(
        cfg.blocks.len() >= 3,
        "co_await should split blocks, blocks={}",
        cfg.blocks.len()
    );
    assert!(
        cpp_texts(&cfg)
            .iter()
            .any(|t| t.contains("co_return") || t.contains("return")),
        "co_return must lower, got {:?}",
        cpp_texts(&cfg)
    );
}

#[test]
fn test_cpp_co_yield_splits_block() {
    let code = r#"
generator gen() {
    co_yield 1;
    co_return;
}
"#;
    let cfg = build_cfg_for_function("cpp", code, "gen").unwrap();
    assert!(
        cpp_texts(&cfg)
            .iter()
            .any(|t| t.contains("co_yield") || t.contains("yield")),
        "co_yield must appear, got {:?}",
        cpp_texts(&cfg)
    );
    assert!(cfg.blocks.len() >= 3, "co_yield should split blocks");
}

#[test]
fn test_javascript_switch_cfg() {
    let code = r#"
function classify(v) {
    switch (v) {
        case 1:
            return "one";
        case 2:
            return "two";
        default:
            return "other";
    }
}
"#;
    let cfg = build_cfg_for_function("javascript", code, "classify").unwrap();
    assert!(cfg.blocks.len() >= 5);
}

#[test]
fn test_typescript_bound_arrow_cfg() {
    let code = r#"
export const dup = (n: number): number => n + 1;
export const uniqueOne = (n: number): number => dup(n);

export function dupDecl(n: number): number { return n + 1; }
export function uniqueDecl(n: number): number { return dupDecl(n); }
"#;
    let arrow_cfg = build_cfg_for_function("typescript", code, "uniqueOne").unwrap();
    assert!(
        arrow_cfg.blocks.len() >= 2,
        "bound arrow should have a CFG, got {} blocks",
        arrow_cfg.blocks.len()
    );
    let decl_cfg = build_cfg_for_function("typescript", code, "uniqueDecl").unwrap();
    assert!(decl_cfg.blocks.len() >= 2);
}

#[test]
fn test_javascript_bound_arrow_cfg() {
    let code = r#"
const tickDown = (n) => n - 1;
function tickDecl(n) { return n - 1; }
"#;
    let cfg = build_cfg_for_function("javascript", code, "tickDown").unwrap();
    assert!(cfg.blocks.len() >= 2);
    let _ = build_cfg_for_function("javascript", code, "tickDecl").unwrap();
}

#[test]
fn test_unsupported_language() {
    let result = build_cfg_for_function("brainfuck", "+++", "main");
    assert!(matches!(result, Err(Error::UnsupportedLanguage(_))));
}

#[test]
fn test_function_not_found() {
    let code = "fn other() {}";
    let result = build_cfg_for_function("rust", code, "missing");
    assert!(matches!(result, Err(Error::NotFound(_))));
}

fn java_texts(cfg: &ControlFlowGraph) -> Vec<String> {
    cfg.blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.text.clone()))
        .collect()
}

fn java_kinds(cfg: &ControlFlowGraph) -> Vec<StatementKind> {
    cfg.blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.kind))
        .collect()
}

fn java_block_ids(cfg: &ControlFlowGraph, needle: &str) -> Vec<BlockId> {
    cfg.blocks
        .values()
        .filter(|b| b.statements.iter().any(|s| s.text.contains(needle)))
        .map(|b| b.id)
        .collect()
}

#[test]
fn test_java_if_else_cfg() {
    let code = r#"
public class Demo {
    public int abs(int x) {
        if (x > 0) {
            return x;
        }
        return -x;
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "abs").unwrap();
    assert!(cfg.blocks.len() >= 4);
    assert!(cfg.edges.iter().any(|e| e.edge_type == CfgEdgeType::IfTrue));
    assert!(
        java_kinds(&cfg)
            .iter()
            .filter(|k| **k == StatementKind::Return)
            .count()
            >= 2
    );
}

#[test]
fn test_java_short_circuit_and() {
    let code = r#"
public class Demo {
    public int sc(boolean a, boolean b) {
        if (a && b) {
            return 1;
        }
        return 0;
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "sc").unwrap();
    let texts = java_texts(&cfg);
    assert!(
        texts.iter().any(|t| t.trim() == "a" || t == "a"),
        "&& left must be its own branch, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.trim() == "b" || t == "b"),
        "&& right must be its own branch, got {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("a && b")),
        "must not keep (a && b) as one blob, got {texts:?}"
    );
}

#[test]
fn test_java_for_clause_init_cond_update() {
    let code = r#"
public class Demo {
    public int sum(int n) {
        int total = 0;
        for (int i = 0; i < n; i++) {
            if (i == 1) {
                continue;
            }
            total += i;
        }
        return total;
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "sum").unwrap();
    let texts = java_texts(&cfg);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("i = 0") || t.contains("i=0")),
        "for init, got {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("i < n") || t.contains("i<n")),
        "for condition, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("i++")),
        "for update, got {texts:?}"
    );
    assert!(cfg.has_cycle());
    let cont = java_block_ids(&cfg, "continue");
    let updates = java_block_ids(&cfg, "i++");
    assert!(
        cont.iter().any(|c| {
            cfg.edges.iter().any(|e| {
                e.from == *c && updates.contains(&e.to) && e.edge_type == CfgEdgeType::Jump
            })
        }),
        "continue must Jump to i++"
    );
}

#[test]
fn test_java_enhanced_for_has_cycle() {
    let code = r#"
public class Demo {
    public int sum(int[] a) {
        int t = 0;
        for (int v : a) {
            t += v;
        }
        return t;
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "sum").unwrap();
    assert!(cfg.has_cycle(), "enhanced for must cycle");
    assert!(
        !java_texts(&cfg)
            .iter()
            .any(|t| t.trim_start().starts_with("for (int v")),
        "enhanced for must not remain opaque blob, got {:?}",
        java_texts(&cfg)
    );
    assert!(
        java_texts(&cfg)
            .iter()
            .any(|t| t.contains("t += v") || t.contains("t+=v")),
        "body must be lowered"
    );
}

#[test]
fn test_java_switch_cases_emit_returns() {
    let code = r#"
public class Demo {
    public int pick(int x) {
        switch (x) {
            case 1:
                return 10;
            case 2:
                return 20;
            default:
                return 0;
        }
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "pick").unwrap();
    assert!(
        java_kinds(&cfg)
            .iter()
            .filter(|k| **k == StatementKind::Return)
            .count()
            >= 3,
        "case returns must lower, kinds={:?}",
        java_kinds(&cfg)
    );
    assert!(
        !java_texts(&cfg)
            .iter()
            .any(|t| t.trim_start().starts_with("switch")),
        "switch must not be opaque blob"
    );
    let returns = cfg
        .edges
        .iter()
        .filter(|e| e.edge_type == CfgEdgeType::Return)
        .count();
    assert!(returns >= 3, "Return edges from cases, got {returns}");
}

#[test]
fn test_java_switch_arrow_rules() {
    let code = r#"
public class Demo {
    public int pick(int x) {
        return switch (x) {
            case 1 -> 10;
            case 2 -> 20;
            default -> 0;
        };
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "pick").unwrap();
    // Arrow arms should appear as distinct branch targets (expressions or returns).
    assert!(
        cfg.edges
            .iter()
            .filter(|e| e.edge_type == CfgEdgeType::IfTrue)
            .count()
            >= 2,
        "arrow switch needs arm fan-out"
    );
    assert!(
        !java_texts(&cfg)
            .iter()
            .any(|t| t.contains("case 1 ->") && t.contains("default")),
        "arrow switch must not stay one blob, got {:?}",
        java_texts(&cfg)
    );
}

#[test]
fn test_java_labeled_break_continue() {
    let code = r#"
public class Demo {
    public int nested() {
        int n = 0;
        outer:
        for (int i = 0; i < 3; i++) {
            for (int j = 0; j < 3; j++) {
                if (j == 1) {
                    continue outer;
                }
                if (j == 2) {
                    break outer;
                }
                n++;
            }
        }
        return n;
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "nested").unwrap();
    let cont = java_block_ids(&cfg, "continue outer");
    let brk = java_block_ids(&cfg, "break outer");
    let updates = java_block_ids(&cfg, "i++");
    assert!(!cont.is_empty() && !brk.is_empty() && !updates.is_empty());
    assert!(
        cont.iter().any(|c| {
            cfg.edges.iter().any(|e| {
                e.from == *c && updates.contains(&e.to) && e.edge_type == CfgEdgeType::Jump
            })
        }),
        "continue outer must Jump to outer i++"
    );
    assert!(
        brk.iter().any(|b| {
            cfg.edges.iter().any(|e| {
                e.from == *b
                    && e.edge_type == CfgEdgeType::Jump
                    && updates.iter().all(|u| e.to != *u)
            })
        }),
        "break outer must Jump to outer exit, not i++"
    );
}

#[test]
fn test_java_try_catch_exception_edge() {
    let code = r#"
public class Demo {
    public int twc() {
        try {
            return 1;
        } catch (Exception e) {
            return 0;
        }
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "twc").unwrap();
    assert!(
        cfg.edges
            .iter()
            .any(|e| e.edge_type == CfgEdgeType::Exception),
        "try/catch needs Exception edge"
    );
    assert!(
        java_kinds(&cfg)
            .iter()
            .filter(|k| **k == StatementKind::Return)
            .count()
            >= 2
    );
}

#[test]
fn test_java_try_with_resources() {
    let code = r#"
public class Demo {
    public int twr() throws Exception {
        try (java.io.StringReader r = new java.io.StringReader("")) {
            return 1;
        } catch (Exception e) {
            return 0;
        }
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "twr").unwrap();
    assert!(
        !java_texts(&cfg)
            .iter()
            .any(|t| t.trim_start().starts_with("try (")),
        "try-with-resources must not be opaque, got {:?}",
        java_texts(&cfg)
    );
    assert!(
        cfg.edges
            .iter()
            .any(|e| e.edge_type == CfgEdgeType::Exception)
            || java_kinds(&cfg).iter().any(|k| *k == StatementKind::Return),
        "twr should lower body/catch"
    );
}

#[test]
fn test_java_try_with_resources_close_on_return() {
    let code = r#"
public class Demo {
    public int twr() throws Exception {
        try (java.io.StringReader r = new java.io.StringReader("");
             java.io.StringReader s = new java.io.StringReader("")) {
            return 1;
        } finally {
            System.out.println("userFinally");
        }
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "twr").unwrap();
    let texts = java_texts(&cfg);
    assert!(
        texts.iter().any(|t| t.contains("s.close()")),
        "later resource must close first (LIFO), got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("r.close()")),
        "earlier resource must close, got {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("userFinally") || t.contains("println")),
        "user finally must still run, got {texts:?}"
    );
    let ret = java_block_ids(&cfg, "return 1");
    let close_s = java_block_ids(&cfg, "s.close()");
    assert!(!ret.is_empty() && !close_s.is_empty());
    assert!(
        ret.iter().any(|r| {
            close_s.iter().any(|c| {
                cfg.edges.iter().any(|e| e.from == *r && e.to == *c) || {
                    use std::collections::{HashSet, VecDeque};
                    let mut seen = HashSet::new();
                    let mut q = VecDeque::from([*r]);
                    while let Some(n) = q.pop_front() {
                        if n == *c {
                            return true;
                        }
                        if !seen.insert(n) {
                            continue;
                        }
                        for e in &cfg.edges {
                            if e.from == n {
                                q.push_back(e.to);
                            }
                        }
                    }
                    false
                }
            })
        }),
        "return must reach resource close before exit"
    );
}

#[test]
fn test_java_synchronized_and_assert() {
    let code = r#"
public class Demo {
    private final Object lock = new Object();
    private int x;
    public void sync() {
        synchronized (lock) {
            x = 1;
        }
        assert x > 0;
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "sync").unwrap();
    assert!(
        java_texts(&cfg)
            .iter()
            .any(|t| t.contains("x = 1") || t.contains("x=1")),
        "synchronized body must lower, got {:?}",
        java_texts(&cfg)
    );
    assert!(
        java_kinds(&cfg).iter().any(|k| *k == StatementKind::Branch)
            || java_texts(&cfg).iter().any(|t| t.contains("assert")),
        "assert must lower, kinds={:?} texts={:?}",
        java_kinds(&cfg),
        java_texts(&cfg)
    );
}

#[test]
fn test_java_switch_rule_with_when_guard() {
    let code = r#"
public class Demo {
    public int sw(Object o) {
        return switch (o) {
            case Integer i when i > 0 -> i;
            case String s -> s.length();
            default -> 0;
        };
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "sw").unwrap();
    assert!(
        java_texts(&cfg)
            .iter()
            .any(|t| t.contains("i > 0") || t.trim() == "i > 0"),
        "when guard must lower, got {:?}",
        java_texts(&cfg)
    );
    assert!(
        !java_texts(&cfg)
            .iter()
            .any(|t| t.trim_start().starts_with("return switch")),
        "switch expression must not stay opaque, got {:?}",
        java_texts(&cfg)
    );
}

#[test]
fn test_java_try_exception_from_body_statement() {
    let code = r#"
public class Demo {
    public int twc() {
        try {
            System.out.println("mayThrow");
            return 1;
        } catch (Exception e) {
            return 0;
        }
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "twc").unwrap();
    let throw_sites = java_block_ids(&cfg, "mayThrow");
    let catch_rets = java_block_ids(&cfg, "return 0");
    assert!(!throw_sites.is_empty(), "body call must lower");
    assert!(!catch_rets.is_empty(), "catch return must lower");
    assert!(
        throw_sites.iter().any(|from| {
            cfg.edges.iter().any(|e| {
                e.from == *from && e.edge_type == CfgEdgeType::Exception && {
                    // Exception target can reach catch return
                    use std::collections::{HashSet, VecDeque};
                    let mut seen = HashSet::new();
                    let mut q = VecDeque::from([e.to]);
                    while let Some(n) = q.pop_front() {
                        if catch_rets.contains(&n) {
                            return true;
                        }
                        if !seen.insert(n) {
                            continue;
                        }
                        for edge in &cfg.edges {
                            if edge.from == n {
                                q.push_back(edge.to);
                            }
                        }
                    }
                    false
                }
            })
        }),
        "Exception edge must leave the body statement block, not only try entry"
    );
}

#[test]
fn test_java_finally_on_return() {
    let code = r#"
public class Demo {
    public int withFinally() {
        try {
            return 1;
        } finally {
            System.out.println("cleanup");
        }
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "withFinally").unwrap();
    let texts = java_texts(&cfg);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("cleanup") || t.contains("println")),
        "finally body must run on return path, got {texts:?}"
    );
    let ret = java_block_ids(&cfg, "return 1");
    let cleanup = java_block_ids(&cfg, "cleanup");
    let cleanup2 = java_block_ids(&cfg, "println");
    let cleans: Vec<_> = cleanup.into_iter().chain(cleanup2).collect();
    assert!(!ret.is_empty() && !cleans.is_empty());
    assert!(
        ret.iter().any(|r| {
            cleans.iter().any(|c| {
                cfg.edges.iter().any(|e| e.from == *r && e.to == *c) || {
                    use std::collections::{HashSet, VecDeque};
                    let mut seen = HashSet::new();
                    let mut q = VecDeque::from([*r]);
                    while let Some(n) = q.pop_front() {
                        if n == *c {
                            return true;
                        }
                        if !seen.insert(n) {
                            continue;
                        }
                        for e in &cfg.edges {
                            if e.from == n {
                                q.push_back(e.to);
                            }
                        }
                    }
                    false
                }
            })
        }),
        "return must reach finally cleanup"
    );
}

#[test]
fn test_java_throw_exits() {
    let code = r#"
public class Demo {
    public void boom() {
        throw new RuntimeException("x");
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "boom").unwrap();
    assert!(
        java_texts(&cfg).iter().any(|t| t.contains("throw")),
        "throw must appear"
    );
    assert!(
        cfg.edges.iter().any(|e| {
            matches!(
                e.edge_type,
                CfgEdgeType::Exception | CfgEdgeType::Return | CfgEdgeType::Jump
            )
        }),
        "throw must terminate with Exception/Return/Jump edge"
    );
}

#[test]
fn test_java_compact_constructor_cfg() {
    let code = r#"
public record Point(int x, int y) {
    public Point {
        if (x < 0) throw new IllegalArgumentException();
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "Point").unwrap();
    assert!(
        java_texts(&cfg)
            .iter()
            .any(|t| t.contains("throw") || t.contains("IllegalArgument")),
        "compact ctor body must appear in CFG: {:?}",
        java_texts(&cfg)
    );
}

#[test]
fn test_java_static_initializer_cfg() {
    let code = r#"
public class C {
    static {
        System.out.println("static");
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "<clinit>").unwrap();
    assert!(
        java_texts(&cfg)
            .iter()
            .any(|t| t.contains("println") || t.contains("static")),
        "static initializer body must appear: {:?}",
        java_texts(&cfg)
    );
}

#[test]
fn test_java_instance_initializer_cfg() {
    let code = r#"
public class C {
    {
        System.out.println("instance");
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "<initblock>0").unwrap();
    assert!(
        java_texts(&cfg)
            .iter()
            .any(|t| t.contains("println") || t.contains("instance")),
        "instance initializer must be CFG-reachable: {:?}",
        java_texts(&cfg)
    );
}

#[test]
fn test_java_lambda_body_reachable_from_enclosing_method() {
    // java-grammar-remainder: lambda bodies are CFG-reachable via the
    // existing nested-sub-CFG machinery (`visit_nested_subcfg`) when
    // building the CFG for the enclosing method.
    let code = r#"
public class Printer {
    public void run() {
        xs.forEach(s -> System.out.println(s));
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "run").unwrap();
    assert!(
        java_texts(&cfg).iter().any(|t| t.contains("println")),
        "lambda body statement must appear in enclosing method's CFG: {:?}",
        java_texts(&cfg)
    );
}

#[test]
fn test_java_lambda_direct_cfg_lookup_by_synthetic_name() {
    // java-grammar-remainder: `$lambda$N` also resolves directly via
    // `build_cfg_for_function`, matching rgctl-lang-java's naming
    // scheme for the (common) single-enclosing-callable case.
    let code = r#"
public class Printer {
    public void run() {
        xs.forEach(s -> System.out.println(s));
    }
}
"#;
    let cfg = build_cfg_for_function("java", code, "$lambda$0").unwrap();
    assert!(
        java_texts(&cfg).iter().any(|t| t.contains("println")),
        "lambda CFG built directly by name must contain its body statement: {:?}",
        java_texts(&cfg)
    );
}

#[test]
fn test_php_if_else_branching() {
    let code = r#"<?php
function example($x) {
    if ($x > 0) {
        return 1;
    } else {
        return 2;
    }
}
"#;
    let cfg = build_cfg_for_function("php", code, "example").unwrap();
    assert!(
        cfg.blocks.len() >= 4,
        "expected branching CFG for PHP if/else"
    );
}

#[test]
fn test_php_foreach_cycle() {
    let code = r#"<?php
function example($items) {
    foreach ($items as $item) {
        process($item);
    }
}
"#;
    let cfg = build_cfg_for_function("php", code, "example").unwrap();
    assert!(cfg.has_cycle(), "foreach must cycle");
}

#[test]
fn test_ruby_if_else_branching() {
    let code = r#"
def example(x)
  if x > 0
    return 1
  else
    return 2
  end
end
"#;
    let cfg = build_cfg_for_function("ruby", code, "example").unwrap();
    assert!(
        cfg.blocks.len() >= 4,
        "expected branching CFG for Ruby if/else"
    );
}

#[test]
fn test_ruby_while_cycle() {
    let code = r#"
def example(items)
  while items.length > 0
    items.pop
  end
end
"#;
    let cfg = build_cfg_for_function("ruby", code, "example").unwrap();
    assert!(cfg.has_cycle(), "while must cycle");
}

#[test]
fn test_ruby_begin_rescue_exception_edge() {
    let code = r#"
def example
  begin
    risky
  rescue StandardError
    recover
  end
end
"#;
    let cfg = build_cfg_for_function("ruby", code, "example").unwrap();
    assert!(cfg.blocks.len() >= 2, "expected CFG for begin/rescue body");
}

#[test]
fn test_ruby_plain_begin_descends_into_its_body() {
    for source in [
        "def example\n begin\n end\nend\n",
        "def example\n begin\n  work()\n end\nend\n",
        "def example\n value = begin\n  work()\n end\n consume(value)\nend\n",
    ] {
        let tree = crate::language_profile::parse_source("ruby", source.as_bytes()).unwrap();
        assert!(!tree.root_node().has_error());
        let cfg = build_cfg_for_function("ruby", source, "example").unwrap();
        let reachable = cfg.reachable_blocks();
        assert!(!cfg.exits.is_empty());
        assert!(cfg.exits.iter().all(|exit| reachable.contains(exit)));
        assert!(!cfg.has_cycle());
        if source.contains("work()") {
            assert!(
                cfg.blocks
                    .values()
                    .flat_map(|b| &b.statements)
                    .any(|s| s.text == "work()")
            );
        }
    }
}

#[test]
fn test_ruby_nested_begin_preserves_reaching_definitions() {
    use crate::pdg::ProgramDependenceGraph;
    use crate::slicing::{BackwardSlicer, SliceCriterion};

    let source = "def example\n enabled = false\n begin\n  enabled = true\n  begin\n   token = enabled\n  end\n end\n consume(token, enabled)\nend\n";
    let cfg = build_cfg_for_function("ruby", source, "example").unwrap();
    let pdg = ProgramDependenceGraph::build(&cfg, source.as_bytes()).unwrap();
    for (variable, from, to) in [("enabled", 4, 6), ("token", 6, 9), ("enabled", 4, 9)] {
        assert!(
            pdg.data_deps.iter().any(|dep| dep.variable == variable
                && pdg.nodes[&dep.from].statement.line == from
                && pdg.nodes[&dep.to].statement.line == to),
            "missing {variable}: {from} -> {to}"
        );
    }
    let slice = BackwardSlicer::new(&pdg, &cfg)
        .slice(SliceCriterion {
            variable: "token".into(),
            line: 9,
        })
        .unwrap();
    assert!(slice.lines.contains(&4));
    assert!(slice.lines.contains(&6));
    assert!(slice.lines.contains(&9));
    // Plain begin wrappers do not change local visibility or dependencies.
    // Keep line numbers equal to compare with the unwrapped Ruby body.
    let unwrapped = "def example\n enabled = false\n\n  enabled = true\n\n   token = enabled\n\n\n consume(token, enabled)\nend\n";
    let reference_cfg = build_cfg_for_function("ruby", unwrapped, "example").unwrap();
    let reference_pdg =
        ProgramDependenceGraph::build(&reference_cfg, unwrapped.as_bytes()).unwrap();
    let dependencies = |graph: &ProgramDependenceGraph| -> HashSet<_> {
        graph
            .data_deps
            .iter()
            .map(|dep| {
                (
                    graph.nodes[&dep.from].statement.line,
                    graph.nodes[&dep.to].statement.line,
                    dep.variable.clone(),
                    dep.dep_type as u8,
                )
            })
            .collect()
    };
    assert_eq!(dependencies(&pdg), dependencies(&reference_pdg));
}

#[test]
fn test_ruby_plain_begin_preserves_return_termination() {
    let source = "def example\n begin\n  return 1\n  hidden()\n end\n outside()\nend\n";
    let cfg = build_cfg_for_function("ruby", source, "example").unwrap();
    let statements: Vec<_> = cfg.blocks.values().flat_map(|b| &b.statements).collect();
    assert!(statements.iter().any(|s| s.kind == StatementKind::Return));
    assert!(
        !statements
            .iter()
            .any(|s| s.text.contains("hidden") || s.text.contains("outside"))
    );
}

#[test]
fn test_ruby_if_modifier_no_stack_overflow() {
    let code = r#"
def create(params)
  system(params[:debug]) if params[:debug]
end
"#;
    let cfg = build_cfg_for_function("ruby", code, "create").unwrap();
    assert!(cfg.blocks.len() >= 2, "expected branches for if modifier");
}

#[test]
fn test_puppet_if_else_cfg() {
    let code = r#"
class profile::web {
  if $facts['os']['family'] == 'RedHat' {
    package { 'httpd': ensure => installed }
  } else {
    package { 'apache2': ensure => installed }
  }
}
"#;
    let cfg = build_cfg_for_function("puppet", code, "profile::web").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "expected if/else branches, got {}",
        cfg.blocks.len()
    );
    assert!(
        cfg.edges
            .iter()
            .any(|e| matches!(e.edge_type, CfgEdgeType::IfTrue | CfgEdgeType::IfFalse)),
        "expected conditional edges"
    );
}

#[test]
fn test_puppet_case_branches() {
    let code = r#"
class profile::os {
  case $facts['os']['family'] {
    'RedHat': { include profile::yum }
    'Debian': { include profile::apt }
    default:  { notify { 'unsupported': } }
  }
}
"#;
    let cfg = build_cfg_for_function("puppet", code, "profile::os").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "expected case arms, got {}",
        cfg.blocks.len()
    );
}

#[test]
fn test_kotlin_if_and_when_cfg() {
    let code = r#"
class OrderService {
  fun validate(x: Int): Int {
    return if (x > 0) x else -x
  }
  fun find(id: Long): String {
    return when (id) {
      0L -> "none"
      else -> "order"
    }
  }
}
"#;
    let if_cfg = build_cfg_for_function("kotlin", code, "validate").unwrap();
    assert!(
        if_cfg.blocks.len() >= 3,
        "kotlin if should branch, got {}",
        if_cfg.blocks.len()
    );
    let when_cfg = build_cfg_for_function("kotlin", code, "find").unwrap();
    assert!(
        when_cfg.blocks.len() >= 3,
        "kotlin when should fan out, got {}",
        when_cfg.blocks.len()
    );
}

#[test]
fn test_groovy_if_cfg() {
    let code = r#"
class OrderService {
  int validate(int x) {
    if (x > 0) {
      return x;
    } else {
      return -x;
    }
  }
}
"#;
    let cfg = build_cfg_for_function("groovy", code, "validate").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "groovy if should branch, got {}",
        cfg.blocks.len()
    );
}

#[test]
fn python_with_and_match_build_cfg() {
    let code = r#"
def demo(x):
    with open("f") as f:
        y = f.read()
    match x:
        case 1:
            return y
        case _:
            return None
"#;
    let cfg = build_cfg_for_function("python", code, "demo").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "with/match should produce multiple blocks, got {}",
        cfg.blocks.len()
    );
}

#[test]
fn lexical_shadow_gets_distinct_scoped_ids() {
    let code = r#"
fn shadow_demo() {
    let x = 1;
    {
        let x = 2;
        let _inner = x;
    }
    let _outer = x;
}
"#;
    let cfg = build_cfg_for_function("rust", code, "shadow_demo").unwrap();
    let mut names = std::collections::HashSet::new();
    for block in cfg.blocks.values() {
        for stmt in &block.statements {
            for d in &stmt.defined_vars {
                if let crate::cfg::DefVar::Local(n) = d {
                    if n == "x" || n.starts_with("x#") {
                        names.insert(n.clone());
                    }
                }
            }
        }
    }
    assert!(
        names.contains("x") && names.iter().any(|n| n.starts_with("x#")),
        "expected outer x and shadowed x#N, got {names:?}"
    );
}

#[test]
fn dead_preproc_if_zero_is_skipped() {
    let code = r#"
int live(int a) {
#if 0
    dead_call(a);
#else
    live_call(a);
#endif
    return a;
}
"#;
    let cfg = build_cfg_for_function("c", code, "live").unwrap();
    let texts: Vec<_> = cfg
        .blocks
        .values()
        .flat_map(|b| b.statements.iter().map(|s| s.text.clone()))
        .collect();
    assert!(
        texts.iter().all(|t| !t.contains("dead_call")),
        "expected #if 0 body omitted, texts={texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("live_call")),
        "expected #else arm kept, texts={texts:?}"
    );
}

#[test]
fn seek_function_node_validates_kind() {
    let code = "fn target() { let x = 1; }\nfn other() {}\n";
    let tree = parse_language("rust", code.as_bytes()).unwrap();
    let start = code.find("fn target").unwrap();
    let end = code.find("}\nfn other").unwrap() + 1;
    let node = seek_function_node(&tree, "rust", start, end)
        .unwrap()
        .expect("function node");
    assert_eq!(node.kind(), "function_item");
}

#[test]
fn test_swift_if_cfg() {
    let code = r#"
func validate(_ x: Int) -> Int {
  if x > 0 {
    return x
  } else {
    return -x
  }
}
"#;
    let cfg = build_cfg_for_function("swift", code, "validate").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "swift if should branch, got {}",
        cfg.blocks.len()
    );
}

#[test]
fn test_scala_if_cfg() {
    let code = r#"
object App {
  def validate(x: Int): Int = {
    if (x > 0) x else -x
  }
}
"#;
    let cfg = build_cfg_for_function("scala", code, "validate").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "scala if should branch, got {}",
        cfg.blocks.len()
    );
}

#[test]
fn test_dart_if_cfg() {
    let code = r#"
int validate(int x) {
  if (x > 0) {
    return x;
  } else {
    return -x;
  }
}
"#;
    let cfg = build_cfg_for_function("dart", code, "validate").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "dart if should branch, got {}",
        cfg.blocks.len()
    );
}

#[test]
fn test_lua_if_cfg() {
    let code = r#"
function validate(x)
  if x > 0 then
    return x
  else
    return -x
  end
end
"#;
    let cfg = build_cfg_for_function("lua", code, "validate").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "lua if should branch, got {}",
        cfg.blocks.len()
    );
}

#[test]
fn test_bash_if_cfg() {
    let code = r#"
validate() {
  if [ "$1" -gt 0 ]; then
    echo "$1"
  else
    echo "0"
  fi
}
"#;
    let cfg = build_cfg_for_function("bash", code, "validate").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "bash if should branch, got {}",
        cfg.blocks.len()
    );
}

#[test]
fn test_elixir_if_cfg() {
    let code = r#"
defmodule App do
  def validate(x) do
    if x > 0 do
      x
    else
      -x
    end
  end
end
"#;
    let cfg = build_cfg_for_function("elixir", code, "validate").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "elixir if should branch, got {}",
        cfg.blocks.len()
    );
    assert!(
        cfg.edges
            .iter()
            .any(|e| matches!(e.edge_type, CfgEdgeType::IfTrue | CfgEdgeType::IfFalse)),
        "expected conditional edges"
    );
}

#[test]
fn test_hcl_conditional_cfg() {
    let code = r#"
resource "aws_instance" "web" {
  ami = var.use_arm ? "ami-arm" : "ami-x86"
  count = var.enabled ? 1 : 0
}
"#;
    let cfg = build_cfg_for_function("hcl", code, "resource.aws_instance.web").unwrap();
    assert!(
        cfg.blocks.len() >= 3,
        "hcl conditional should branch, got {}",
        cfg.blocks.len()
    );
}

#[test]
fn test_sql_function_cfg() {
    let code = r#"
CREATE FUNCTION validate(x INT) RETURNS INT
BEGIN
  IF x > 0 THEN
    RETURN x;
  ELSE
    RETURN -x;
  END IF;
END;
"#;
    let cfg = build_cfg_for_function("sql", code, "validate");
    // Grammars vary on create_function body shape; require at least a CFG.
    let cfg = cfg.expect("sql create_function CFG");
    assert!(
        cfg.blocks.len() >= 2,
        "sql function should produce CFG, got {}",
        cfg.blocks.len()
    );
}

#[test]
fn test_ruby_case_and_begin_rescue_cfg() {
    let code = r#"
class OrderHarness
  def evaluate(mode, amount)
    total = case mode
            when 1
              amount + 10
            else
              amount
            end
    begin
      risky(total)
    rescue StandardError => e
      fallback(e)
    ensure
      cleanup()
    end
  end
end
"#;
    let cfg = build_cfg_for_function("ruby", code, "evaluate").unwrap();
    assert!(
        cfg.blocks.len() >= 6,
        "ruby case + begin/rescue/ensure should lower into multiple blocks, got {}",
        cfg.blocks.len()
    );
    assert!(
        cfg.edges
            .iter()
            .any(|e| matches!(e.edge_type, CfgEdgeType::IfTrue | CfgEdgeType::IfFalse)),
        "expected conditional edges from Ruby case/when"
    );
    assert!(
        cfg.edges
            .iter()
            .any(|e| matches!(e.edge_type, CfgEdgeType::Exception)),
        "expected Exception edge from Ruby begin/rescue"
    );
}

#[test]
fn test_swift_and_dart_switch_cfg() {
    let swift_code = r#"
func cfgSwitch(_ code: Int) -> Int {
    switch code {
    case 1:
        return 10
    case 2:
        return 20
    default:
        return 0
    }
}
"#;
    let swift_cfg = build_cfg_for_function("swift", swift_code, "cfgSwitch").unwrap();
    assert!(
        swift_cfg.blocks.len() >= 4,
        "swift switch should branch across entries, got {} blocks",
        swift_cfg.blocks.len()
    );

    let dart_code = r#"
class CfgFeatures {
  int cfgSwitch(int code) {
    switch (code) {
      case 1:
        return 10;
      case 2:
        return 20;
      default:
        return 0;
    }
  }
}
"#;
    let dart_cfg = build_cfg_for_function("dart", dart_code, "cfgSwitch").unwrap();
    assert!(
        dart_cfg.blocks.len() >= 4,
        "dart switch should branch across cases, got {} blocks",
        dart_cfg.blocks.len()
    );
}

#[test]
fn test_scala_match_and_try_catch_case_clause_cfg() {
    let scala_code = r#"
class CfgFeatures {
  def cfgMatch(code: Int): Int = {
    code match {
      case 1 => 10
      case x if x > 2 => 20
      case _ => 0
    }
  }

  def cfgTryCatch(code: Int): Int = {
    try {
      cfgMatch(code)
    } catch {
      case _: RuntimeException => -1
    } finally {
      val done = 1
    }
  }
}
"#;
    let match_cfg = build_cfg_for_function("scala", scala_code, "cfgMatch").unwrap();
    assert!(
        match_cfg.blocks.len() >= 6,
        "scala match should branch across case_clause arms, got {} blocks",
        match_cfg.blocks.len()
    );
    let try_cfg = build_cfg_for_function("scala", scala_code, "cfgTryCatch").unwrap();
    assert!(
        try_cfg
            .edges
            .iter()
            .any(|e| matches!(e.edge_type, CfgEdgeType::Exception)),
        "scala try/catch should emit Exception edge"
    );
}

#[test]
fn same_line_java_overloads_require_exact_byte_ranges() {
    let first = "int quote(int value) { if (value > 0) { return 1; } return 0; }";
    let second = "int quote(String value) { return 2; }";
    let source = format!("class Library {{ {first} {second} }}");
    let parsed = ParsedSourceFile::parse("java", source.as_bytes()).unwrap();
    assert!(parsed.function_node_for_span("quote", 1, 1).is_none());
    assert!(
        parsed
            .build_cfg("java", source.as_bytes(), "quote")
            .is_err()
    );
    let first_start = source.find(first).unwrap();
    let second_start = source.find(second).unwrap();
    let branching = parsed
        .build_cfg_for_byte_range(
            "java",
            source.as_bytes(),
            "quote",
            first_start,
            first_start + first.len(),
        )
        .unwrap();
    let straight = parsed
        .build_cfg_for_byte_range(
            "java",
            source.as_bytes(),
            "quote",
            second_start,
            second_start + second.len(),
        )
        .unwrap();
    assert!(branching.blocks.len() > straight.blocks.len());
}

#[test]
fn tier1_name_only_cfg_refuses_same_named_methods() {
    for (language, source) in [
        (
            "cpp",
            "class A { int quote(int x) {return x;} int quote(double x) {return 2;} };",
        ),
        (
            "csharp",
            "class A { int quote(int x) {return x;} int quote(string x) {return 2;} }",
        ),
        (
            "typescript",
            "class A { quote(x:number){return x;} } class B { quote(x:string){return 2;} }",
        ),
        (
            "python",
            "class A:\n def quote(self, x):\n  return x\nclass B:\n def quote(self, x):\n  return 2\n",
        ),
    ] {
        assert!(
            build_cfg_for_function(language, source, "quote").is_err(),
            "{language}: name-only lookup picked an arbitrary body"
        );
    }
}

#[test]
fn java_name_only_cfg_refuses_overloads() {
    assert!(
        build_cfg_for_function(
            "java",
            "class A { int quote(int x) {return x;} int quote(String x) {return 2;} }",
            "quote"
        )
        .is_err()
    );
}
