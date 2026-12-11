//! Phase 13-style JavaScript/TypeScript analysis: CFG depth, taint, and call relations.

use rgctl::analysis::{
    ProgramDependenceGraph, TaintAnalyzer, TaintSink, TaintSource, build_cfg_for_function,
    canonical_language_id, cfg_language_id_from_path,
};
use rgctl_lang_javascript::JavaScriptPlugin;
use rgctl_lang_typescript::TypeScriptPlugin;
use rgctl_plugin_api::{LanguagePlugin, Relation, RelationType, Symbol, SymbolType};
use std::path::Path;

fn assert_plugin_direct_call_targets(symbols: &[Symbol], relations: &[Relation]) {
    let declaration = |name: &str| {
        symbols
            .iter()
            .find(|symbol| symbol.symbol_type == SymbolType::Function && symbol.name == name)
            .unwrap_or_else(|| panic!("missing {name} declaration"))
            .qualified_name
            .as_deref()
            .expect("module-qualified declaration")
    };
    let calls: Vec<_> = relations
        .iter()
        .filter(|relation| relation.relation_type == RelationType::Calls)
        .collect();
    assert_eq!(
        calls.len(),
        2,
        "expected exactly the two source calls: {calls:?}"
    );
    for target in ["validate", "persist"] {
        assert!(
            calls.iter().any(|relation| {
                relation.from == declaration("register")
                    && relation.to == declaration(target)
                    && !relation.indirect_call
            }),
            "missing exact direct call to {}: {calls:?}",
            declaration(target)
        );
    }
}

#[test]
fn javascript_cfg_language_profile_maps_extension() {
    assert_eq!(canonical_language_id("js"), Some("javascript"));
    assert_eq!(
        cfg_language_id_from_path(Path::new("src/routes/auth.js")),
        Some("javascript")
    );
}

#[test]
fn typescript_cfg_language_profile_maps_extension() {
    assert_eq!(canonical_language_id("ts"), Some("typescript"));
    assert_eq!(
        cfg_language_id_from_path(Path::new("src/routes/auth.ts")),
        Some("typescript")
    );
}

#[test]
fn javascript_taint_detects_http_to_sql_flow() {
    let code = r#"
function bad(req, db) {
    const id = req.params.id;
    db.query("SELECT * FROM users WHERE id = " + id);
}
"#;
    let cfg = build_cfg_for_function("javascript", code, "bad").unwrap();
    let pdg = ProgramDependenceGraph::build(&cfg, code.as_bytes()).unwrap();
    let mut analyzer = TaintAnalyzer::new(&pdg, &cfg);
    analyzer.detect_patterns("javascript");
    let flows = analyzer.analyze();
    assert!(
        flows.iter().any(|f| {
            f.source_type == TaintSource::HttpParameter && f.sink_type == TaintSink::SqlQuery
        }),
        "expected HTTP -> SQL taint flow, got {flows:?}"
    );
}

#[test]
fn typescript_taint_detects_http_to_sql_flow() {
    let code = r#"
function bad(req: any, db: any) {
    const id = req.body.id;
    db.execute("SELECT * FROM users WHERE id = " + id);
}
"#;
    let cfg = build_cfg_for_function("typescript", code, "bad").unwrap();
    let pdg = ProgramDependenceGraph::build(&cfg, code.as_bytes()).unwrap();
    let mut analyzer = TaintAnalyzer::new(&pdg, &cfg);
    analyzer.detect_patterns("typescript");
    let flows = analyzer.analyze();
    assert!(
        flows.iter().any(|f| {
            f.source_type == TaintSource::HttpParameter && f.sink_type == TaintSink::SqlQuery
        }),
        "expected HTTP -> SQL taint flow, got {flows:?}"
    );
}

#[test]
fn javascript_plugin_extracts_call_relations() {
    let source = br#"
function register() {
    validate();
    persist();
}

function validate() {}
function persist() {}
"#;
    let plugin = JavaScriptPlugin::new().unwrap();
    let path = Path::new("svc.js");
    let symbols = plugin.extract_symbols(path, source).unwrap();
    let relations = plugin.extract_relations(path, source, &symbols).unwrap();
    assert_plugin_direct_call_targets(&symbols, &relations);
    assert!(
        symbols
            .iter()
            .filter(|s| s.symbol_type == SymbolType::Function)
            .count()
            >= 3
    );
}

#[test]
fn typescript_plugin_extracts_call_relations() {
    let source = br#"
function register(): void {
    validate();
    persist();
}

function validate(): void {}
function persist(): void {}
"#;
    let plugin = TypeScriptPlugin::new().unwrap();
    let path = Path::new("svc.ts");
    let symbols = plugin.extract_symbols(path, source).unwrap();
    let relations = plugin.extract_relations(path, source, &symbols).unwrap();
    assert_plugin_direct_call_targets(&symbols, &relations);
}

#[test]
fn javascript_switch_cfg_has_multiple_branches() {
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
    assert!(cfg.blocks.len() >= 5, "switch should fan out blocks");
}
