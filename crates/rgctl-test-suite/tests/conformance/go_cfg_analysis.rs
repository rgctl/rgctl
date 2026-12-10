//! Go CFG analysis against the ecommerce-go fixture (no embedded dashboard required).

use rgctl::analysis::pdg::DataDepType;
use rgctl::analysis::{
    BlockId, ControlFlowGraph, ParsedSourceFile, ProgramDependenceGraph, build_cfg_for_function,
    cfg_language_id_from_path,
};
use std::path::Path;

const GO_REPO: &str = "/Users/sshaaf/git/rust/rgctl-tests/ecommerce-go";

fn go_repo() -> std::path::PathBuf {
    std::env::var("RGCTL_GO_REPO")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(GO_REPO))
}

#[test]
fn go_cfg_language_profile_maps_extension() {
    let path = Path::new("internal/handler/auth.go");
    assert_eq!(cfg_language_id_from_path(path), Some("go"));
}

#[test]
fn go_cfg_builds_auth_login_from_fixture() {
    let repo = go_repo();
    let file = repo.join("internal/handler/auth.go");
    if !file.is_file() {
        eprintln!("skip: go fixture not found at {}", file.display());
        return;
    }

    let source = std::fs::read_to_string(&file).unwrap();
    let cfg = build_cfg_for_function("go", &source, "Login").expect("Login CFG");
    assert!(cfg.blocks.len() >= 4, "expected branching CFG for Login");

    let pdg = ProgramDependenceGraph::build(&cfg, source.as_bytes()).expect("Login PDG");
    assert!(!pdg.nodes.is_empty());
}

#[test]
fn go_cfg_builds_package_level_function() {
    let repo = go_repo();
    let file = repo.join("internal/handler/auth.go");
    if !file.is_file() {
        eprintln!("skip: go fixture not found at {}", file.display());
        return;
    }

    let source = std::fs::read_to_string(&file).unwrap();
    let cfg = build_cfg_for_function("go", &source, "NewAuthHandler").expect("NewAuthHandler CFG");
    assert!(!cfg.blocks.is_empty());
}

fn statement_block(cfg: &ControlFlowGraph, text: &str) -> BlockId {
    cfg.blocks
        .values()
        .find(|block| block.statements.iter().any(|stmt| stmt.text.trim() == text))
        .unwrap_or_else(|| panic!("CFG has no statement {text:?}"))
        .id
}

fn path_statements<'a>(cfg: &'a ControlFlowGraph, path: &[BlockId]) -> Vec<&'a str> {
    path.iter()
        .flat_map(|id| &cfg.blocks[id].statements)
        .map(|stmt| stmt.text.trim())
        .collect()
}

fn linked_go_cfg(source: &str, name: &str) -> ControlFlowGraph {
    let source = source.as_bytes();
    ParsedSourceFile::parse("go", source)
        .expect("parse Go source")
        .build_linked_cfg("go", source, name, None)
        .expect("build linked CFG")
}

#[test]
fn go_cfg_deferred_closure_bodies_run_in_lifo_order() {
    let source = r#"package example

func cleanup(log *[]int) int {
    defer func() {
        *log = append(*log, 1)
    }()
    defer func() {
        *log = append(*log, 2)
    }()
    return len(*log)
}
"#;
    let cfg = linked_go_cfg(source, "cleanup");
    let return_block = statement_block(&cfg, "return len(*log)");
    let paths: Vec<_> = cfg
        .exits
        .iter()
        .flat_map(|&exit| cfg.find_paths(return_block, exit))
        .collect();
    assert!(!paths.is_empty(), "the return must reach an exit");

    let first_body = "*log = append(*log, 1)";
    let second_body = "*log = append(*log, 2)";
    for path in paths {
        let statements = path_statements(&cfg, &path);
        let body_order: Vec<_> = statements
            .iter()
            .copied()
            .filter(|&stmt| stmt == first_body || stmt == second_body)
            .collect();
        assert_eq!(
            body_order,
            [second_body, first_body],
            "return-to-exit path must execute both closure bodies, in LIFO order: {statements:?}"
        );
    }
}

#[test]
fn go_cfg_deferred_recover_body_is_reachable_from_panic() {
    let source = r#"package example

func handle(trigger bool) (recovered bool) {
    defer func() {
        if recover() != nil {
            recovered = true
        }
    }()
    if trigger {
        panic("halt")
    }
    return false
}
"#;
    let cfg = linked_go_cfg(source, "handle");
    let panic_block = statement_block(&cfg, r#"panic("halt")"#);
    let normal_return = statement_block(&cfg, "return false");
    assert!(
        !cfg.find_paths(cfg.entry, normal_return).is_empty(),
        "the non-panic arm must still reach the normal return"
    );
    assert!(
        cfg.find_paths(panic_block, normal_return).is_empty(),
        "the panic arm must never reach the normal return"
    );

    let paths: Vec<_> = cfg
        .exits
        .iter()
        .flat_map(|&exit| cfg.find_paths(panic_block, exit))
        .map(|path| path_statements(&cfg, &path))
        .collect();
    assert!(
        paths.iter().any(|path| path.contains(&"recovered = true")),
        "panic-to-exit flow must reach the recover body: {paths:?}"
    );
}

fn go_pdg_return_inputs(source: &str) -> Vec<(String, String)> {
    let cfg = ParsedSourceFile::parse("go", source.as_bytes())
        .expect("parse pointer fixture")
        .build_cfg_without_operands("go", source.as_bytes(), "example")
        .expect("Go CFG without operand capture");
    let cfg: ControlFlowGraph =
        serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).expect("round-trip CFG");
    let pdg = ProgramDependenceGraph::build(&cfg, source.as_bytes()).expect("Go PDG");
    let return_id = pdg
        .nodes
        .values()
        .find(|node| node.statement.text.trim() == "return val")
        .expect("return statement")
        .id;
    let mut inputs: Vec<_> = pdg
        .data_deps
        .iter()
        .filter(|dep| dep.to == return_id && dep.dep_type == DataDepType::Flow)
        .map(|dep| {
            (
                pdg.nodes[&dep.from].statement.text.trim().to_owned(),
                dep.variable.clone(),
            )
        })
        .collect();
    inputs.sort_unstable();
    inputs
}

#[test]
fn go_pdg_pointer_store_replaces_a_definite_local_target() {
    let source = r#"package example
func example() int {
    val := 1
    other := 2
    ptr := &val
    *ptr = 99
    other = 100
    _ = other
    return val
}
"#;
    assert_eq!(
        go_pdg_return_inputs(source),
        [("*ptr = 99".to_owned(), "val".to_owned())]
    );
}

#[test]
fn go_pdg_pointer_store_preserves_an_old_value_when_the_target_can_differ() {
    let source = r#"package example
func example(redirect bool) int {
    val := 1
    other := 2
    ptr := &val
    if redirect {
        ptr = &other
    }
    *ptr = 99
    return val
}
"#;
    assert_eq!(
        go_pdg_return_inputs(source),
        [
            ("*ptr = 99".to_owned(), "val".to_owned()),
            ("val := 1".to_owned(), "val".to_owned()),
        ]
    );
    let across_blocks = source.replace("return val", "if val > 0 { _ = other }\n    return val");
    assert_eq!(
        go_pdg_return_inputs(&across_blocks),
        go_pdg_return_inputs(source)
    );
}

#[test]
fn go_pdg_pointer_store_respects_copies_rebinding_and_shadowing() {
    let source = r#"package example
func example() int {
    val := 1
    other := 2
    ptr := &val
    copy := ptr
    {
        val := 3
        ptr := &val
        *ptr = 8
        _ = val
    }
    ptr = &other
    *ptr = 9
    *copy = 99
    _ = other
    return val
}
"#;
    assert_eq!(
        go_pdg_return_inputs(source),
        [("*copy = 99".to_owned(), "val".to_owned())]
    );
}

#[test]
fn go_pdg_pointer_store_keeps_an_old_definition_after_the_pointer_address_escapes() {
    let source = r#"package example
func example() int {
    val := 1
    ptr := &val
    rebind(&ptr)
    *ptr = 99
    return val
}
"#;
    assert_eq!(
        go_pdg_return_inputs(source),
        [
            ("*ptr = 99".to_owned(), "val".to_owned()),
            ("val := 1".to_owned(), "val".to_owned()),
        ]
    );
}

#[test]
fn go_pdg_closure_capture_reads_the_value_at_invocation() {
    let source = br#"package example
func capture(n int) int {
    base := n + 10
    unrelated := 20
    _ = unrelated
    fn := func() int {
        return base + 1
    }
    base = 30
    return fn()
}

func rebound() int {
    base := 50
    fn := func() int { return base + 1 }
    fn = func() int { return 60 }
    return fn()
}

func parameter() int {
    base := 70
    fn := func(base int) int { return base + 1 }
    return fn(base)
}
"#;
    let parsed = ParsedSourceFile::parse("go", source).expect("parse Go source");
    let inspect = |name| {
        let cfg = parsed
            .build_pdg_inspection_cfg("go", source, name, None)
            .expect("build CFG for PDG inspection");
        ProgramDependenceGraph::build(&cfg, source).expect("build PDG")
    };
    let pdg = inspect("capture");
    let got: Vec<_> = pdg
        .data_deps
        .iter()
        .filter(|dep| dep.dep_type == DataDepType::Flow && pdg.nodes[&dep.to].statement.line == 7)
        .map(|dep| {
            (
                pdg.nodes[&dep.from].statement.text.as_str(),
                dep.variable.as_str(),
            )
        })
        .collect();
    assert_eq!(got, [("base = 30", "base")]);
    for name in ["rebound", "parameter"] {
        assert!(
            inspect(name)
                .nodes
                .values()
                .all(|node| node.statement.text != "return base + 1"),
            "{name} must not attach the original closure's read to the invocation",
        );
    }
}
