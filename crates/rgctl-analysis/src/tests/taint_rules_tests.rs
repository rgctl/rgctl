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
fn legacy_classification_matches_metadata_classification() {
    let set = TaintRuleSet::bundled().unwrap();
    let rules = set.for_language("python").unwrap();
    for text in [
        "q = request.GET['id']",
        "cursor.execute(q)",
        "safe = html.escape(q)",
        "value = int(q)",
        "ordinary_function(value)",
    ] {
        let (source, sink, sanitizer) = rules.classify(text);
        let rich = rules.classify_with_metadata(text);
        assert_eq!(
            rich.source.as_ref().map(|(kind, _)| *kind),
            source,
            "source classification changed for {text}"
        );
        assert_eq!(
            rich.sink.as_ref().map(|(kind, _)| *kind),
            sink,
            "sink classification changed for {text}"
        );
        assert_eq!(
            rich.sanitizer.as_ref().map(|(kind, _)| kind),
            sanitizer.as_ref(),
            "sanitizer classification changed for {text}"
        );
    }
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
fn metadata_retains_cwe_and_sanitizer_detail_from_yaml() {
    let mut set = TaintRuleSet::empty();
    set.merge_yaml(
        r#"
schema_version: 1
id: secure-coding
family: appsec
languages: [python]
rules:
  - id: py-sink-template
    role: sink
    kind: HtmlRender
    cwe: CWE-79
    match:
      type: substring
      value: render_template
  - id: py-sanitize-email
    role: sanitizer
    kind: Validation
    detail: email_allowlist
    match:
      type: substring
      value: sanitize_email
"#,
    )
    .expect("merge appsec pack");

    let rules = set.for_language("python").expect("python rules");
    let classified = rules.classify_with_metadata("render_template(sanitize_email(value))");
    let (_, sink_metadata) = classified.sink.expect("template sink");
    assert_eq!(sink_metadata.family.as_deref(), Some("appsec"));
    assert_eq!(sink_metadata.rule_id, "py-sink-template");
    assert_eq!(sink_metadata.role, RuleRole::Sink);
    assert_eq!(sink_metadata.kind, "HtmlRender");
    assert_eq!(sink_metadata.cwe.as_deref(), Some("CWE-79"));

    let (sanitizer, sanitizer_metadata) = classified.sanitizer.expect("email sanitizer");
    assert_eq!(sanitizer, Sanitizer::Validation("email_allowlist".into()));
    assert_eq!(sanitizer_metadata.rule_id, "py-sanitize-email");
    assert_eq!(
        sanitizer_metadata.detail.as_deref(),
        Some("email_allowlist")
    );
    assert_eq!(sanitizer_metadata.role, RuleRole::Sanitizer);
}

#[test]
fn yaml_overlay_precedence_is_deterministic_and_project_overrides_builtins() {
    let root = tempfile::tempdir().unwrap();
    let overlays = root.path().join(".rgctl/taint-rules.d");
    std::fs::create_dir_all(&overlays).unwrap();
    let document = |pack: &str, rule: &str| {
        format!(
            r#"
schema_version: 1
id: {pack}
languages: [python]
rules:
  - id: {rule}
    role: sink
    kind: CodeEval
    match:
      type: substring
      value: custom_danger
"#
        )
    };
    std::fs::write(
        overlays.join("a-first.yaml"),
        document("first-pack", "first-rule"),
    )
    .unwrap();
    std::fs::write(
        overlays.join("z-last.yaml"),
        document("last-pack", "last-rule"),
    )
    .unwrap();
    std::fs::write(
        overlays.join("project-wins.yaml"),
        document("project-pack", "project-rule").replace("custom_danger", "cursor.execute"),
    )
    .unwrap();

    let set = TaintRuleSet::load_with_overlays(Some(root.path()), None, Some(&["python".into()]))
        .expect("load project overlays");
    let custom = set
        .for_language("python")
        .expect("python rules")
        .classify_with_metadata("custom_danger(value)");
    let (_, custom_metadata) = custom.sink.expect("overlay sink");
    // Files within one overlay directory are merged in sorted order; the first matching
    // rule remains first-match-wins, making precedence reproducible across filesystems.
    assert_eq!(custom_metadata.pack_id, "first-pack");
    assert_eq!(custom_metadata.rule_id, "first-rule");

    let built_in_override = set
        .for_language("python")
        .expect("python rules")
        .classify_with_metadata("cursor.execute(value)");
    let (_, project_metadata) = built_in_override.sink.expect("project sink");
    assert_eq!(project_metadata.pack_id, "project-pack");
    assert_eq!(project_metadata.rule_id, "project-rule");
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
