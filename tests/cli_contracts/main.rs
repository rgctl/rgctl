//! Consolidated CLI, E2E, and dashboard contract harness (`CARGO_BIN_EXE_rgctl`).

#![allow(dead_code)]

#[path = "../support/dashboard_harness.rs"]
mod dashboard_harness;
mod rgctl_harness;
#[path = "../support/user_guide_harness.rs"]
mod user_guide_harness;

#[path = "cli_output/all_commands_sanity.rs"]
mod all_commands_sanity;
mod cli_output;
#[path = "cli_output/subprocess_golden_path.rs"]
mod subprocess_golden_path;

mod automation;
mod c_include_reference_lifecycle;
mod c_langfeatures;
mod cli_completions;
mod cli_help_ia;
mod cli_symbol_disambiguation;
mod clone_exact_integration;
mod clones_integration;
mod cpp_langfeatures;
mod cross_feature_qe;
mod cross_language_mro_and_di;
mod csharp_langfeatures;
mod dashboard_bundle;
mod dashboard_ecommerce_c;
mod dashboard_ecommerce_cpp;
mod dashboard_ecommerce_csharp;
mod dashboard_ecommerce_go;
mod dashboard_ecommerce_groovy;
mod dashboard_ecommerce_javascript;
mod dashboard_ecommerce_kotlin;
mod dashboard_ecommerce_php;
mod dashboard_ecommerce_puppet;
mod dashboard_ecommerce_python;
mod dashboard_ecommerce_ruby;
mod dashboard_ecommerce_rust;
mod dashboard_ecommerce_typescript;
mod dashboard_gbuilder;
mod dashboard_metasfresh;
mod dead_code;
mod discover_full_serve;
mod docs_guides_cli_fact_check;
mod e2e_feature_contracts;
mod e2e_workflow_equivalence;
mod ecmascript_default_persistence;
mod go_langfeatures;
mod groovy_cfg_analysis;
mod groovy_langfeatures;
mod http_serve;
mod inheritance_edges;
mod install_skill;
mod java_langfeatures;
mod javascript_langfeatures;
mod kotlin_cfg_analysis;
mod kotlin_langfeatures;
mod map_collision_qe;
mod markdown_context_cli;
mod migration_plan_cli;
mod operand_discover;
mod osv_deps_release_smoke;
mod pr_check_integration;
mod profile_stage_accounting;
mod puppet_cfg_analysis;
mod python_langfeatures;
mod review_paths_integration;
mod rgctl_no_daemon;
mod ruby_cfg_analysis;
mod ruby_langfeatures;
mod runtime_correctness_v0428;
mod runtime_reachability_conformance;
mod rust_langfeatures;
mod semantic_query_timing;
mod semantic_search_qe;
mod slicing;
mod taint_rules_release_smoke;
mod threat_model_cli;
mod tier1_callable_identity;
mod tier1_vuln_reachability_correctness;
mod typescript_langfeatures;
mod user_guide_scenarios;
mod vuln_deps_cli;
mod vuln_reachability_release_smoke;
mod vuln_threat_model;
mod with_cfg_cli;
mod with_dashboard_cli;
mod with_harmonic_cli;
mod writeback_patch_integration;
mod writeback_roundtrip_tier1;
