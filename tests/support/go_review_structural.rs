fn fixture(case: &str) -> tempfile::TempDir {
    copy_fixture(&format!("review_structural/{case}"))
}

macro_rules! structure {
    ($($test:ident => ($case:literal, $owner:literal, $body:literal)),* $(,)?) => {$(
        #[test]
        fn $test() {
            let repo = fixture($case);
            contract(&discover(repo.path()), $owner, "I", $body, "I.M");
        }
    )*};
}

structure! {
    alias_array_constant => ("alias-array-sum", "W", "W.M"),
    grouped_struct_fields => ("structgroup", "W", "W.M"),
    equivalent_struct_tags => ("structtag", "W", "W.M"),
    embedded_anonymous_interface => ("ifaceembed", "W", "W.M"),
    instantiated_alias => ("generic_alias", "W", "W.M"),
    instantiated_interface => ("generic_iface", "W", "W.M"),
    channel_of_type_parameter => ("generic_chan", "W", "W.M"),
    function_of_type_parameter => ("generic_mixed", "W", "W.M"),
    shadowed_local_receiver => ("localshadow", "main.main.W", "A.M"),
    alias_receiver_owner => ("alias_receiver", "W", "Alias.M"),
}

#[test]
fn qualified_alias() {
    let repo = fixture("importalias");
    let view = discover(repo.path());
    contract(&view, "W", "I", "W.M", "I.M");
    assert!(!view.implementation_check("Foreign", "Distinct").represented);
    let foreign = view.endpoint("Foreign.Different", true).unwrap();
    let local = view.endpoint("Distinct.Different", true).unwrap();
    assert!(!view.edges.contains(&(foreign, local, EdgeType::Overrides)));
}

#[test]
fn mutually_exclusive_embedding_paths() {
    let repo = fixture("build-diamond");
    let view = discover(repo.path());
    assert!(view.implementation_check("W", "I").represented);
    for (body, required) in [
        ("Leaf.M", "I.M"),
        ("A.N", "I.N"),
        ("B.N", "I.N"),
        ("A.P", "I.P"),
        ("Deep.P", "I.P"),
    ] {
        let method = view.endpoint(body, true).unwrap();
        let declaration = view.endpoint(required, true).unwrap();
        assert!(
            view.edges
                .contains(&(method, declaration, EdgeType::Overrides)),
            "{body} overrides {required}"
        );
        path(&view, required, body);
    }
}

fn path(view: &View, from: &str, to: &str) {
    let source = view.endpoint(from, true).unwrap();
    let target = view.endpoint(to, true).unwrap();
    assert_eq!(
        view.combined.as_ref().unwrap().assess(&[source], target),
        Candidate,
        "{from} to {to}"
    );
}

#[test]
fn unnamed_composite_supplies_promoted_bodies() {
    let repo = fixture("anon-pair");
    let view = discover(repo.path());
    path(&view, "I.M", "A.M");
    path(&view, "Invoke", "A.M");
}

#[test]
fn named_methodless_contracts_include_concrete_types() {
    for case in ["empty", "empty-embedding"] {
        let repo = fixture(case);
        let view = discover(repo.path());
        assert!(view.implementation_check("W", "I").represented, "{case}");
    }
}

#[test]
fn nested_conditional_aliases_preserve_each_method() {
    let repo = fixture("build-nested");
    let view = discover(repo.path());
    let contract = view.endpoint("I.M", true).unwrap();
    let methods: Vec<_> = view
        .nodes
        .values()
        .filter(|n| n.qualified_name.as_deref() == Some("W.M"))
        .collect();
    assert_eq!(methods.len(), 2);
    for method in methods {
        assert!(
            view.edges
                .contains(&(method.id, contract, EdgeType::Overrides))
        );
        assert_eq!(
            view.combined
                .as_ref()
                .unwrap()
                .assess(&[contract], method.id),
            Candidate
        );
    }
}

#[test]
fn included_interface_invocations_survive_omitted_type_evidence() {
    for (case, target) in [
        ("boundary-emb-owner", "A.M"),
        ("boundary-alias-identity", "W.M"),
    ] {
        let repo = fixture(case);
        let dir = tempfile::tempdir().unwrap();
        fs::copy(repo.path().join("main.go"), dir.path().join("main.go")).unwrap();
        let view = discover(dir.path());
        path(&view, "I.M", target);
        path(&view, "Invoke", target);
        if case == "boundary-emb-owner" {
            path(&view, "I.N", "B.N");
            path(&view, "Invoke", "B.N");
        }
    }
}
