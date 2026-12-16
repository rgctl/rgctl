//! Regression tests for UTF-8-safe signature truncation in `depth.rs`.
//!
//! wdw regression: a C++ lambda whose signature exceeded 120 bytes and contained
//! a CJK character aborted the whole `discover` run because the truncation used a
//! fixed byte index (`&t[..117]`) that landed inside a multi-byte character.

use super::*;

fn find_node<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    if node.kind() == kind {
        return Some(node);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(found) = find_node(child, kind) {
            return Some(found);
        }
    }
    None
}

#[test]
fn char_safe_prefix_never_splits_a_multibyte_char() {
    let mut s = "a".repeat(115);
    s.push('关'); // occupies bytes 115..118
    s.push_str("tail");
    assert!(s.len() > 120);

    let prefix = char_safe_prefix(&s, 117);
    assert_eq!(prefix.len(), 115, "must back off to the previous boundary");
    assert!(s.starts_with(prefix));
    assert!(prefix.chars().all(|c| c == 'a'));
}

#[test]
fn char_safe_prefix_keeps_short_input_and_zero_budget() {
    assert_eq!(char_safe_prefix("short", 117), "short");
    assert_eq!(char_safe_prefix("short", 5), "short");
    assert_eq!(char_safe_prefix("中文", 0), "");
    assert_eq!(char_safe_prefix("中文", 3), "中");
    assert_eq!(char_safe_prefix("中文", 4), "中");
}

#[test]
fn lambda_signature_with_cjk_is_truncated_without_panicking() {
    // Pad the lambda text with ASCII so that byte 117 falls inside `关`.
    let mut prefix = String::from("[](int a, int b) { /* ");
    while prefix.len() < 115 {
        prefix.push(' ');
    }
    let source = format!("auto f = {prefix}关 */ return 0; }};\n");

    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_cpp::LANGUAGE.into())
        .expect("cpp grammar");
    let tree = parser.parse(&source, None).expect("parse");
    let node = find_node(tree.root_node(), "lambda_expression").expect("lambda node");

    let symbol = extract_lambda_expression(
        node,
        source.as_bytes(),
        "probe.cpp",
        ("lambda".to_string(), "lambda".to_string()),
    )
    .expect("lambda symbol");
    let signature = symbol.signature.expect("signature");

    assert!(signature.ends_with('…'), "signature: {signature}");
    assert!(
        !signature.contains('关'),
        "truncation must stop before the multi-byte char: {signature}"
    );
}
