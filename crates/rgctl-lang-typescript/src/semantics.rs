//! TypeScript binding patterns and private function-expression names.
use rgctl_plugin_api::{CallBinding, CallNamespace, LanguageSemantics, LexicalCallTargets};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 6,
    ..LanguageSemantics::new("typescript", CallNamespace::Values, true, observe)
};

/// Classify syntax before any same-name callable lookup. Imports and declared
/// namespaces may authorize a qualified binding after lexical visibility runs.
pub(crate) fn call_binding(node: Node<'_>) -> CallBinding {
    let Some(mut function) = node.child_by_field_name("function") else {
        return CallBinding::Unresolved;
    };
    if function.kind() == "instantiation_expression" {
        let Some(inner) = function
            .child_by_field_name("function")
            .or_else(|| function.named_child(0))
        else {
            return CallBinding::Unresolved;
        };
        function = inner;
    }
    match function.kind() {
        "identifier" => CallBinding::Named,
        "member_expression" | "subscript_expression" => CallBinding::Receiver,
        _ => CallBinding::Unresolved,
    }
}

fn observe<'s>(node: Node<'_>, source: &'s [u8], bindings: &mut LexicalCallTargets<'s>) {
    if node.kind() == "catch_clause" {
        if let Some(parameter) = node.child_by_field_name("parameter") {
            bind_pattern(parameter, node, source, bindings);
        }
        return;
    }
    if !matches!(
        node.kind(),
        "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
    ) || node.child_by_field_name("body").is_none()
    {
        return;
    }
    if matches!(node.kind(), "function_expression" | "generator_function") {
        if let Some(name) = node.child_by_field_name("name") {
            // This spelling is private to the expression, even when the graph
            // displays the outer assignment name for the same declaration.
            bindings.bind_callable_in_range(name, node, source, node.start_byte(), node.end_byte());
        }
    }
    if let Some(parameters) = node
        .child_by_field_name("parameters")
        .or_else(|| node.child_by_field_name("parameter"))
    {
        bind_pattern(parameters, node, source, bindings);
    }
}

/// Visit binding positions only: property keys, default expressions, computed
/// accesses, and callback type syntax do not introduce values into this scope.
fn bind_pattern<'s>(
    pattern: Node<'_>,
    scope: Node<'_>,
    source: &'s [u8],
    bindings: &mut LexicalCallTargets<'s>,
) {
    let mut pending = vec![(pattern, 0usize)];
    while let Some((node, depth)) = pending.pop() {
        if depth > 2048 {
            continue;
        }
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                bindings.bind_value_in_range(
                    node,
                    node,
                    source,
                    scope.start_byte(),
                    scope.end_byte(),
                );
            }
            "pair_pattern" => {
                if let Some(value) = node.child_by_field_name("value") {
                    pending.push((value, depth + 1));
                }
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                if let Some(left) = node.child_by_field_name("left") {
                    pending.push((left, depth + 1));
                }
            }
            "required_parameter" | "optional_parameter" => {
                if let Some(pattern) = node
                    .child_by_field_name("pattern")
                    .or_else(|| node.child_by_field_name("name"))
                {
                    pending.push((pattern, depth + 1));
                }
            }
            "rest_pattern" => {
                if let Some(argument) = node.named_child(0) {
                    pending.push((argument, depth + 1));
                }
            }
            "formal_parameters" | "object_pattern" | "array_pattern" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    pending.push((child, depth + 1));
                }
            }
            _ => {}
        }
    }
}

/// Preserve source alias provenance before graph resolution. Lexical local
/// bindings win over imports, including known local callable declarations.
pub(crate) fn annotate_import_call(
    call: Node<'_>,
    source: &[u8],
    index: &rgctl_plugin_api::ImportCallIndex<'_>,
    values: &rgctl_plugin_api::BindingVisibility<'_>,
    relations: &mut [rgctl_plugin_api::Relation],
) {
    let constructing = call.kind() == "new_expression";
    let Some(mut function) = call.child_by_field_name(if constructing {
        "constructor"
    } else {
        "function"
    }) else {
        return;
    };
    if function.kind() == "instantiation_expression" {
        let Some(inner) = function
            .child_by_field_name("function")
            .or_else(|| function.named_child(0))
        else {
            return;
        };
        function = inner;
    }
    let (local, member) = match function.kind() {
        "identifier" => {
            let Ok(local) = function.utf8_text(source) else {
                return;
            };
            (local, None)
        }
        "member_expression" => {
            let Some(object) = function.child_by_field_name("object") else {
                return;
            };
            if object.kind() != "identifier" {
                return;
            }
            let Some(property) = function.child_by_field_name("property") else {
                return;
            };
            if property.kind() != "property_identifier" {
                return;
            }
            let (Ok(local), Ok(member)) = (object.utf8_text(source), property.utf8_text(source))
            else {
                return;
            };
            (local, Some(member))
        }
        _ => return,
    };
    if values.binding_at(local, call.start_byte()).is_some() {
        if constructing {
            for relation in relations {
                if relation.relation_type == rgctl_plugin_api::RelationType::Instantiates {
                    relation.indirect_call = true;
                    relation.call_binding = CallBinding::Unresolved;
                    relation.import_call = None;
                }
            }
        }
        return;
    }
    let selected = index.select(local, member, call.start_byte() as u32);
    for relation in relations {
        if relation.relation_type
            == if constructing {
                rgctl_plugin_api::RelationType::Instantiates
            } else {
                rgctl_plugin_api::RelationType::Calls
            }
        {
            relation.import_call = if relation.indirect_call {
                None
            } else {
                selected.clone().map(Box::new)
            };
            if relation.import_call.is_some() {
                relation.call_binding = CallBinding::Qualified;
            }
        }
    }
}

/// Source-declared namespaces share the value namespace, but require their
/// written receiver to disambiguate same-named members in other namespaces.
pub(crate) struct NamespaceCalls<'a> {
    names: std::collections::HashSet<&'a str>,
}
impl<'a> NamespaceCalls<'a> {
    pub(crate) fn new(symbols: &'a [rgctl_plugin_api::Symbol]) -> Self {
        Self {
            names: symbols
                .iter()
                .filter(|symbol| symbol.symbol_type == rgctl_plugin_api::SymbolType::Module)
                .flat_map(|symbol| {
                    std::iter::once(symbol.name.as_str()).chain(symbol.qualified_name.as_deref())
                })
                .collect(),
        }
    }
    pub(crate) fn annotate(
        &self,
        call: Node<'_>,
        source: &[u8],
        values: &rgctl_plugin_api::BindingVisibility<'_>,
        relations: &mut [rgctl_plugin_api::Relation],
    ) {
        let Some(function) = call.child_by_field_name("function") else {
            return;
        };
        if function.kind() != "member_expression" {
            return;
        }
        let Some(object) = function.child_by_field_name("object") else {
            return;
        };
        if object.kind() != "identifier" {
            return;
        }
        let Ok(owner) = object.utf8_text(source) else {
            return;
        };
        if !self.names.contains(owner) || values.binding_at(owner, call.start_byte()).is_some() {
            return;
        }
        let Some(property) = function.child_by_field_name("property") else {
            return;
        };
        if property.kind() != "property_identifier" {
            return;
        }
        let Ok(member) = property.utf8_text(source) else {
            return;
        };
        for relation in relations {
            if relation.relation_type == rgctl_plugin_api::RelationType::Calls
                && !relation.indirect_call
                && relation.import_call.is_none()
            {
                let target = format!("{owner}.{member}");
                relation.to = target.clone();
                relation.to_qualified_hint = Some(target);
                relation.to_type_hint = None;
                relation.to_identity_discriminator = None;
                relation.inferred_callable_owner = false;
                relation.call_binding = CallBinding::Qualified;
            }
        }
    }
}
