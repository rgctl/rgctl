use super::*;

#[test]
fn interface_supplies_follow_the_parameter_position_across_contracts() {
    let [method, first, second, unused, direct, inherited, wrong_slot] =
        [1, 2, 3, 4, 5, 6, 7].map(Uuid::from_u128);
    let mut index = GoReachability::default().with_complete_callers();
    index
        .implemented_contracts
        .insert(method, vec![first, unused]);
    index.implemented_contracts.insert(first, vec![second]);
    for (body, slot, callback) in [
        (method, 1, direct),
        (second, 1, inherited),
        (second, 0, wrong_slot),
    ] {
        index.supplies.insert(
            Origin::Formal(body, slot),
            [Origin::Body(callback)].into_iter().collect(),
        );
    }

    let mut targets = Set::default();
    let opaque = index
        .resolve(&[Origin::Formal(method, 1)], &mut targets)
        .opaque;
    assert!(!opaque, "an unused contract introduces no unknown argument");
    assert_eq!(targets, [direct, inherited].into_iter().collect());

    index
        .supplies
        .get_mut(&Origin::Formal(second, 1))
        .unwrap()
        .insert(Origin::Opaque);
    assert!(
        index
            .resolve(&[Origin::Formal(method, 1)], &mut targets)
            .opaque
    );
}
