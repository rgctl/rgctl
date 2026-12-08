//! Executable examples of the proof contract, not a production coverage certificate.
use std::collections::{BTreeSet, VecDeque};

#[derive(Default)]
pub struct CandidateGraph {
    pub nodes: BTreeSet<String>,
    pub edges: BTreeSet<(String, String)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Assessment {
    Candidate,
    ExcludedUnderPremises,
    Unknown,
}

impl CandidateGraph {
    pub fn add_edge(&mut self, from: &str, to: &str) {
        self.nodes.insert(from.into());
        self.nodes.insert(to.into());
        self.edges.insert((from.into(), to.into()));
    }

    pub fn reachable(&self, from: &str) -> BTreeSet<String> {
        if !self.nodes.contains(from) {
            return BTreeSet::new();
        }
        let mut seen = BTreeSet::from([from.to_string()]);
        let mut pending = VecDeque::from([from.to_string()]);
        while let Some(node) = pending.pop_front() {
            for (source, target) in &self.edges {
                if source == &node && seen.insert(target.clone()) {
                    pending.push_back(target.clone());
                }
            }
        }
        seen
    }

    /// `complete` stands for independently established S1-S5 for this source.
    /// Fixture success cannot be used to manufacture that premise.
    pub fn assess(&self, from: &str, to: &str, complete: bool) -> Assessment {
        self.assess_roots(&[from], to, complete)
    }

    pub fn assess_roots(&self, roots: &[&str], to: &str, complete: bool) -> Assessment {
        if !self.nodes.contains(to) {
            return Assessment::Unknown;
        }
        let mut known_roots = true;
        for &root in roots {
            if !self.nodes.contains(root) {
                known_roots = false;
            } else if self.reachable(root).contains(to) {
                return Assessment::Candidate;
            }
        }
        if complete && known_roots {
            Assessment::ExcludedUnderPremises
        } else {
            Assessment::Unknown
        }
    }
}

#[test]
fn candidate_paths_compose_and_allow_false_positives() {
    let mut graph = CandidateGraph::default();
    graph.add_edge("X", "Interface.Run");
    graph.add_edge("Interface.Run", "Y");
    graph.add_edge("Interface.Run", "Z");
    assert_eq!(graph.assess("X", "Y", true), Assessment::Candidate);
    // A concrete execution may choose only Y. Z must still be permitted.
    assert_eq!(graph.assess("X", "Z", true), Assessment::Candidate);
    assert_eq!(graph.assess("X", "X", true), Assessment::Candidate);
}

#[test]
fn absent_endpoints_and_unmet_premises_are_unknown() {
    let mut graph = CandidateGraph::default();
    graph.nodes.extend(["X".into(), "Y".into()]);
    assert_eq!(graph.assess("X", "Y", false), Assessment::Unknown);
    assert_eq!(graph.assess("X", "absent", true), Assessment::Unknown);
    assert_eq!(graph.assess("absent", "Y", true), Assessment::Unknown);
    assert_eq!(
        graph.assess("X", "Y", true),
        Assessment::ExcludedUnderPremises
    );
}

#[test]
fn boundary_restricts_activation_steps_before_composition() {
    // Distinct bodies, one activation each in this example.
    let calls = [
        ("X", "dependency"),
        ("dependency", "Y"),
        ("X", "ReturnedTarget"),
    ];
    for include_dependency in [false, true] {
        let mut graph = CandidateGraph::default();
        graph
            .nodes
            .extend(["X".into(), "Y".into(), "ReturnedTarget".into()]);
        if include_dependency {
            graph.nodes.insert("dependency".into());
        }
        for (from, to) in calls {
            if graph.nodes.contains(from) && graph.nodes.contains(to) {
                graph.add_edge(from, to);
            }
        }
        let expected = if include_dependency {
            Assessment::Candidate
        } else {
            Assessment::ExcludedUnderPremises
        };
        assert_eq!(graph.assess("X", "Y", true), expected);
        assert_eq!(
            graph.assess("X", "ReturnedTarget", true),
            Assessment::Candidate
        );
    }
}

#[test]
fn deleting_a_required_step_violates_path_preservation() {
    let mut graph = CandidateGraph::default();
    graph.add_edge("X", "contract");
    graph.add_edge("contract", "Y");
    assert!(graph.reachable("X").contains("Y"));
    graph.edges.remove(&("contract".into(), "Y".into()));
    assert!(!graph.reachable("X").contains("Y"));
    // A transformed graph cannot inherit the old completeness premise.
    assert_eq!(graph.assess("X", "Y", false), Assessment::Unknown);
}
