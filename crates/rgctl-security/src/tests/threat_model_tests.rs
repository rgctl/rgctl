use super::*;

#[test]
fn auth_and_validation_controls_match_whole_tokens_only() {
    for yes in [
        "PreAuthorize",
        "org.springframework.security.access.prepost.PreAuthorize",
        "RolesAllowed",
        "Secured",
        "get_current_user",
        "login_required",
        "jwt.verify",
        "require_auth",
        "AuthGuard",
        "HTTPBearer",
        "hasRole",
        "OAuth2Client",
    ] {
        assert!(is_auth_control_name(yes), "{yes} should be an auth control");
    }
    for no in [
        "get_author",
        "safeguard_value",
        "authority_level",
        "AuthorService.find",
    ] {
        assert!(
            !is_auth_control_name(no),
            "{no} must not be an auth control"
        );
    }
    for yes in [
        "validate_input",
        "Valid",
        "RateLimiter",
        "rate_limit",
        "throttle",
        "sanitize",
    ] {
        assert!(
            is_validation_or_ratelimit_name(yes),
            "{yes} should be validation"
        );
    }
    for no in [
        "invalidate_cache",
        "get_schema_version",
        "InvalidRequestError",
    ] {
        assert!(
            !is_validation_or_ratelimit_name(no),
            "{no} must not be a validation control"
        );
    }
}

#[test]
fn identifier_tokens_split_camel_acronyms_and_separators() {
    assert_eq!(identifier_tokens("HTTPBearer"), ["http", "bearer"]);
    assert_eq!(
        identifier_tokens("get_current_user"),
        ["get", "current", "user"]
    );
    assert_eq!(
        identifier_tokens("a::B::preAuthorize"),
        ["a", "b", "pre", "authorize"]
    );
    assert_eq!(identifier_tokens("OAuth2Client"), ["o", "auth2", "client"]);
}

#[test]
fn fallback_sink_heuristics_require_qualified_receivers() {
    let rules = TaintRuleSet::default();
    // Unqualified generic method names are not sinks.
    assert_eq!(classify_callee_sink(&rules, "", "std::thread::spawn"), None);
    assert_eq!(classify_callee_sink(&rules, "", "Executor::execute"), None);
    assert_eq!(classify_callee_sink(&rules, "", "pattern.exec"), None);
    assert_eq!(classify_callee_sink(&rules, "", "catalog.info"), None);
    // Qualified ones still are.
    assert_eq!(
        classify_callee_sink(&rules, "", "cursor.execute"),
        Some(TaintSink::SqlQuery)
    );
    assert_eq!(
        classify_callee_sink(&rules, "", "std::process::Command::new"),
        Some(TaintSink::ShellCommand)
    );
    assert_eq!(
        classify_callee_sink(&rules, "", "exec"),
        Some(TaintSink::CodeEval)
    );
    assert_eq!(
        classify_callee_sink(&rules, "", "logger.info"),
        Some(TaintSink::LogOutput)
    );
}

#[test]
fn qualified_owner_handles_rust_paths_and_dotted_names() {
    assert_eq!(qualified_owner("a::B::f"), Some("a::B"));
    assert_eq!(
        qualified_owner("com.acme.OrderController.create"),
        Some("com.acme.OrderController")
    );
    assert_eq!(qualified_owner("main"), None);
    assert_eq!(qualified_owner_short_name("a::B"), "B");
    assert_eq!(
        qualified_owner_short_name("com.acme.OrderController"),
        "OrderController"
    );
}

#[test]
fn config_asset_classification_distinguishes_secrets_endpoints_and_runtime_flags() {
    assert_eq!(
        classify_config_asset("STRIPE_SECRET_KEY"),
        AssetKind::SecretOrCredentialConfig
    );
    assert_eq!(
        classify_config_asset("JWT_SIGNING_TOKEN"),
        AssetKind::SecretOrCredentialConfig
    );
    assert_eq!(
        classify_config_asset("DATABASE_URL"),
        AssetKind::ConnectionOrEndpointConfig
    );
    assert_eq!(
        classify_config_asset("REDIS_HOST"),
        AssetKind::ConnectionOrEndpointConfig
    );
    assert_eq!(
        classify_config_asset("FEATURE_CHECKOUT_V2"),
        AssetKind::RuntimeConfig
    );
    // Whole-token matching: substring collisions (`IM`+`PORT`, `SEC`+`URI`+`TY`, `G`+`HOST`)
    // and non-credential token counts (`max_tokens`, `token_len`) stay RuntimeConfig.
    for runtime_only in [
        "languages.typescript.import_kinds",
        "handlers.import_spec_list",
        "CONFIG_SECURITY_SELINUX",
        "GHOST_WORKER_COUNT",
        "llm.max_tokens",
        "ast.token_len",
    ] {
        assert_eq!(
            classify_config_asset(runtime_only),
            AssetKind::RuntimeConfig,
            "{runtime_only} must not match substring secret/endpoint tokens"
        );
    }
    assert_eq!(
        classify_config_asset("spring.datasource.password"),
        AssetKind::SecretOrCredentialConfig
    );
    assert_eq!(
        classify_config_asset("spring.datasource.url"),
        AssetKind::ConnectionOrEndpointConfig
    );
}

#[test]
fn sanitizer_classifier_excludes_numeric_casts_and_domain_quote_methods() {
    let rules = TaintRuleSet::bundled().expect("bundled taint rules");
    assert!(!classify_callee_sanitizer(&rules, "python", "int"));
    assert!(!classify_callee_sanitizer(&rules, "python", "float"));
    assert!(!classify_callee_sanitizer(
        &rules,
        "java",
        "PricingService.quote"
    ));
    assert!(!classify_callee_sanitizer(
        &rules,
        "python",
        "invalidate_cache"
    ));
    assert!(classify_callee_sanitizer(&rules, "python", "shlex.quote"));
    assert!(classify_callee_sanitizer(&rules, "python", "html.escape"));
    assert!(classify_callee_sanitizer(
        &rules,
        "python",
        "sanitize_input"
    ));
}

#[test]
fn mermaid_and_markdown_renderers_escape_special_labels_cleanly() {
    let mut evidence_index = BTreeMap::new();
    evidence_index.insert(
        "EP-001".to_string(),
        EvidenceRecord {
            id: "EP-001".into(),
            provenance: EvidenceProvenance::GraphFact,
            kind: "entry_point".into(),
            symbol_or_target: "api.exec_cmd".into(),
            file: Some("app.py".into()),
            line: Some(12),
            summary: "POST /exec".into(),
        },
    );
    evidence_index.insert(
        "SNK-001".to_string(),
        EvidenceRecord {
            id: "SNK-001".into(),
            provenance: EvidenceProvenance::CpgTaint,
            kind: "sink:shell_command".into(),
            symbol_or_target: "subprocess.run".into(),
            file: Some("app.py".into()),
            line: Some(15),
            summary: "subprocess.run".into(),
        },
    );
    let report = ThreatModelReport {
        schema_version: THREAT_MODEL_SCHEMA_VERSION,
        command: "vuln threat-model".into(),
        summary: ThreatModelSummary {
            entry_points: 1,
            sinks: 1,
            data_flows: 1,
            threat_candidates: 1,
            ..Default::default()
        },
        entry_points: vec![EntryPointEvidence {
            id: "EP-001".into(),
            kind: EntryPointKind::HttpRoute,
            name: "POST /exec/<id> \"raw\"".into(),
            handler_symbol: "api.exec_cmd".into(),
            http_method: Some("POST".into()),
            route_path: Some("/exec/<id>".into()),
            file: "app.py".into(),
            line: 12,
            community: None,
            observed_auth_controls: vec![],
            observed_validation_controls: vec![],
            provenance: EvidenceProvenance::GraphFact,
        }],
        assets: vec![],
        sinks: vec![SinkEvidence {
            id: "SNK-001".into(),
            sink_category: "shell_command".into(),
            callee: "subprocess.run".into(),
            caller: "api.exec_cmd".into(),
            file: "app.py".into(),
            line: 15,
            is_external_call: true,
            community: None,
            pdg_taint: PdgSinkStatus::ProvenUnsanitizedFlow { source_line: 13 },
            provenance: EvidenceProvenance::CpgTaint,
        }],
        trust_boundaries: vec![],
        data_flows: vec![ThreatDataFlow {
            id: "DF-001".into(),
            entry_point_id: "EP-001".into(),
            sink_id: "SNK-001".into(),
            sink_category: "shell_command".into(),
            call_path: vec!["api.exec_cmd".into()],
            hops: 0,
            crossed_communities: vec![],
            has_observed_auth: false,
            has_observed_sanitizer: false,
            has_observed_audit_log: false,
            pdg_taint: PdgSinkStatus::ProvenUnsanitizedFlow { source_line: 13 },
            provenance: EvidenceProvenance::CpgTaint,
        }],
        reachable_vulnerabilities: vec![],
        threat_candidates: vec![ThreatCandidate {
            id: "THR-001".into(),
            stride: StrideCategory::Tampering,
            title: "Command injection candidate".into(),
            description: "Unsanitized route to subprocess.run".into(),
            affected_component: "api.exec_cmd".into(),
            provenance: EvidenceProvenance::GraphRule,
            review_status: ReviewStatus::NeedsReview,
            confidence: ConfidenceLevel::High,
            evidence_refs: vec!["EP-001".into(), "SNK-001".into()],
            assumptions: vec!["Input reaches subprocess command string.".into()],
            suggested_mitigations: vec!["Pass fixed argument list.".into()],
        }],
        attack_paths: vec![],
        evidence_index,
        limitations_and_gaps: vec![],
    };

    let mermaid = render_threat_model_mermaid(&report);
    assert!(mermaid.starts_with("flowchart LR\n"));
    assert!(mermaid.contains("EP_001[\"EP-001: POST /exec/(id) 'raw'\"]"));
    assert!(mermaid.contains("EP_001 -->|\"0 hop(s)\"| SNK_001"));

    let md = render_threat_model_markdown(&report);
    assert!(md.contains("Epistemic Boundary"));
    assert!(md.contains("`THR-001` [T]"));
    assert!(md.contains("`EP-001`, `SNK-001`"));
}

fn empty_attack_report() -> ThreatModelReport {
    ThreatModelReport {
        schema_version: THREAT_MODEL_SCHEMA_VERSION,
        command: "vuln threat-model".into(),
        summary: ThreatModelSummary::default(),
        entry_points: vec![],
        assets: vec![],
        sinks: vec![],
        trust_boundaries: vec![],
        data_flows: vec![],
        reachable_vulnerabilities: vec![],
        threat_candidates: vec![],
        attack_paths: vec![],
        evidence_index: BTreeMap::new(),
        limitations_and_gaps: vec![],
    }
}

#[test]
fn attack_goal_resolution_rejects_empty_unknown_and_ambiguous_goals() {
    let sinks = vec![
        SinkEvidence {
            id: "SNK-001".into(),
            sink_category: "shell_command".into(),
            callee: "subprocess.run".into(),
            caller: "first".into(),
            file: "app.py".into(),
            line: 1,
            is_external_call: true,
            community: None,
            pdg_taint: PdgSinkStatus::NotEvaluated,
            provenance: EvidenceProvenance::GraphFact,
        },
        SinkEvidence {
            id: "SNK-002".into(),
            sink_category: "shell_command".into(),
            callee: "subprocess.run".into(),
            caller: "second".into(),
            file: "app.py".into(),
            line: 2,
            is_external_call: true,
            community: None,
            pdg_taint: PdgSinkStatus::NotEvaluated,
            provenance: EvidenceProvenance::GraphFact,
        },
    ];

    assert!(matches!(
        resolve_attack_goal("", &sinks, &[], &[]),
        Err(rgctl_error::Error::InvalidQuery(_))
    ));
    assert!(matches!(
        resolve_attack_goal("missing-goal", &sinks, &[], &[]),
        Err(rgctl_error::Error::NotFound(_))
    ));
    let ambiguous = match resolve_attack_goal("subprocess.run", &sinks, &[], &[]) {
        Err(error) => error,
        Ok(_) => panic!("duplicate sink callee should be ambiguous"),
    };
    assert!(
        ambiguous.to_string().contains("ambiguous"),
        "unexpected ambiguity error: {ambiguous}"
    );
}

#[test]
fn attack_goal_resolution_accepts_osv_primary_ids_and_aliases() {
    let vulnerabilities = vec![ReachableVulnEvidence {
        id: "OSV-001".into(),
        osv_id: "GHSA-example".into(),
        advisory_aliases: vec!["CVE-2026-0001".into()],
        purl: None,
        exploitability: ExploitabilityVerdict::Exploitable,
        call_sites: vec![],
        reaching_entry_points: vec![],
        provenance: EvidenceProvenance::OsvReachability,
    }];

    for requested in ["OSV-001", "GHSA-example", "cve-2026-0001"] {
        let resolved = resolve_attack_goal(requested, &[], &[], &vulnerabilities)
            .expect("OSV id or alias should resolve");
        match resolved {
            ResolvedAttackGoal::Cve {
                evidence_id,
                requested: preserved,
            } => {
                assert_eq!(evidence_id, "OSV-001");
                assert_eq!(preserved, requested);
            }
            _ => panic!("expected CVE goal for {requested}"),
        }
    }
}

#[test]
fn attack_path_report_serializes_and_renders_markdown_table() {
    let mut report = empty_attack_report();
    report.attack_paths.push(AttackPath {
        id: "ATK-001".into(),
        entry_point_id: "EP-001".into(),
        goal_id: "SNK-001".into(),
        goal_kind: AttackGoalKind::Sink,
        goal: "subprocess.run | shell".into(),
        call_path: vec!["api.start".into(), "worker.run".into()],
        hops: 1,
        evidence_refs: vec!["EP-001".into(), "SNK-001".into()],
        assumptions: vec!["Review runtime controls.".into()],
        provenance: EvidenceProvenance::GraphFact,
    });
    report.limitations_and_gaps.push(LimitationNote {
        code: "ATTACK_TREE_FRONTIER_LIMITED".into(),
        category: "attack_tree_completeness".into(),
        detail: "The bounded frontier omitted deeper branches.".into(),
    });

    let json = serde_json::to_value(&report).expect("serialize attack report");
    assert_eq!(json["attack_paths"][0]["id"], "ATK-001");
    assert_eq!(json["attack_paths"][0]["goal_kind"], "sink");
    assert_eq!(
        json["limitations_and_gaps"][0]["code"],
        "ATTACK_TREE_FRONTIER_LIMITED"
    );
    let round_trip: ThreatModelReport =
        serde_json::from_value(json).expect("deserialize attack report");
    assert_eq!(round_trip, report);

    let mermaid = render_attack_tree_mermaid(&report);
    assert!(mermaid.starts_with("flowchart TD\n"));
    assert!(mermaid.contains("GOAL_SNK_001"));
    assert!(mermaid.contains("ATK_001_1"));

    let markdown = render_threat_model_markdown(&report);
    assert!(markdown.contains("## 5. Attack-Tree Goal Cone"));
    assert!(markdown.contains(
        "| ID | Entry Point | Goal | Goal ID | Kind | Call Path | Hops | Evidence Refs | Assumptions | Provenance |"
    ));
    assert!(markdown.contains("subprocess.run \\| shell"));
    assert!(markdown.contains("Review runtime controls."));
    assert!(markdown.contains("`ATTACK_TREE_FRONTIER_LIMITED`"));
}

#[test]
fn attack_tree_mermaid_reports_omitted_branches_after_cap() {
    let mut report = empty_attack_report();
    report.attack_paths = (1..=65)
        .map(|index| AttackPath {
            id: format!("ATK-{index:03}"),
            entry_point_id: format!("EP-{index:03}"),
            goal_id: "AST-001".into(),
            goal_kind: AttackGoalKind::Asset,
            goal: "DATABASE_URL".into(),
            call_path: vec![format!("handler_{index}")],
            hops: 0,
            evidence_refs: vec![format!("EP-{index:03}"), "AST-001".into()],
            assumptions: vec!["Verify runtime access.".into()],
            provenance: EvidenceProvenance::GraphFact,
        })
        .collect();

    let mermaid = render_attack_tree_mermaid(&report);
    assert!(mermaid.contains("Omitted attack branch(es): 1"));
    assert!(mermaid.contains("ATK_001_EP"));
    assert!(mermaid.contains("ATK_064_EP"));
    assert!(!mermaid.contains("ATK_065_EP"));
}
