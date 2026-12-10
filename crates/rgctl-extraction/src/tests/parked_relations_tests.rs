use super::*;
use tempfile::tempdir;

#[test]
fn replays_legacy_package_evidence_and_preserves_source_requirement() {
    let dir = tempdir().unwrap();
    let path = dir.path().join(PARKED_RELATIONS_FILE);
    let strings: Vec<String> = ["main", "main.go", "Launch", "pkg.Launch", "pkg"]
        .into_iter()
        .map(Into::into)
        .collect();
    let record = || CompactParkedRecordV2 {
        from_node_id: Uuid::nil(),
        from_qualified_name: 0,
        from_file: 1,
        to_name: 2,
        to_qualified_hint: 3,
        to_type_hint: 4,
        import_module_hint: 4,
        relation_type: RelationType::Calls,
        call_site_line: 7,
        stub_node_id: None,
    };

    let mut file = File::create(&path).unwrap();
    file.write_all(PARKED_RELATIONS_MAGIC).unwrap();
    file.write_all(&2u32.to_le_bytes()).unwrap();
    bincode::serialize_into(
        file,
        &InternedParkedArchiveOwned {
            strings: strings.clone(),
            records: vec![record()],
        },
    )
    .unwrap();
    let mut records = load_parked_relations(&path).unwrap();
    assert_eq!(records[0].binding, DeferredBinding::DefaultPackageCallable);
    // New records use their policy's evidence even when hints look like v2.
    records[0].binding = DeferredBinding::Hints;
    save_parked_relations(&path, &records).unwrap();
    assert_eq!(load_parked_relations(&path).unwrap(), records);

    let mut file = File::create(&path).unwrap();
    file.write_all(PARKED_RELATIONS_MAGIC).unwrap();
    file.write_all(&3u32.to_le_bytes()).unwrap();
    bincode::serialize_into(
        file,
        &InternedParkedArchiveOwned {
            strings,
            records: vec![CompactParkedRecordV3 {
                record: record(),
                requires_source_binding: true,
            }],
        },
    )
    .unwrap();
    assert!(
        load_parked_relations(&path).unwrap()[0]
            .binding
            .requires_source()
    );
}

#[test]
fn parked_relations_roundtrip() {
    let dir = tempdir().unwrap();
    let path = dir.path().join(PARKED_RELATIONS_FILE);
    let records = vec![
        ParkedRelationRecord {
            binding: DeferredBinding::RequiresSource,
            from_node_id: Uuid::new_v4(),
            from_qualified_name: "src.checkout.processOrder".into(),
            from_file: "src/checkout.ts".into(),
            to_name: "UserService.charge".into(),
            to_qualified_hint: Some("UserService.charge".into()),
            to_type_hint: Some("UserService".into()),
            import_module_hint: Some("@acme/billing/user".into()),
            relation_type: RelationType::Calls,
            call_site_line: 12,
            stub_node_id: None,
        },
        ParkedRelationRecord {
            binding: DeferredBinding::Hints,
            from_node_id: Uuid::new_v4(),
            from_qualified_name: "src.checkout.processOrder".into(),
            from_file: "src/checkout.ts".into(),
            to_name: "AuditService.log".into(),
            to_qualified_hint: None,
            to_type_hint: Some("AuditService".into()),
            import_module_hint: Some("@acme/billing/audit".into()),
            relation_type: RelationType::Calls,
            call_site_line: 13,
            stub_node_id: None,
        },
    ];
    save_parked_relations(&path, &records).unwrap();
    let loaded = load_parked_relations(&path).unwrap();
    assert_eq!(loaded, records);
}
