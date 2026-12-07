//! Consolidated `metamorphic` integration test binary.

use std::sync::RwLock;

/// Prevents parallel multi-threaded permutation suites from starving wall-clock
/// timed metamorphic budget tests (`tier1_six_law_metamorphic_gate`).
pub(crate) static CPU_ISOLATION: RwLock<()> = RwLock::new(());

mod graph_determinism_qe;
mod metamorphic_correctness_qe;
mod snapshot_diff_invariance;
mod stable_key_invariance_qe;
