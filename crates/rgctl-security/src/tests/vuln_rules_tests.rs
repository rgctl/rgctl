use super::*;
use crate::sink_taint::{SinkCallSite, SinkFirstTaintResult, SinkPathSummary, SinkResolution};
use crate::vuln_analyze::VULN_ANALYZE_SCHEMA_VERSION;
use openvex::{Metadata, OpenVex, Statement};
use tempfile::tempdir;

#[test]
fn declarative_rule_downgrades_when_feature_flag_absent_and_respects_escape() {
    let dir = tempdir().unwrap();
    let rules_dir = rgctl_graph::paths::artifact_path(dir.path(), VULN_RULES_DIR);
    fs::create_dir_all(&rules_dir).unwrap();
    fs::write(
        rules_dir.join("jackson.yaml"),
        r#"
rules:
  - id: jackson-unwrap-array
    advisories: ["CVE-2022-42004"]
    required_patterns: ["UNWRAP_SINGLE_VALUE_ARRAYS"]
    missing_verdict: not_exploitable
    reason: "Requires UNWRAP_SINGLE_VALUE_ARRAYS on ObjectMapper"
"#,
    )
    .unwrap();

    fs::write(
            dir.path().join("LocalSvc.java"),
            "class LocalSvc {\n  void run(String s) throws Exception {\n    ObjectMapper m = new ObjectMapper();\n    m.readValue(s, Object.class);\n  }\n}\n",
        )
        .unwrap();

    let rules = load_vuln_trigger_rules(dir.path()).unwrap();
    assert_eq!(rules.len(), 1);

    let mut res = VulnAnalyzeResult {
        schema_version: VULN_ANALYZE_SCHEMA_VERSION.into(),
        osv_id: "CVE-2022-42004".into(),
        advisory_aliases: vec![],
        deps_verdict: "affected_candidate".into(),
        exploitability: ExploitabilityVerdict::Exploitable,
        phases: vec!["triage".into()],
        package: None,
        bundled_presence: None,
        sink_taint: Some(SinkFirstTaintResult {
            schema_version: "1".into(),
            sink: "ObjectMapper.readValue".into(),
            source: "external".into(),
            sink_resolution: SinkResolution::Resolved,
            depth: 8,
            cfg_available: true,
            sink_callers: vec!["LocalSvc.run".into()],
            call_sites: vec![SinkCallSite {
                caller: "LocalSvc.run".into(),
                target_method: "ObjectMapper.readValue".into(),
                file: "LocalSvc.java".into(),
                line: 4,
            }],
            caller_chains: vec![],
            all_sites_mitigated: false,
            paths: vec![SinkPathSummary {
                from: "LocalSvc.run (LocalSvc.java:2)".into(),
                to: "ObjectMapper.readValue (LocalSvc.java:4)".into(),
                hops: Some(1),
            }],
            honesty: None,
        }),
        openvex: OpenVex {
            metadata: Metadata {
                context: "https://openvex.dev/ns/v0.2.0".into(),
                id: "vex:CVE-2022-42004".into(),
                author: "rgctl".into(),
                role: "document creator".into(),
                timestamp: None,
                version: "1".into(),
                tooling: None,
                supplier: None,
            },
            statements: vec![Statement {
                vulnerability: Some("CVE-2022-42004".into()),
                vuln_description: None,
                timestamp: None,
                products: vec![
                    "pkg:maven/com.fasterxml.jackson.core/jackson-databind@2.13.4".into(),
                ],
                subcomponents: vec![],
                status: Status::Affected,
                status_notes: None,
                justification: None,
                impact_statement: None,
                action_statement: None,
                action_statement_timestamp: None,
            }],
        },
        notes: None,
    };

    apply_trigger_rules(dir.path(), &rules, &mut res, false);
    assert_eq!(res.exploitability, ExploitabilityVerdict::NotExploitable);
    assert_eq!(res.openvex.statements[0].status, Status::NotAffected);
    assert_eq!(
        res.openvex.statements[0].justification,
        Some(Justification::InlineMitigationsAlreadyExist)
    );
}
