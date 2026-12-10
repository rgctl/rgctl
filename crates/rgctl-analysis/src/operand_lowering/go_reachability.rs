//! Go lowering for invocation coverage and escaped bindings.
use super::{Lowerer, native_operand_children};
use rgctl_error::Result;
use tree_sitter::Node;

pub(super) struct GoReachabilityOperands {
    named_results: bool,
}

impl GoReachabilityOperands {
    pub(super) fn new(function: Node<'_>, body: Node<'_>, lowerer: &mut Lowerer<'_>) -> Self {
        if function.kind() == "function_declaration" {
            lowerer.facts.package_function = true;
            lowerer.facts.local_call_inventory = simple_go_calls(function, body);
        }
        let named_results = function
            .child_by_field_name("result")
            .is_some_and(|results| {
                results
                    .named_children(&mut results.walk())
                    .any(|p| p.child_by_field_name("name").is_some())
            });
        Self { named_results }
    }

    pub(super) fn capture(&self, node: Node<'_>, lowerer: &mut Lowerer<'_>) -> Result<()> {
        if node.kind() == "range_clause"
            && let Some(right) = node.child_by_field_name("right")
        {
            let iter = lowerer.expression(right, 0)?;
            lowerer.facts.iterator_sites.push(iter);
        }
        if self.named_results && node.kind() == "defer_statement" {
            lowerer.facts.deferred_result_writes = true;
        }
        if node.kind() == "unary_expression"
            && node
                .child_by_field_name("operator")
                .is_some_and(|op| op.kind() == "&")
            && let Some(target) = node.child_by_field_name("operand")
        {
            let target = unparenthesized_operand(target);
            if target.kind() == "identifier" {
                let name = lowerer.node_name(target)?;
                lowerer.facts.escaped_locals.push(name);
            }
        }
        if node.kind() == "selector_expression"
            && let Some(receiver) = node.child_by_field_name("operand")
        {
            // Evaluating a method value can implicitly take the address of an
            // addressable receiver, whether it is invoked now, stored, returned,
            // or deferred. Selection alone is not an invocation edge.
            let receiver = unparenthesized_operand(receiver);
            if receiver.kind() == "identifier" {
                let name = lowerer.node_name(receiver)?;
                lowerer.facts.escaped_locals.push(name);
            }
        }
        Ok(())
    }

    pub(super) fn finish(self, lowerer: &mut Lowerer<'_>) {
        lowerer
            .facts
            .escaped_locals
            .sort_unstable_by_key(|name| name.0);
        lowerer.facts.escaped_locals.dedup();
    }
}

// Parentheses preserve Go addressability. Trivia is not the addressed operand.
fn unparenthesized_operand(mut node: Node<'_>) -> Node<'_> {
    while node.kind() == "parenthesized_expression" {
        let Some(inner) = native_operand_children(node).first().copied() else {
            break;
        };
        node = inner;
    }
    node
}

// A restricted syntax proof for negative answers. Every nontrivia child must
// be accounted for. Parameter/result bindings could shadow a package name.
fn simple_go_calls(function: Node<'_>, body: Node<'_>) -> Option<u32> {
    if function.has_error()
        || body.kind() != "block"
        || function.child_by_field_name("result").is_some()
        || function.child_by_field_name("type_parameters").is_some()
        || function
            .child_by_field_name("parameters")?
            .named_child_count()
            != 0
    {
        return None;
    }
    let mut count = 0u32;
    for list in body
        .named_children(&mut body.walk())
        .filter(|n| !n.is_extra())
    {
        if list.kind() != "statement_list" {
            return None;
        }
        for stmt in list
            .named_children(&mut list.walk())
            .filter(|n| !n.is_extra())
        {
            if stmt.kind() != "expression_statement" || stmt.named_child_count() != 1 {
                return None;
            }
            let call = stmt.named_child(0)?;
            if call.kind() != "call_expression"
                || call.child_by_field_name("function")?.kind() != "identifier"
                || call.child_by_field_name("type_arguments").is_some()
                || call.child_by_field_name("arguments")?.named_child_count() != 0
            {
                return None;
            }
            count = count.checked_add(1)?;
        }
    }
    Some(count)
}
