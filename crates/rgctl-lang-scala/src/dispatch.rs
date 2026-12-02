//! Scala source dispatch intent. Hierarchy selection belongs to the shared resolver.
use rgctl_plugin_api::{CallDispatch, DispatchKind, OverrideCapability, SinglePassCtx, Symbol};
use tree_sitter::Node;

fn qualified(name: &str, package: Option<&str>) -> String {
    // ScopeStack prefixes contain source declaration owners, before package qualification.
    match package {
        Some(package) => format!("{package}.{name}"),
        None => name.to_owned(),
    }
}

pub(crate) fn annotate_method(
    ctx: &SinglePassCtx,
    node: Node<'_>,
    source: &[u8],
    package: Option<&str>,
    symbol: &mut Symbol,
) {
    let Some(owner) = ctx.scopes.current_type() else {
        return;
    };
    if ctx
        .scopes
        .current_function()
        .is_some_and(|function| function.depth > owner.depth)
    {
        return;
    }
    symbol.dispatch_owner = Some(qualified(&owner.qualified_prefix, package).into());
    let mut cursor = node.walk();
    let modifiers = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "modifiers");
    let mut private = false;
    let mut final_ = false;
    if let Some(modifiers) = modifiers {
        let mut cursor = modifiers.walk();
        for modifier in modifiers.children(&mut cursor) {
            final_ |= modifier.kind() == "final";
            if modifier.kind() == "access_modifier" {
                let mut cursor = modifier.walk();
                let mut is_private = false;
                let mut qualifier = None;
                for child in modifier.children(&mut cursor) {
                    is_private |= child.kind() == "private";
                    if child.kind() == "access_qualifier" {
                        qualifier = child
                            .named_child(0)
                            .and_then(|name| name.utf8_text(source).ok());
                    }
                }
                // Package-qualified visibility still permits overriding within
                // that region; unqualified private and private[this] do not.
                private |= is_private && qualifier.is_none_or(|name| name == "this");
            }
        }
    }
    symbol.override_capability = Some(if private {
        OverrideCapability::NONE
    } else {
        OverrideCapability {
            class: true,
            interface: true,
            inheritable: !final_,
        }
    });
}

/// A selector serving as an invocation's function is not another invocation.
/// Scala parameterless member selection elsewhere remains a genuine call.
pub(crate) fn is_call(node: Node<'_>, source: &[u8]) -> bool {
    if let Some(parent) = node.parent() {
        if matches!(parent.kind(), "call_expression" | "generic_function")
            && parent.child_by_field_name("function") == Some(node)
        {
            return false;
        }
        if parent.kind() == "field_expression"
            && parent.child_by_field_name("value") == Some(node)
            && super_selector(node, source).is_some()
        {
            return false;
        }
    }
    true
}

/// The grammar represents super[Trait] as generic_function, but its brackets
/// select a parent and never supply generic arguments to the called method.
fn super_selector<'a>(node: Node<'_>, source: &'a [u8]) -> Option<Option<&'a str>> {
    if node.kind() == "identifier" && node.utf8_text(source).ok()? == "super" {
        return Some(None);
    }
    if node.kind() != "generic_function" {
        return None;
    }
    let function = node.child_by_field_name("function")?;
    let head = if function.kind() == "infix_expression" {
        function.child_by_field_name("right")?
    } else {
        function
    };
    if head.kind() != "identifier" || head.utf8_text(source).ok()? != "super" {
        return None;
    }
    let arguments = node.child_by_field_name("type_arguments")?;
    let selector = arguments.named_child(0)?.utf8_text(source).ok()?;
    Some(Some(selector))
}

pub(crate) fn call_intent(
    node: Node<'_>,
    source: &[u8],
    ctx: &SinglePassCtx,
    package: Option<&str>,
) -> Option<CallDispatch> {
    let field = if node.kind() == "field_expression" {
        node
    } else {
        node.child_by_field_name("function")?
    };
    if field.kind() != "field_expression" {
        return None;
    }
    let receiver = field.child_by_field_name("value")?;
    let lexical = ctx.scopes.current_type()?;
    let owner = qualified(&lexical.qualified_prefix, package);
    if let Some(selector) = super_selector(receiver, source) {
        let selector = selector.map(|name| {
            // A qualified selector is already source-qualified; a simple trait
            // is resolved in the lexical type's enclosing declaration namespace.
            if name.contains('.') {
                name.to_owned()
            } else if let Some((prefix, _)) = owner.rsplit_once('.') {
                format!("{prefix}.{name}")
            } else {
                name.to_owned()
            }
        });
        return Some(CallDispatch {
            kind: if selector.is_some() {
                DispatchKind::NamedParent
            } else {
                DispatchKind::Parent
            },
            owner: owner.into(),
            selector: selector.map(Into::into),
        });
    }
    if receiver.kind() == "identifier" && receiver.utf8_text(source).ok()? == "this" {
        return Some(CallDispatch {
            kind: DispatchKind::SelfReceiver,
            owner: owner.into(),
            selector: None,
        });
    }
    None
}

/// Grammar 0.26.3 attaches a following qualified-super selector to the whole
/// preceding infix expression. Its right identifier is the invocation's real
/// receiver token; the original call still supplies the arguments and end span.
/// This projection preserves both the left call and any separate operator fact.
pub(crate) fn normalize_call_location(
    node: Node<'_>,
    source: &[u8],
    relations: &mut [rgctl_plugin_api::Relation],
) {
    let Some(field) = node
        .child_by_field_name("function")
        .filter(|field| field.kind() == "field_expression")
    else {
        return;
    };
    let Some(receiver) = field.child_by_field_name("value") else {
        return;
    };
    if super_selector(receiver, source).is_none() {
        return;
    }
    let Some(infix) = receiver
        .child_by_field_name("function")
        .filter(|function| function.kind() == "infix_expression")
    else {
        return;
    };
    let Some(head) = infix.child_by_field_name("right") else {
        return;
    };
    for relation in relations
        .iter_mut()
        .filter(|relation| relation.relation_type == rgctl_plugin_api::RelationType::Calls)
    {
        relation.location.start_line = head.start_position().row + 1;
        relation.location.start_column = head.start_position().column;
        relation.call_site_start_byte = u32::try_from(head.start_byte()).ok();
        relation.call_site_byte_len =
            u16::try_from(field.end_byte().saturating_sub(head.start_byte())).ok();
    }
}
