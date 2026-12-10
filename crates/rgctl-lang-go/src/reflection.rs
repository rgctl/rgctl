//! Source-proven reflective invocations of concrete Go methods.

use super::{Dispatch, TypeRef, tag_bytes};
use crate::semantics::{Imports, unparen};
use rgctl_plugin_api::{
    CallBinding, CallDispatch, CallFileIndex, CallSignature, DispatchKind, QualifiedNameOrigin,
    Relation, RelationType,
};
use tree_sitter::Node;

impl<'src> Dispatch<'src> {
    pub(crate) fn annotate_reflection(
        &self,
        call: Node<'_>,
        source: &'src [u8],
        bindings: &CallFileIndex<'_>,
        imports: &Imports<'_>,
        signature: &mut CallSignature,
        relations: &mut [Relation],
    ) {
        let Some((method_value, arguments)) = selector_invocation(call, "Call", source) else {
            return;
        };
        // Call(nil) supplies zero arguments. A general []reflect.Value can
        // fail validation before the selected method starts.
        if arguments.utf8_text(source).ok() != Some("nil")
            || bindings.go_binding_contains("nil", arguments.start_byte())
        {
            return;
        }
        let method_value = unparen(method_value);
        let lookup = if method_value.kind() == "identifier" {
            let Some(initializer) =
                preceding_local_initializer(method_value, call, source, bindings)
            else {
                return;
            };
            initializer
        } else {
            method_value
        };
        let Some((value_of, selector)) = selector_invocation(lookup, "MethodByName", source) else {
            return;
        };
        let Some(selector) = selector
            .utf8_text(source)
            .ok()
            .and_then(tag_bytes)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .filter(|name| name.starts_with(char::is_uppercase))
        else {
            return;
        };
        let Some((package, operand)) = selector_invocation(value_of, "ValueOf", source) else {
            return;
        };
        let Ok(package_name) = package.utf8_text(source) else {
            return;
        };
        if !imports.is_reflect_package(package_name, package.start_byte(), bindings) {
            return;
        }
        let Some(receiver) = self.reflected_receiver(operand, source, bindings) else {
            return;
        };
        if !self.types[receiver.name]
            .methods
            .contains_key(selector.as_str())
        {
            return;
        }
        // ValueOf uses the dynamic value's method set. It cannot implicitly
        // take the address of a non-pointer receiver the way selector syntax can.
        let available = self.method_set(receiver, &selector, false);
        let [selected] = available.as_slice() else {
            return;
        };
        if !selected.contract.starts_with("()->") {
            return;
        }
        let Some(site) = call
            .child_by_field_name("function")
            .map(unparen)
            .and_then(|function| function.child_by_field_name("field"))
        else {
            return;
        };

        signature.arguments.clear();
        signature.go_value_call = None;
        let owner = self.qualified(receiver.name);
        for relation in relations
            .iter_mut()
            .filter(|r| r.relation_type == RelationType::Calls)
        {
            relation.to = format!("{}.{selector}", receiver.name);
            relation.to_qualified_hint = Some(format!("{owner}.{selector}"));
            relation.to_qualified_hint_origin = QualifiedNameOrigin::Native;
            relation.to_type_hint = Some(receiver.name.to_owned());
            relation.call_binding = CallBinding::Qualified;
            relation.indirect_call = false;
            relation.call_site_start_byte = u32::try_from(site.start_byte()).ok();
            relation.call_site_byte_len = u16::try_from(site.end_byte() - site.start_byte()).ok();
            relation.argument_identity_discriminator = None;
            relation.import_call = None;
            relation.dispatch = Some(Box::new(CallDispatch {
                kind: DispatchKind::Receiver,
                owner: owner.as_str().into(),
                selector: None,
            }));
            relation.call_signature = Some(Box::new(signature.clone()));
        }
    }

    fn reflected_receiver(
        &self,
        operand: Node<'_>,
        source: &'src [u8],
        bindings: &CallFileIndex<'_>,
    ) -> Option<TypeRef<'src>> {
        let mut value = unparen(operand);
        let address = value.kind() == "unary_expression"
            && value.child_by_field_name("operator")?.kind() == "&";
        if address {
            value = unparen(value.child_by_field_name("operand")?);
        }
        let composite = value.kind() == "composite_literal";
        let base = if composite {
            value.child_by_field_name("type")?
        } else {
            value
        };
        if !matches!(base.kind(), "type_identifier" | "identifier") {
            return None;
        }
        let receiver = self.receiver(base, source, bindings)?;
        if receiver.expression != composite || (address && receiver.ty.pointer) {
            return None;
        }
        let ty = receiver.ty;
        let facts = self.types.get(ty.name)?;
        (!facts.interface && !self.ambiguous_types.contains(ty.name)).then_some(TypeRef {
            name: ty.name,
            pointer: ty.pointer || address,
        })
    }
}

fn sole_child(list: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = list.walk();
    let mut children = list
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment");
    let first = children.next()?;
    children.next().is_none().then_some(first)
}

fn selector_invocation<'tree>(
    call: Node<'tree>,
    expected: &str,
    source: &[u8],
) -> Option<(Node<'tree>, Node<'tree>)> {
    let call = unparen(call);
    if call.kind() != "call_expression" {
        return None;
    }
    let function = unparen(call.child_by_field_name("function")?);
    if function.kind() != "selector_expression"
        || function
            .child_by_field_name("field")?
            .utf8_text(source)
            .ok()?
            != expected
    {
        return None;
    }
    let receiver = unparen(function.child_by_field_name("operand")?);
    let argument = unparen(sole_child(call.child_by_field_name("arguments")?)?);
    Some((receiver, argument))
}

/// Prove one lexical split of the chain. The declaration initializes a fresh
/// local immediately before its sole RHS use, so intervening writes or argument
/// evaluation cannot replace the bound method before this invocation.
fn preceding_local_initializer<'tree>(
    receiver: Node<'tree>,
    call: Node<'tree>,
    source: &[u8],
    bindings: &CallFileIndex<'_>,
) -> Option<Node<'tree>> {
    let mut expr = call;
    while let Some(parent) = expr
        .parent()
        .filter(|n| n.kind() == "parenthesized_expression")
    {
        expr = parent;
    }
    let parent = expr.parent()?;
    let statement = match parent.kind() {
        "expression_statement" => parent,
        "expression_list" if sole_child(parent)? == expr => {
            let statement = parent.parent()?;
            match statement.kind() {
                "short_var_declaration" | "return_statement" => statement,
                "assignment_statement"
                    if statement.child_by_field_name("operator")?.kind() == "="
                        && sole_child(statement.child_by_field_name("left")?)?.kind()
                            == "identifier" =>
                {
                    statement
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    if statement.parent()?.kind() != "statement_list" {
        return None;
    }
    let mut previous = statement.prev_named_sibling()?;
    while previous.kind() == "comment" {
        previous = previous.prev_named_sibling()?;
    }
    if previous.kind() != "short_var_declaration" {
        return None;
    }
    let local = sole_child(previous.child_by_field_name("left")?)?;
    let name = receiver.utf8_text(source).ok()?;
    if local.kind() != "identifier"
        || local.utf8_text(source).ok()? != name
        || bindings.go_binding_origin(name, receiver.start_byte()) != Some(previous.end_byte())
    {
        return None;
    }
    sole_child(previous.child_by_field_name("right")?)
}
