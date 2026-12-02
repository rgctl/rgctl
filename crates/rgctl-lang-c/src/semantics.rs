//! C declarator ownership, value binding points, and indirect-call policy.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, LexicalCallTargets, Relation};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    native_bindings: true,
    ..LanguageSemantics::new("c", CallNamespace::Values, true, observe)
};

/// The derived operator nearest the declared identifier determines whether the
/// declaration names a function or an object. Parentheses only group operators.
#[derive(Clone, Copy)]
pub(crate) struct Declarator<'tree> {
    pub name: Node<'tree>,
    pub function: Option<Node<'tree>>,
}

pub(crate) fn declarator(mut node: Node<'_>) -> Option<Declarator<'_>> {
    let mut function = None;
    for _ in 0..2048 {
        match node.kind() {
            "identifier" | "field_identifier" | "type_identifier" => {
                return Some(Declarator {
                    name: node,
                    function,
                });
            }
            "function_declarator" => {
                function = Some(node);
            }
            "pointer_declarator" | "array_declarator" => {
                function = None;
            }
            "init_declarator" | "parenthesized_declarator" | "attributed_declarator" => {}
            _ => return None,
        }
        node = node.child_by_field_name("declarator").or_else(|| {
            (node.kind() == "parenthesized_declarator")
                .then(|| node.named_child(0))
                .flatten()
        })?;
    }
    None
}

fn observe<'s>(node: Node<'_>, source: &'s [u8], bindings: &mut LexicalCallTargets<'s>) {
    if node.kind() == "function_definition" {
        let Some(function) = node
            .child_by_field_name("declarator")
            .and_then(declarator)
            .and_then(|declaration| declaration.function)
        else {
            return;
        };
        let Some(parameters) = function.child_by_field_name("parameters") else {
            return;
        };
        let mut cursor = parameters.walk();
        for parameter in parameters.named_children(&mut cursor) {
            if parameter.kind() != "parameter_declaration" {
                continue;
            }
            if let Some(parameter) = parameter
                .child_by_field_name("declarator")
                .and_then(declarator)
            {
                // Function-typed formal parameters are adjusted to pointer values
                // in C, so every named formal binds a value in the function body.
                bindings.bind_value_in_range(
                    parameter.name,
                    parameter.name,
                    source,
                    node.start_byte(),
                    node.end_byte(),
                );
            }
        }
    } else if node.kind() == "declaration" {
        let Some((_, scope_end)) = bindings.current_scope_range() else {
            return;
        };
        let mut cursor = node.walk();
        for root in node.children_by_field_name("declarator", &mut cursor) {
            let declaration = if root.kind() == "init_declarator" {
                root.child_by_field_name("declarator").unwrap_or(root)
            } else {
                root
            };
            if let Some(object) =
                declarator(declaration).filter(|declaration| declaration.function.is_none())
            {
                // The identifier enters scope after its complete declarator,
                // before its own initializer and any following declarators.
                bindings.bind_value_in_range(
                    object.name,
                    object.name,
                    source,
                    declaration.end_byte(),
                    scope_end,
                );
            }
        }
    }
}

/// C function designators remain direct under parentheses and unary `*`/`&`.
/// Member, subscript, and computed values require runtime pointer provenance.
fn direct_designator(mut node: Node<'_>, source: &[u8]) -> bool {
    for _ in 0..2048 {
        match node.kind() {
            "identifier" => return true,
            "parenthesized_expression" => {
                let Some(inner) = node.named_child(0) else {
                    return false;
                };
                node = inner;
            }
            "pointer_expression" => {
                if !node
                    .child_by_field_name("operator")
                    .and_then(|operator| operator.utf8_text(source).ok())
                    .is_some_and(|operator| matches!(operator, "*" | "&"))
                {
                    return false;
                }
                let Some(argument) = node.child_by_field_name("argument") else {
                    return false;
                };
                node = argument;
            }
            _ => return false,
        }
    }
    false
}

pub(crate) fn classify_call(call: Node<'_>, source: &[u8], relations: &mut [Relation]) {
    let direct = call
        .child_by_field_name("function")
        .is_some_and(|target| direct_designator(target, source));
    if direct {
        return;
    }
    let name = call
        .child_by_field_name("function")
        .and_then(|target| rgctl_plugin_api::callee_name(target, source));
    for relation in relations {
        if let Some(name) = name.as_ref() {
            relation.to.clone_from(name);
        }
        relation.indirect_call = true;
        relation.to_type_hint = None;
        relation.to_qualified_hint = None;
        relation.to_identity_discriminator = None;
        relation.inferred_callable_owner = false;
        relation.exact_callable_resolution = true;
    }
}
