use super::*;

#[test]
fn bundled_loads_all_tier1() {
    let set = TaintRuleSet::bundled().expect("bundled");
    for lang in [
        "python",
        "javascript",
        "typescript",
        "rust",
        "go",
        "java",
        "csharp",
        "c",
        "cpp",
        "php",
        "ruby",
        "puppet",
        "kotlin",
        "groovy",
        "swift",
        "scala",
        "dart",
        "elixir",
        "lua",
        "bash",
    ] {
        assert!(set.for_language(lang).is_some(), "missing rules for {lang}");
    }
}

#[test]
fn python_http_to_sql_classify() {
    let set = TaintRuleSet::bundled().unwrap();
    let rules = set.for_language("python").unwrap();
    let (src, _, _) = rules.classify("q = request.GET['id']");
    assert_eq!(src, Some(TaintSource::HttpParameter));
    let (_, sink2, _) = rules.classify("cursor.execute(q)");
    assert_eq!(sink2, Some(TaintSink::SqlQuery));
}

#[test]
fn classification_retains_pack_and_rule_metadata() {
    let set = TaintRuleSet::bundled().unwrap();
    let rules = set.for_language("python").unwrap();

    let classified = rules.classify_with_metadata("q = request.GET['id']");
    let (_, source_meta) = classified.source.expect("HTTP source match");
    assert_eq!(source_meta.pack_id, "python-builtins");
    assert_eq!(source_meta.rule_id, "py-src-http");
    assert_eq!(source_meta.role, RuleRole::Source);
    assert_eq!(source_meta.kind, "HttpParameter");

    let classified = rules.classify_with_metadata("cursor.execute(q)");
    let (_, sink_meta) = classified.sink.expect("SQL sink match");
    assert_eq!(sink_meta.pack_id, "python-builtins");
    assert_eq!(sink_meta.family, None);
    assert_eq!(sink_meta.rule_id, "py-sink-sql");
    assert_eq!(sink_meta.cwe.as_deref(), Some("CWE-89"));
}

#[test]
fn merge_yaml_preserves_methodology_family_metadata() {
    let mut set = TaintRuleSet::empty();
    set.merge_yaml(
        r#"
schema_version: 1
id: test-methodology
family: privacy
languages: [python]
rules:
  - id: pii-email
    role: source
    kind: EnvironmentVar
    match:
      type: substring
      value: user_email
"#,
    )
    .expect("merge test methodology pack");

    let classified = set
        .for_language("python")
        .expect("python rules")
        .classify_with_metadata("user_email = os.environ['USER_EMAIL']");
    let (_, metadata) = classified.source.expect("PII source match");
    assert_eq!(metadata.pack_id, "test-methodology");
    assert_eq!(metadata.family.as_deref(), Some("privacy"));
    assert_eq!(metadata.rule_id, "pii-email");
}

#[test]
fn reject_bad_schema_version() {
    let yaml = r#"
schema_version: 99
id: bad
languages: [python]
rules: []
"#;
    let err = parse_document(yaml)
        .and_then(|d| {
            let mut s = TaintRuleSet::empty();
            s.merge_document(&d)
        })
        .unwrap_err();
    assert!(matches!(
        err,
        TaintRuleError::UnsupportedVersion { found: 99, .. }
    ));
}

#[test]
fn overlay_prepends_sink() {
    let set = TaintRuleSet::bundled()
        .unwrap()
        .scoped(&["java".into()])
        .with_overlays(&["ObjectMapper.readValue"]);
    let rules = set.for_language("java").unwrap();
    let (_, sink, _) = rules.classify("mapper.ObjectMapper.readValue(json)");
    assert_eq!(sink, Some(TaintSink::CodeEval));
}

#[test]
fn cwe_catalog_has_owasp_core() {
    let patterns = bundled_cwe_catalog().unwrap();
    assert!(patterns.len() >= 10);
    assert!(patterns.iter().any(|p| p.cwe_id == "CWE-89"));
    assert!(patterns.iter().any(|p| p.cwe_id == "CWE-79"));
}

#[test]
fn c_printf_unless_sprintf() {
    let set = TaintRuleSet::bundled().unwrap();
    let rules = set.for_language("c").unwrap();
    let (_, sink, _) = rules.classify("printf(user)");
    assert_eq!(sink, Some(TaintSink::HtmlRender));
    let (_, sink2, _) = rules.classify("snprintf(buf, n, user)");
    assert_ne!(sink2, Some(TaintSink::HtmlRender));
}

#[test]
fn classify_microbench_python_under_budget() {
    let set = TaintRuleSet::bundled().unwrap();
    let rules = set.for_language("python").unwrap();
    let samples = [
        "q = request.GET['id']",
        "cursor.execute(q)",
        "os.system(cmd)",
        "x = int(q)",
        "safe = html.escape(q)",
    ];
    let start = std::time::Instant::now();
    let mut hits = 0u64;
    for _ in 0..50_000 {
        for s in &samples {
            let (a, b, c) = rules.classify(s);
            if a.is_some() || b.is_some() || c.is_some() {
                hits += 1;
            }
        }
    }
    let elapsed = start.elapsed();
    assert!(hits > 0);
    // Loose budget: 250k classify calls should finish well under 2s on CI/dev.
    assert!(
        elapsed.as_secs_f64() < 2.0,
        "classify microbench too slow: {elapsed:?}"
    );
}
