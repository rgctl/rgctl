use super::*;
use crate::vuln_analyze::{ExploitabilityVerdict, VULN_ANALYZE_SCHEMA_VERSION, VulnAnalyzeResult};
use openvex::{Metadata, OpenVex, Statement, Status};

fn minimal_result(osv_id: &str, exploitability: ExploitabilityVerdict) -> VulnAnalyzeResult {
    VulnAnalyzeResult {
        schema_version: VULN_ANALYZE_SCHEMA_VERSION.into(),
        osv_id: osv_id.to_string(),
        advisory_aliases: vec![],
        deps_verdict: "affected_candidate".into(),
        exploitability,
        phases: vec!["triage".into()],
        package: None,
        bundled_presence: None,
        sink_taint: None,
        openvex: OpenVex {
            metadata: Metadata {
                context: "https://openvex.dev/ns/v0.2.0".into(),
                id: format!("vex:{osv_id}"),
                author: "rgctl".into(),
                role: "document creator".into(),
                timestamp: None,
                version: "1".into(),
                tooling: None,
                supplier: None,
            },
            statements: vec![Statement {
                vulnerability: Some(osv_id.to_string()),
                vuln_description: None,
                timestamp: None,
                products: vec![format!("pkg:maven/com.example/lib@1.0.0")],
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
    }
}

#[test]
fn sarif_exploitable_emits_error_level() {
    let r = minimal_result("CVE-TEST-001", ExploitabilityVerdict::Exploitable);
    let sarif = analyze_result_to_sarif(&r);
    assert_eq!(sarif.version, "2.1.0");
    assert_eq!(sarif.runs[0].results[0].level, "error");
    assert_eq!(sarif.runs[0].results[0].rule_id, "CVE-TEST-001");
}

#[test]
fn sarif_under_investigation_emits_warning() {
    let r = minimal_result("CVE-TEST-002", ExploitabilityVerdict::UnderInvestigation);
    let sarif = analyze_result_to_sarif(&r);
    assert_eq!(sarif.runs[0].results[0].level, "warning");
}

#[test]
fn sarif_not_exploitable_emits_none_level() {
    let r = minimal_result("CVE-TEST-003", ExploitabilityVerdict::NotExploitable);
    let sarif = analyze_result_to_sarif(&r);
    assert_eq!(sarif.runs[0].results[0].level, "none");
}

#[test]
fn sarif_roundtrips_to_valid_json() {
    let r = minimal_result("CVE-TEST-004", ExploitabilityVerdict::Exploitable);
    let sarif = analyze_result_to_sarif(&r);
    let json = serde_json::to_string_pretty(&sarif).unwrap();
    // Must parse back without error.
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["version"].as_str().unwrap(), "2.1.0");
    assert!(v["runs"][0]["results"][0]["ruleId"].as_str().is_some());
}
