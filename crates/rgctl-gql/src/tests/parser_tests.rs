//! Parser unit tests.
//!
//! Includes the multi-byte regression cases: the byte-wise cursor used to split
//! UTF-8 characters (string literals, backtick properties, whitespace skipping)
//! and panic on a non-boundary index.

use super::*;

#[test]
fn test_parse_simple_match() {
    let q = parse("MATCH (f:Function) WHERE f.name = 'main' RETURN f").unwrap();
    assert_eq!(q.patterns.len(), 1);
    assert_eq!(q.patterns[0].node.variable, "f");
    assert_eq!(q.patterns[0].node.node_type, Some(NodeType::Function));
    assert_eq!(q.return_clause.variables, vec!["f"]);
}

#[test]
fn test_parse_multi_hop() {
    let q = parse("MATCH (a:Function)-[:CALLS*1..2]->(b:Function) RETURN a,b").unwrap();
    assert_eq!(q.patterns[0].hops.len(), 1);
    let (edge, node) = &q.patterns[0].hops[0];
    assert_eq!(edge.edge_type, EdgeType::Calls);
    assert_eq!(edge.min_hops, 1);
    assert_eq!(edge.max_hops, Some(2));
    assert_eq!(node.variable, "b");
}

#[test]
fn test_parse_limit() {
    let q = parse("MATCH (n:Function) WHERE n.name = 'foo' RETURN n LIMIT 10").unwrap();
    assert_eq!(q.limit, Some(10));
}

#[test]
fn test_parse_backtick_property_name() {
    let q = parse("MATCH (f:Function) WHERE f.`some.dotted.prop` = 'value' RETURN f").unwrap();
    assert_eq!(q.where_clause.as_ref().unwrap().predicates.len(), 1);
    match &q.where_clause.as_ref().unwrap().predicates[0] {
        Predicate::Equals {
            variable,
            property,
            value,
        } => {
            assert_eq!(variable, "f");
            assert_eq!(property, "some.dotted.prop");
            assert_eq!(value, "value");
        }
        other => panic!("unexpected predicate: {other:?}"),
    }
}

#[test]
fn test_parse_non_ascii_string_literal() {
    // Byte-wise cursor advances used to split multi-byte characters and panic.
    let q = parse("MATCH (f:Function) WHERE f.name = '中文名称' RETURN f").unwrap();
    match &q.where_clause.as_ref().unwrap().predicates[0] {
        Predicate::Equals { value, .. } => assert_eq!(value, "中文名称"),
        other => panic!("unexpected predicate: {other:?}"),
    }
}

#[test]
fn test_parse_non_ascii_backtick_property() {
    let q = parse("MATCH (f:Function) WHERE f.`属性.名` = 'v' RETURN f").unwrap();
    match &q.where_clause.as_ref().unwrap().predicates[0] {
        Predicate::Equals { property, .. } => assert_eq!(property, "属性.名"),
        other => panic!("unexpected predicate: {other:?}"),
    }
}

#[test]
fn test_parse_multibyte_whitespace() {
    // U+3000 IDEOGRAPHIC SPACE is 3 bytes wide.
    let q = parse("MATCH\u{3000}(f:Function)\u{3000}RETURN\u{3000}f").unwrap();
    assert_eq!(q.patterns[0].node.variable, "f");
    assert_eq!(q.return_clause.variables, vec!["f"]);
}
