use super::*;
use crate::cfg::DefVar;
use tree_sitter::Parser;

fn parse_rust(source: &str) -> tree_sitter::Tree {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    parser.parse(source, None).unwrap()
}

fn parse_python(source: &str) -> tree_sitter::Tree {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .unwrap();
    parser.parse(source, None).unwrap()
}

fn parse_go(source: &str) -> tree_sitter::Tree {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_go::LANGUAGE.into())
        .unwrap();
    parser.parse(source, None).unwrap()
}

fn parse_typescript(source: &str) -> tree_sitter::Tree {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
        .unwrap();
    parser.parse(source, None).unwrap()
}

fn find_kind<'a>(node: tree_sitter::Node<'a>, kind: &str) -> Option<tree_sitter::Node<'a>> {
    if node.kind() == kind {
        return Some(node);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(found) = find_kind(child, kind) {
            return Some(found);
        }
    }
    None
}

#[test]
fn deep_call_chain_def_use_does_not_overflow() {
    let depth = 3000;
    let chain = (0..depth).fold(String::from("s()"), |acc, _| format!("{acc}()"));
    let source = format!("int deep() {{ return {chain}; }}");
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_cpp::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(&source, None).unwrap();
    let _ = extract_def_use(tree.root_node(), source.as_bytes());
}

fn defs_has(defs: &[DefVar], name: &str) -> bool {
    defs.iter().any(|d| d.defines_name(name))
}

#[test]
fn test_rust_let_def_use() {
    let source = "fn f(a: i32) { let x = a + 1; x }";
    let tree = parse_rust(source);
    let let_node = find_kind(tree.root_node(), "let_declaration").unwrap();
    let (defs, uses) = extract_def_use(let_node, source.as_bytes());
    assert!(defs_has(&defs, "x"));
    assert!(uses.iter().any(|u| u == "a"));
}

/// Destructuring must bind names. Regression: `object_pattern`, `array_pattern`,
/// `pair_pattern` and `shorthand_property_identifier_pattern` were absent from
/// `collect_pattern_defs`, so a destructured name was never recorded as defined. The
/// consequence was silent under-approximation — no data dependence linked the destructuring
/// line to the lines reading those names, so slices dropped it without saying so.
#[test]
fn test_typescript_object_destructuring_binds_shorthand_names() {
    let source = "const { a, b } = src;";
    let tree = parse_typescript(source);
    let decl = find_kind(tree.root_node(), "lexical_declaration").unwrap();
    let (defs, uses) = extract_def_use(decl, source.as_bytes());
    assert!(defs_has(&defs, "a"), "shorthand `a` should be defined");
    assert!(defs_has(&defs, "b"), "shorthand `b` should be defined");
    assert!(uses.iter().any(|u| u == "src"), "`src` is read");
}

#[test]
fn test_typescript_array_destructuring_binds_names() {
    let source = "const [a, b] = src;";
    let tree = parse_typescript(source);
    let decl = find_kind(tree.root_node(), "lexical_declaration").unwrap();
    let (defs, uses) = extract_def_use(decl, source.as_bytes());
    assert!(defs_has(&defs, "a"), "array element `a` should be defined");
    assert!(defs_has(&defs, "b"), "array element `b` should be defined");
    assert!(uses.iter().any(|u| u == "src"), "`src` is read");
}

/// `{ key: binding }` binds the value. The property name must not become a variable, or the
/// slice would reference a name that does not exist in the source.
#[test]
fn test_typescript_renaming_destructuring_binds_value_not_key() {
    let source = "const { data: members } = src;";
    let tree = parse_typescript(source);
    let decl = find_kind(tree.root_node(), "lexical_declaration").unwrap();
    let (defs, _uses) = extract_def_use(decl, source.as_bytes());
    assert!(
        defs_has(&defs, "members"),
        "the bound value should be defined"
    );
    assert!(
        !defs_has(&defs, "data"),
        "the property key must not be bound as a variable"
    );
}

#[test]
fn test_typescript_nested_destructuring_binds_inner_names() {
    let source = "const { outer: { inner } } = src;";
    let tree = parse_typescript(source);
    let decl = find_kind(tree.root_node(), "lexical_declaration").unwrap();
    let (defs, _) = extract_def_use(decl, source.as_bytes());
    assert!(defs_has(&defs, "inner"), "nested binding should be defined");
    assert!(!defs_has(&defs, "outer"), "`outer` is a key, not a binding");
}

#[test]
fn test_typescript_destructuring_rest_binds_rest() {
    let source = "const { a, ...rest } = src;";
    let tree = parse_typescript(source);
    let decl = find_kind(tree.root_node(), "lexical_declaration").unwrap();
    let (defs, _) = extract_def_use(decl, source.as_bytes());
    assert!(defs_has(&defs, "a"));
    assert!(defs_has(&defs, "rest"), "rest element should be defined");
}

/// A default expression is read, not defined. Descending into it would invert the dependence.
#[test]
fn test_typescript_destructuring_default_binds_left_not_default() {
    let source = "const { a = fallback } = src;";
    let tree = parse_typescript(source);
    let decl = find_kind(tree.root_node(), "lexical_declaration").unwrap();
    let (defs, _) = extract_def_use(decl, source.as_bytes());
    assert!(defs_has(&defs, "a"), "the binding should be defined");
    assert!(
        !defs_has(&defs, "fallback"),
        "the default expression must not be defined"
    );
}

#[test]
fn test_python_assignment_def_use() {
    let source = "def f(a):\n    x = a + 1\n    return x\n";
    let tree = parse_python(source);
    let assign = find_kind(tree.root_node(), "assignment").unwrap();
    let (defs, uses) = extract_def_use(assign, source.as_bytes());
    assert!(defs_has(&defs, "x"));
    assert!(uses.iter().any(|u| u == "a"));
}

#[test]
fn test_identifier_use_only() {
    let source = "fn f() { x + y }";
    let tree = parse_rust(source);
    let root = tree.root_node();
    let uses = extract_used_variables(root, source.as_bytes());
    assert!(uses.contains("x"));
    assert!(uses.contains("y"));
}

#[test]
fn test_go_short_var_and_range_def_use() {
    let source = "package demo\nfunc f(m map[string]int) {\n    x := 1\n    for k, v := range m {\n        use(k, v, x)\n    }\n}\n";
    let tree = parse_go(source);
    let assign = find_kind(tree.root_node(), "short_var_declaration").unwrap();
    let (defs, _uses) = extract_def_use(assign, source.as_bytes());
    assert!(defs_has(&defs, "x"));

    let for_node = find_kind(tree.root_node(), "for_statement").unwrap();
    let (for_defs, for_uses) = extract_def_use(for_node, source.as_bytes());
    assert!(
        defs_has(&for_defs, "k") || defs_has(&for_defs, "v"),
        "for defs: {for_defs:?}"
    );
    assert!(for_uses.iter().any(|u| u == "m"));
}

#[test]
fn test_go_field_assignment_def_use() {
    let source =
        "package demo\nfunc Process(order *OrderDTO) {\n  order.Status = \"PROCESSED\"\n}\n";
    let tree = parse_go(source);
    let assign = find_kind(tree.root_node(), "assignment_statement").expect("assignment");
    let (defs, uses) = extract_def_use(assign, source.as_bytes());
    assert!(
        defs_has(&defs, "order.Status"),
        "defs should include order.Status, got {defs:?}"
    );
    let _ = uses;
}

#[test]
fn test_kotlin_navigation_assignment_def_use() {
    let source = r#"
class OrderProcessor {
  fun process(order: OrderDTO): OrderDTO {
    order.status = "PROCESSED"
    return order
  }
}
"#;
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_kotlin_ng::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let assign = find_kind(tree.root_node(), "assignment").expect("assignment");
    let (defs, _uses) = extract_def_use(assign, source.as_bytes());
    assert!(
        defs_has(&defs, "order.status"),
        "kotlin defs should include order.status, got {defs:?}"
    );
}

#[test]
fn test_java_field_assignment_def_use() {
    let source = "class C { void m(OrderDTO order) { order.status = \"X\"; } }";
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_java::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let assign = find_kind(tree.root_node(), "assignment_expression").expect("assignment");
    let (defs, uses) = extract_def_use(assign, source.as_bytes());
    assert!(
        defs_has(&defs, "order.status"),
        "defs should include order.status, got {defs:?}"
    );
    assert!(
        uses.iter().any(|u| u == "order"),
        "uses should include order, got {uses:?}"
    );
}

#[test]
fn test_java_local_variable_declaration_def_use() {
    let source = "class C { void m(OrderDTO order) { OrderDTO other = order; } }";
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_java::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let decl = find_kind(tree.root_node(), "local_variable_declaration").expect("local decl");
    let (defs, uses) = extract_def_use(decl, source.as_bytes());
    assert!(
        defs_has(&defs, "other"),
        "defs should include other, got {defs:?}"
    );
    assert!(
        uses.iter().any(|u| u == "order"),
        "uses should include order, got {uses:?}"
    );
    assert!(
        !uses.iter().any(|u| u == "other"),
        "declarator name must not be a use, got {uses:?}"
    );
}

#[test]
fn test_java_resource_type_pattern_and_update_def_use() {
    let source = r#"
class C {
  void m(Object o) {
    try (java.io.StringReader r = new java.io.StringReader("")) {
      if (o instanceof String s) { System.out.println(s); }
      int i = 0;
      i++;
    } catch (Exception ex) {}
  }
}
"#;
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_java::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let resource = find_kind(tree.root_node(), "resource").expect("resource");
    let (defs, _) = extract_def_use(resource, source.as_bytes());
    assert!(
        defs_has(&defs, "r"),
        "resource should define r, got {defs:?}"
    );

    let inst = find_kind(tree.root_node(), "instanceof_expression").expect("instanceof_expression");
    let (defs, _) = extract_def_use(inst, source.as_bytes());
    assert!(
        defs_has(&defs, "s"),
        "instanceof should define pattern binding s, got {defs:?}"
    );

    let upd = find_kind(tree.root_node(), "update_expression").expect("update");
    let (defs, uses) = extract_def_use(upd, source.as_bytes());
    assert!(defs_has(&defs, "i"), "i++ should define i, got {defs:?}");
    assert!(
        uses.iter().any(|u| u == "i"),
        "i++ should use i, got {uses:?}"
    );
}

#[test]
fn test_csharp_local_declaration_extracts_initializer_uses() {
    let source = r#"
class C {
  int M(int aliasVal) {
    var finalOut = aliasVal * 2;
    return finalOut;
  }
}
"#;
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_c_sharp::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let decl = find_kind(tree.root_node(), "local_declaration_statement")
        .expect("local_declaration_statement");
    let (defs, uses) = extract_def_use(decl, source.as_bytes());
    assert!(
        defs_has(&defs, "finalOut"),
        "var declaration should define finalOut, got {defs:?}"
    );
    assert!(
        uses.iter().any(|u| u == "aliasVal"),
        "var declaration initializer should use aliasVal, got {uses:?}"
    );
    assert!(
        !uses.iter().any(|u| u == "finalOut"),
        "declarator name must not be a use, got {uses:?}"
    );
}

#[test]
fn test_kotlin_property_declaration_def_use() {
    let source = r#"
class C {
  fun m(seed: Int): Int {
    val aliasVal = seed + 1
    return aliasVal
  }
}
"#;
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_kotlin_ng::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let prop = find_kind(tree.root_node(), "property_declaration").expect("property");
    let (defs, uses) = extract_def_use(prop, source.as_bytes());
    assert!(
        defs_has(&defs, "aliasVal"),
        "val declaration should define aliasVal, got {defs:?}"
    );
    assert!(
        uses.iter().any(|u| u == "seed"),
        "val initializer should use seed, got {uses:?}"
    );
}

#[test]
fn test_puppet_variable_assignment_def_use() {
    let source = "$alias_val = $seed + 1\n";
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_puppet::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let assign = find_kind(tree.root_node(), "assignment").expect("assignment");
    let (defs, uses) = extract_def_use(assign, source.as_bytes());
    assert!(
        defs_has(&defs, "alias_val"),
        "puppet assignment should define alias_val, got {defs:?}"
    );
    assert!(
        uses.iter().any(|u| u == "seed"),
        "puppet assignment RHS should use seed, got {uses:?}"
    );
}

#[test]
fn test_dart_local_variable_declaration_def_use() {
    let source = "int f(int seedInput) { final stepVal = seedInput + 10; return stepVal; }\n";
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_dart::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let decl = find_kind(tree.root_node(), "local_variable_declaration").expect("dart local_var");
    let (defs, uses) = extract_def_use(decl, source.as_bytes());
    assert!(
        defs_has(&defs, "stepVal"),
        "dart final decl should define stepVal, got {defs:?}"
    );
    assert!(
        uses.iter().any(|u| u == "seedInput"),
        "dart final decl should use seedInput, got {uses:?}"
    );
}

#[test]
fn test_lua_variable_declaration_def_use() {
    let source =
        "function f(seed_input)\n  local step_val = seed_input + 10\n  return step_val\nend\n";
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_lua::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let decl = find_kind(tree.root_node(), "variable_declaration").expect("lua var_decl");
    let (defs, uses) = extract_def_use(decl, source.as_bytes());
    assert!(
        defs_has(&defs, "step_val"),
        "lua local decl should define step_val, got {defs:?}"
    );
    assert!(
        !defs_has(&defs, "seed_input"),
        "lua RHS seed_input must not be marked defined, got {defs:?}"
    );
    assert!(
        uses.iter().any(|u| u == "seed_input"),
        "lua local decl should use seed_input, got {uses:?}"
    );
}

#[test]
fn test_bash_declaration_and_read_def_use() {
    let source =
        "f() {\n  local step_val=$((seed_input + 10))\n  read -r raw_cmd\n  eval \"$raw_cmd\"\n}\n";
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let decl = find_kind(tree.root_node(), "declaration_command").expect("bash decl");
    let (defs, uses) = extract_def_use(decl, source.as_bytes());
    assert!(
        defs_has(&defs, "step_val") && !defs_has(&defs, "local"),
        "bash local decl should define only step_val, got {defs:?}"
    );
    assert!(
        uses.iter().any(|u| u == "seed_input"),
        "bash arithmetic expansion should use seed_input, got {uses:?}"
    );

    let read_cmd = find_kind(tree.root_node(), "command").expect("bash read command");
    let (rdefs, _) = extract_def_use(read_cmd, source.as_bytes());
    assert!(
        defs_has(&rdefs, "raw_cmd"),
        "bash read -r raw_cmd should define raw_cmd, got {rdefs:?}"
    );
}
