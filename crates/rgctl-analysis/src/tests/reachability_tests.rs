use super::*;

struct Language<'a> {
    complete: &'a [Uuid],
    invocations: &'a [(Uuid, Uuid)],
}

impl ReachabilityLanguage for Language<'_> {
    fn can_exclude_target(&self, target: Uuid) -> bool {
        self.complete.contains(&target)
    }

    fn extend_candidates(&mut self, body: Uuid, pending: &mut Vec<Uuid>) -> bool {
        pending.extend(
            self.invocations
                .iter()
                .filter_map(|&(caller, callee)| (caller == body).then_some(callee)),
        );
        self.complete.contains(&body)
    }
}

#[test]
fn combines_indexed_edges_and_borrowed_invocation_evidence() {
    let [root, contract, callback_site, callback, unrelated] = [1, 2, 3, 4, 5].map(Uuid::from_u128);
    let mut graph = ReachabilityIndex {
        bodies: [root, contract, callback_site, callback, unrelated]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    graph.record_edge(root, contract, EdgeType::Calls);
    graph.record_edge(callback_site, contract, EdgeType::Overrides);
    graph.record_edge(callback_site, root, EdgeType::Calls);
    let invocations = [(callback_site, callback)];

    assert_eq!(
        graph.assess(
            &[root],
            callback,
            Language {
                complete: &[],
                invocations: &invocations
            }
        ),
        ReachabilityAssessment::Candidate
    );
    assert_eq!(
        graph.assess(
            &[root],
            unrelated,
            Language {
                complete: &[root, contract, callback_site, callback, unrelated],
                invocations: &invocations
            },
        ),
        ReachabilityAssessment::Excluded
    );
    assert_eq!(
        graph.assess(
            &[root],
            unrelated,
            Language {
                complete: &[root, contract, callback_site, unrelated],
                invocations: &invocations
            },
        ),
        ReachabilityAssessment::Unknown
    );
}
