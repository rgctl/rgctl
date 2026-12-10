//! Go CFG analysis against the ecommerce-go fixture (no embedded dashboard required).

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
