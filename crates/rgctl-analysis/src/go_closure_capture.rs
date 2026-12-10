//! Source-proven capture reads for local Go closure calls in PDG inspection.

use super::{AST_WALK_MAX_DEPTH, CfgBuilder, go_identifier, go_unparenthesize};
use crate::cfg::{Statement, StatementKind};
use rgctl_error::Result;
use smallvec::SmallVec;
use std::collections::BTreeSet;
use tree_sitter::Node;

impl CfgBuilder<'_> {
    pub(super) fn add_go_capture_reads(&mut self, returned: Node<'_>, source: &[u8]) -> Result<()> {
        let Some((body_return, callee)) = local_closure_return(returned, source) else {
            return Ok(());
        };
        let mut used_vars = BTreeSet::new();
        let Some(expression) = return_value(body_return) else {
            return Ok(());
        };
        if !visit_scalar_reads(expression, |name| {
            // The new callable binding is outside the scope of its own RHS.
            if let Ok(name) = name.utf8_text(source)
                && name != callee
                && let Some(binding) = self.go_scoped_address(name)
            {
                used_vars.insert(binding);
            }
        }) || used_vars.is_empty()
        {
            return Ok(());
        }
        // The source endpoint is inside the closure, but the reads execute at
        // the call. Ordinary reaching definitions select the caller's value.
        self.add_statement_to_current(Statement {
            kind: StatementKind::Expression,
            line: body_return.start_position().row + 1,
            text: body_return.utf8_text(source)?.trim().to_owned(),
            defined_vars: SmallVec::new(),
            used_vars: used_vars.into_iter().collect(),
        });
        Ok(())
    }
}

fn only_child(node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = node.walk();
    let mut children = node.named_children(&mut cursor).filter(|n| !n.is_extra());
    let child = children.next()?;
    children.next().is_none().then_some(child)
}

fn return_value(node: Node<'_>) -> Option<Node<'_>> {
    let expressions = only_child(node).filter(|n| n.kind() == "expression_list")?;
    only_child(expressions).and_then(go_unparenthesize)
}

/// Follow a zero-argument tail call to a fresh local in the same statement list.
/// Intervening scalar assignments can update captures without changing the callee
/// or running code before the closure reads them.
fn local_closure_return<'tree, 'src>(
    returned: Node<'tree>,
    source: &'src [u8],
) -> Option<(Node<'tree>, &'src str)> {
    let body = returned
        .parent()
        .filter(|n| n.kind() == "statement_list")?
        .parent()?;
    if !matches!(
        body.parent()?.kind(),
        "function_declaration" | "method_declaration"
    ) {
        return None;
    }
    let call = return_value(returned).filter(|n| n.kind() == "call_expression")?;
    let arguments = call.child_by_field_name("arguments")?;
    if !empty(arguments) {
        return None;
    }
    let callee = go_identifier(call.child_by_field_name("function")?, source)?;
    let mut previous = returned;
    loop {
        previous = previous.prev_named_sibling()?;
        match previous.kind() {
            "comment" => {}
            "assignment_statement" if previous.child_by_field_name("operator")?.kind() == "=" => {
                let lhs = only_child(previous.child_by_field_name("left")?)?;
                let rhs = only_child(previous.child_by_field_name("right")?)?;
                if go_identifier(lhs, source)? == callee || !visit_scalar_reads(rhs, |_| {}) {
                    return None;
                }
            }
            "short_var_declaration" => break,
            _ => return None,
        }
    }
    let lhs = only_child(previous.child_by_field_name("left")?)?;
    if go_identifier(lhs, source)? != callee {
        return None;
    }
    let value = only_child(previous.child_by_field_name("right")?).and_then(go_unparenthesize)?;
    if value.kind() != "func_literal"
        || !empty(value.child_by_field_name("parameters")?)
        || value.child_by_field_name("result")?.kind() == "parameter_list"
    {
        return None;
    }
    let statements = only_child(value.child_by_field_name("body")?)?;
    let returned = only_child(statements).filter(|n| n.kind() == "return_statement")?;
    Some((returned, callee))
}

fn empty(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).all(|n| n.is_extra())
}

/// The supported expressions read scalar bindings without calls, writes, or
/// short-circuit evaluation. The stack bounds nesting in adversarial source.
fn visit_scalar_reads(expression: Node<'_>, mut read: impl FnMut(Node<'_>)) -> bool {
    let mut stack = SmallVec::<[_; 8]>::new();
    stack.push((expression, 0));
    while let Some((node, depth)) = stack.pop() {
        if depth >= AST_WALK_MAX_DEPTH {
            return false;
        }
        match node.kind() {
            "identifier" => read(node),
            "int_literal"
            | "float_literal"
            | "imaginary_literal"
            | "rune_literal"
            | "interpreted_string_literal"
            | "raw_string_literal"
            | "true"
            | "false" => {}
            "parenthesized_expression" => {
                let Some(inner) = only_child(node) else {
                    return false;
                };
                stack.push((inner, depth + 1));
            }
            "binary_expression" => {
                let (Some(left), Some(op), Some(right)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("operator"),
                    node.child_by_field_name("right"),
                ) else {
                    return false;
                };
                if !matches!(op.kind(), "+" | "-" | "*") {
                    return false;
                }
                stack.push((right, depth + 1));
                stack.push((left, depth + 1));
            }
            _ => return false,
        }
    }
    true
}
