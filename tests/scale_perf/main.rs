//! Consolidated scale, cold-profile, and performance gate harness.

#![allow(dead_code)]

#[path = "../support/dashboard_harness.rs"]
mod dashboard_harness;

mod blast_radius_perf;
mod centrality_approx_scale;
mod cold_profile_gates;
mod columnar_zero_cold_touch_gate;
mod discover_perf_baselines;
mod scale_perf_ci_gate;
