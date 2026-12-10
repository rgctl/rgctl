//! Consolidated `algorithms` integration test binary.

mod analysis_config_integration;
mod analysis_e2e;
mod analysis_perf;
mod blast_radius;
mod blast_radius_depth;
mod centrality_audit;
mod community_audit;
mod dominance;
mod gql_integration;
mod gql_optimizer;
mod graph_projections;
mod graph_render;
mod graph_schema;
mod graphml_export;
mod graphviz_export;
mod incremental_performance_integration;
mod interprocedural;
mod mermaid_export;
mod parallel_query_integration;
mod pdg_control_dependence;
mod rebuild_macro_index;
mod semantic_audit;
mod semantic_boundary;
mod taint_analysis;
mod taint_security;
mod type_inference;
