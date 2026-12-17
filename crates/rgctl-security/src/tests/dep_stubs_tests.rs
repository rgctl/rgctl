use super::*;
use std::io::Write;
use tempfile::tempdir;
use uuid::Uuid;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// Construct a valid JVM `.class` binary with a `Code` attribute containing `invokevirtual` (`0xB6`)
/// from `this_class.from_method` → `target_class.target_method`.
fn synthesize_jvm_class_with_invoke(
    this_internal: &str,
    from_method: &str,
    target_internal: &str,
    target_method: &str,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0xCAFE_BABEu32.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // minor
    out.extend_from_slice(&52u16.to_be_bytes()); // major (Java 8)

    // Constant pool entries (1..=9, cp_count = 10):
    // 1: Utf8(this_internal)
    // 2: Class(#1)
    // 3: Utf8("java/lang/Object")
    // 4: Class(#3)
    // 5: Utf8(from_method)
    // 6: Utf8("(Ljava/lang/String;)V")
    // 7: Utf8("Code")
    // 8: Utf8(target_internal)
    // 9: Class(#8)
    // 10: Utf8(target_method)
    // 11: NameAndType(#10, #6)
    // 12: Methodref(#9, #11)
    out.extend_from_slice(&13u16.to_be_bytes());
    let push_utf8 = |buf: &mut Vec<u8>, s: &str| {
        buf.push(1);
        buf.extend_from_slice(&(s.len() as u16).to_be_bytes());
        buf.extend_from_slice(s.as_bytes());
    };
    push_utf8(&mut out, this_internal); // #1
    out.extend_from_slice(&[7, 0, 1]); // #2 Class(#1)
    push_utf8(&mut out, "java/lang/Object"); // #3
    out.extend_from_slice(&[7, 0, 3]); // #4 Class(#3)
    push_utf8(&mut out, from_method); // #5
    push_utf8(&mut out, "(Ljava/lang/String;)V"); // #6
    push_utf8(&mut out, "Code"); // #7
    push_utf8(&mut out, target_internal); // #8
    out.extend_from_slice(&[7, 0, 8]); // #9 Class(#8)
    push_utf8(&mut out, target_method); // #10
    out.extend_from_slice(&[12, 0, 10, 0, 6]); // #11 NameAndType(#10, #6)
    out.extend_from_slice(&[10, 0, 9, 0, 11]); // #12 Methodref(#9, #11)

    out.extend_from_slice(&0x0021u16.to_be_bytes()); // access_flags
    out.extend_from_slice(&2u16.to_be_bytes()); // this_class = #2
    out.extend_from_slice(&4u16.to_be_bytes()); // super_class = #4
    out.extend_from_slice(&0u16.to_be_bytes()); // interfaces_count = 0
    out.extend_from_slice(&0u16.to_be_bytes()); // fields_count = 0
    out.extend_from_slice(&1u16.to_be_bytes()); // methods_count = 1

    // Method: public void <from_method>(String)
    out.extend_from_slice(&0x0001u16.to_be_bytes());
    out.extend_from_slice(&5u16.to_be_bytes()); // name_index = #5
    out.extend_from_slice(&6u16.to_be_bytes()); // descriptor_index = #6
    out.extend_from_slice(&1u16.to_be_bytes()); // attributes_count = 1

    // Code attribute (#7): invokevirtual #12; return
    let bytecode: [u8; 4] = [0xB6, 0x00, 12, 0xB1];
    let mut code_attr = Vec::new();
    code_attr.extend_from_slice(&2u16.to_be_bytes()); // max_stack
    code_attr.extend_from_slice(&2u16.to_be_bytes()); // max_locals
    code_attr.extend_from_slice(&(bytecode.len() as u32).to_be_bytes());
    code_attr.extend_from_slice(&bytecode);
    code_attr.extend_from_slice(&0u16.to_be_bytes()); // exception_table_length
    code_attr.extend_from_slice(&0u16.to_be_bytes()); // attributes_count

    out.extend_from_slice(&7u16.to_be_bytes()); // attribute_name_index = "Code"
    out.extend_from_slice(&(code_attr.len() as u32).to_be_bytes());
    out.extend_from_slice(&code_attr);

    out.extend_from_slice(&0u16.to_be_bytes()); // class attributes_count = 0
    out
}

#[test]
fn shaded_gradle_jar_without_pom_stitches_wrapper_to_jackson_readvalue() {
    let dir = tempdir().unwrap();
    let lib_dir = dir.path().join("lib");
    fs::create_dir_all(&lib_dir).unwrap();
    let jar_path = lib_dir.join("audit-client.jar");
    {
        let f = fs::File::create(&jar_path).unwrap();
        let mut zip = ZipWriter::new(f);
        // Notice: NO META-INF/maven/pom.xml (Gradle / shaded JAR!)
        zip.start_file(
            "com/enterprise/audit/AuditClient.class",
            SimpleFileOptions::default(),
        )
        .unwrap();
        let class_bytes = synthesize_jvm_class_with_invoke(
            "com/enterprise/audit/AuditClient",
            "logEvent",
            "com/fasterxml/jackson/databind/ObjectMapper",
            "readValue",
        );
        zip.write_all(&class_bytes).unwrap();
        zip.finish().unwrap();
    }

    let index = load_or_build_dep_stubs(dir.path(), &[PathBuf::from("lib")], &[]).unwrap();
    assert_eq!(index.stubs.len(), 1);
    assert_eq!(
        index.stubs[0].from_owner,
        "com.enterprise.audit.AuditClient"
    );
    assert_eq!(index.stubs[0].from_method, "logEvent");
    assert_eq!(
        index.stubs[0].to_owner,
        "com.fasterxml.jackson.databind.ObjectMapper"
    );
    assert_eq!(index.stubs[0].to_method, "readValue");

    let parked = vec![ParkedRelationRecord {
        binding: rgctl_plugin_api::DeferredBinding::Hints,
        from_node_id: Uuid::new_v4(),
        from_qualified_name: "OrderController.submit".into(),
        from_file: "src/OrderController.java".into(),
        to_name: "auditClient.logEvent".into(),
        to_qualified_hint: None,
        to_type_hint: Some("AuditClient".into()),
        import_module_hint: Some("com.enterprise.audit.AuditClient".into()),
        relation_type: RelationType::Calls,
        call_site_line: 42,
        stub_node_id: None,
    }];
    let stitched = find_transitive_stub_paths(
        &parked,
        &index,
        &["com.fasterxml.jackson.databind.ObjectMapper.readValue".into()],
        4,
    );
    assert_eq!(stitched.len(), 1);
    assert_eq!(stitched[0].wrapper_target, "AuditClient.logEvent");
    assert_eq!(
        stitched[0].stub_chain,
        vec![
            "com.enterprise.audit.AuditClient.logEvent",
            "com.fasterxml.jackson.databind.ObjectMapper.readValue"
        ]
    );
}
