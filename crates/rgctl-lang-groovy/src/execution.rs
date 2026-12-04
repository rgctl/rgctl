//! Groovy GStrings expose executable expressions inside otherwise opaque tokens.
//! The overlay preserves byte widths/newlines and is parsed once per file. It is
//! never used for stored source, declaration hashes, or ordinary-call evidence.
use std::collections::HashMap;
use tree_sitter::Node;

const MAX_DEPTH: usize = 2048;
type Span = (usize, usize);

struct Hole {
    dollar: usize,
    open: usize,
    close: usize,
    lazy: bool,
}
struct Literal {
    start: usize,
    content: usize,
    close: usize,
    end: usize,
    holes: Vec<Hole>,
}
enum Frame {
    String {
        start: usize,
        quote: u8,
        width: usize,
        holes: Vec<Hole>,
    },
    Expression {
        dollar: usize,
        open: usize,
        braces: usize,
        parens: usize,
        brackets: usize,
        lazy: bool,
    },
}

pub(crate) struct Execution<'tree> {
    source: Vec<u8>,
    calls: HashMap<Span, Node<'tree>>,
    bindings: HashMap<Span, Node<'tree>>,
}

impl<'tree> Execution<'tree> {
    pub(crate) fn prepare(root: Node<'tree>, source: &[u8]) -> Option<Self> {
        if !source.windows(2).any(|bytes| bytes == b"${") {
            return None;
        }
        let mut calls = HashMap::new();
        let mut bindings = HashMap::new();
        let mut literals = Vec::new();
        let mut stack = vec![(root, 0usize)];
        while let Some((node, depth)) = stack.pop() {
            if depth > MAX_DEPTH {
                continue;
            }
            let span = (node.start_byte(), node.end_byte());
            if crate::plugin::GROOVY_CALL_KINDS.contains(&node.kind()) {
                calls.insert(span, node);
            } else if node.kind() == "variable_declarator" {
                // Preserve literal initializer semantics for lexical bindings.
                bindings.insert(span, node);
            }
            if node.kind() == "string_literal" && source.get(node.start_byte()) == Some(&b'"') {
                if let Some(mut found) = scan_literal(source, span.0, span.1) {
                    literals.append(&mut found);
                }
                continue;
            }
            let child_start = stack.len();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                stack.push((child, depth + 1));
            }
            stack[child_start..].reverse();
        }
        if literals.is_empty() {
            return None;
        }
        let mut overlay = source.to_vec();
        for literal in literals {
            blank(&mut overlay[literal.start..literal.content]);
            overlay[literal.start] = b'(';
            let mut cursor = literal.content;
            for (index, hole) in literal.holes.iter().enumerate() {
                blank(&mut overlay[cursor..hole.dollar]);
                overlay[hole.dollar] = if index == 0 { b' ' } else { b'+' };
                // A root arrow is the real lazy interpolation closure, not an
                // eager invocation. Its existing braces remain a callable node.
                if !hole.lazy {
                    overlay[hole.open] = b'(';
                    overlay[hole.close] = b')';
                }
                cursor = hole.close + 1;
            }
            blank(&mut overlay[cursor..literal.end]);
            overlay[literal.end - 1] = b')';
            debug_assert!(literal.close <= literal.end);
        }
        Some(Self {
            source: overlay,
            calls,
            bindings,
        })
    }

    pub(crate) fn source(&self) -> &[u8] {
        &self.source
    }

    pub(crate) fn call<'a>(&'a self, node: Node<'a>) -> Node<'a> {
        self.calls
            .get(&(node.start_byte(), node.end_byte()))
            .copied()
            .unwrap_or(node)
    }

    pub(crate) fn binding<'a>(&'a self, node: Node<'a>) -> Node<'a> {
        self.bindings
            .get(&(node.start_byte(), node.end_byte()))
            .copied()
            .unwrap_or(node)
    }
}

fn blank(bytes: &mut [u8]) {
    for byte in bytes {
        if !matches!(*byte, b'\n' | b'\r') {
            *byte = b' ';
        }
    }
}

fn width(source: &[u8], at: usize, quote: u8) -> usize {
    if source
        .get(at..at + 3)
        .is_some_and(|bytes| bytes == [quote; 3])
    {
        3
    } else {
        1
    }
}

/// Scan each byte of a literal once, with bounded explicit string/expression
/// frames. Braces in nested quotes/comments cannot terminate an expression.
fn scan_literal(source: &[u8], start: usize, end: usize) -> Option<Vec<Literal>> {
    let quote = *source.get(start)?;
    let initial_width = width(source, start, quote);
    let mut stack = vec![Frame::String {
        start,
        quote,
        width: initial_width,
        holes: Vec::new(),
    }];
    let mut result = Vec::new();
    let mut at = start + initial_width;
    while at < end && stack.len() <= MAX_DEPTH {
        let byte = source[at];
        match stack.last_mut()? {
            Frame::String { quote, width, .. } => {
                if byte == b'\\' {
                    at += 2;
                    continue;
                }
                if source
                    .get(at..at + *width)
                    .is_some_and(|bytes| bytes.iter().all(|byte| *byte == *quote))
                {
                    let Frame::String {
                        start,
                        width,
                        holes,
                        ..
                    } = stack.pop()?
                    else {
                        return None;
                    };
                    let close = at;
                    at += width;
                    if !holes.is_empty() {
                        result.push(Literal {
                            start,
                            content: start + width,
                            close,
                            end: at,
                            holes,
                        });
                    }
                    if stack.is_empty() {
                        return (at == end).then_some(result);
                    }
                    continue;
                }
                if *quote == b'"' && byte == b'$' && source.get(at + 1) == Some(&b'{') {
                    stack.push(Frame::Expression {
                        dollar: at,
                        open: at + 1,
                        braces: 1,
                        parens: 0,
                        brackets: 0,
                        lazy: false,
                    });
                    at += 2;
                    continue;
                }
            }
            Frame::Expression {
                braces,
                parens,
                brackets,
                lazy,
                ..
            } => {
                if source.get(at..at + 2) == Some(b"//") {
                    at += 2;
                    while at < end && source[at] != b'\n' {
                        at += 1;
                    }
                    continue;
                }
                if source.get(at..at + 2) == Some(b"/*") {
                    at += 2;
                    while at + 1 < end && &source[at..at + 2] != b"*/" {
                        at += 1;
                    }
                    if at + 1 >= end {
                        return None;
                    }
                    at += 2;
                    continue;
                }
                if matches!(byte, b'\'' | b'"') {
                    let width = width(source, at, byte);
                    stack.push(Frame::String {
                        start: at,
                        quote: byte,
                        width,
                        holes: Vec::new(),
                    });
                    at += width;
                    continue;
                }
                // Slashy/dollar-slashy literals require their own lexical proof.
                // Keep an unproven expression opaque, rather than expose text.
                if byte == b'/' {
                    return None;
                }
                match byte {
                    b'{' => *braces += 1,
                    b'}' => {
                        *braces -= 1;
                        if *braces == 0 {
                            let Frame::Expression {
                                dollar, open, lazy, ..
                            } = stack.pop()?
                            else {
                                return None;
                            };
                            let Some(Frame::String { holes, .. }) = stack.last_mut() else {
                                return None;
                            };
                            holes.push(Hole {
                                dollar,
                                open,
                                close: at,
                                lazy,
                            });
                        }
                    }
                    b'(' => *parens += 1,
                    b')' => *parens = parens.saturating_sub(1),
                    b'[' => *brackets += 1,
                    b']' => *brackets = brackets.saturating_sub(1),
                    b'-' if *braces == 1
                        && *parens == 0
                        && *brackets == 0
                        && source.get(at + 1) == Some(&b'>') =>
                    {
                        *lazy = true
                    }
                    _ => {}
                }
            }
        }
        at += 1;
    }
    None
}

/// An arrow at the start of a Groovy closure supplies that closure's parameters,
/// not a second callable. An implicit final separator may add a statement shell.
pub(crate) fn closure_lambda(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() != "closure" {
        return None;
    }
    let mut cursor = node.walk();
    let first = node
        .named_children(&mut cursor)
        .find(|child| !child.is_extra())?;
    let lambda = if first.kind() == "expression_statement" {
        let mut cursor = first.walk();
        let mut children = first
            .named_children(&mut cursor)
            .filter(|child| !child.is_extra());
        let child = children.next()?;
        if children.next().is_some() {
            return None;
        }
        child
    } else {
        first
    };
    (lambda.kind() == "lambda_expression").then_some(lambda)
}

pub(crate) fn closure_body_lambda(node: Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    let closure = if parent.kind() == "expression_statement" {
        parent.parent()
    } else {
        Some(parent)
    };
    closure.and_then(closure_lambda) == Some(node)
}
