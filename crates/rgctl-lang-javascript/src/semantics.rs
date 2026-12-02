//! JavaScript binding patterns and private function-expression names.
use rgctl_plugin_api::{
    CallFileIndex, CallNamespace, LanguageSemantics, LexicalCallTargets, QualifiedNameOrigin,
    Symbol, SymbolType,
};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 4,
    ..LanguageSemantics::new("javascript", CallNamespace::Values, true, observe)
};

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

/// Per-file dispatch evidence, built once rather than scanning symbols per call.
pub(crate) struct CallTargets<'a> {
    pub(crate) file_index: CallFileIndex<'a>,
    class_owners: std::collections::HashSet<&'a str>,
}

impl<'a> CallTargets<'a> {
    pub(crate) fn new(file: &'a std::path::Path, symbols: &'a [Symbol]) -> Self {
        let mut class_owners = std::collections::HashSet::new();
        for symbol in symbols {
            if symbol.symbol_type == SymbolType::Class {
                class_owners.insert(symbol.name.as_str());
                if let Some(name) = symbol.qualified_name.as_deref() {
                    class_owners.insert(name);
                }
            }
        }
        Self {
            file_index: CallFileIndex::new(file, symbols),
            class_owners,
        }
    }

    /// `#` belongs to the private property name, not an owner separator.
    /// Only a caller with a known lexical class owner supplies this hint.
    pub(crate) fn private_this_target(
        &self,
        call: Node<'_>,
        source: &[u8],
        caller: &Symbol,
    ) -> Option<String> {
        if caller.qualified_name_origin != QualifiedNameOrigin::Native {
            return None;
        }
        let member = call.child_by_field_name("function")?;
        if member.kind() != "member_expression"
            || member.child_by_field_name("object")?.kind() != "this"
        {
            return None;
        }
        let property = member.child_by_field_name("property")?;
        if property.kind() != "private_property_identifier" {
            return None;
        }
        let name = property.utf8_text(source).ok()?;
        let (owner, _) = caller.qualified_name.as_deref()?.rsplit_once('.')?;
        self.class_owners
            .contains(owner)
            .then(|| format!("{owner}.{name}"))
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
    let Some(function) = call.child_by_field_name("function") else {
        return;
    };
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
        return;
    }
    let selected = index.select(local, member, call.start_byte() as u32);
    for relation in relations {
        if relation.relation_type == rgctl_plugin_api::RelationType::Calls {
            relation.import_call = if relation.indirect_call {
                None
            } else {
                selected.clone().map(Box::new)
            };
        }
    }
}
