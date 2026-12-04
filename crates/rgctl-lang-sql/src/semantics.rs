//! sql ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 5,
    signature_matcher: Some(match_signature),
    ..LanguageSemantics::new(
        "sql",
        CallNamespace::Structural,
        true,
        no_additional_bindings,
    )
};

fn match_signature(
    declaration: &rgctl_plugin_api::CallableSignature,
    call: &rgctl_plugin_api::CallSignature,
) -> rgctl_plugin_api::SignatureMatch {
    rgctl_plugin_api::match_call(rgctl_plugin_api::SignatureDialect::Sql, declaration, call)
}

pub(crate) fn source_signature(
    node: tree_sitter::Node<'_>,
    source: &[u8],
) -> rgctl_plugin_api::CallableSignature {
    use rgctl_plugin_api::{CallableSignature, SignatureParameter, TypeEvidence};
    let mut signature = CallableSignature::default();
    let mut cursor = node.walk();
    if let Some(arguments) = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "function_arguments")
    {
        let mut cursor = arguments.walk();
        for parameter in arguments
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "function_argument")
        {
            let mut cursor = parameter.walk();
            let mut name = None;
            let mut type_span = None;
            let mut optional = false;
            let mut variadic = false;
            let mut output_only = false;
            for child in parameter.named_children(&mut cursor) {
                match child.kind() {
                    "identifier" if type_span.is_none() => {
                        name = child.utf8_text(source).ok().map(Into::into);
                    }
                    "keyword_in" | "keyword_inout" => {}
                    "keyword_out" => output_only = true,
                    "keyword_variadic" => variadic = true,
                    "keyword_default" => optional = true,
                    "array_size_definition" => {
                        if let Some((_, end)) = &mut type_span {
                            *end = child.end_byte();
                        }
                    }
                    "literal" => {}
                    _ if type_span.is_none() => {
                        type_span = Some((child.start_byte(), child.end_byte()))
                    }
                    _ => {}
                }
            }
            // OUT parameters describe the result, not the invocation's inputs.
            if output_only {
                continue;
            }
            let ty = type_span
                .and_then(|(start, end)| source.get(start..end))
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(TypeEvidence::named);
            signature.parameters.push(SignatureParameter {
                name,
                ty,
                optional,
                variadic,
                ..Default::default()
            });
        }
    }
    signature
}

// Inspect the outer cast before its operand. An explicit cast describes the
// expression's actual SQL type even when its literal has a different shape.
fn expression_type(
    mut node: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<rgctl_plugin_api::TypeEvidence> {
    for _ in 0..2048 {
        if node.kind() == "cast" {
            let mut cursor = node.walk();
            let mut follows_type_separator = false;
            for child in node.children(&mut cursor) {
                if child.kind() == "::" || child.kind() == "keyword_as" {
                    follows_type_separator = true;
                } else if follows_type_separator && child.is_named() {
                    return child
                        .utf8_text(source)
                        .ok()
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .map(rgctl_plugin_api::TypeEvidence::named);
                }
            }
            return None;
        }
        if node.kind() == "literal" {
            let text = node.utf8_text(source).ok()?.trim();
            return if text.parse::<i32>().is_ok() {
                Some(rgctl_plugin_api::TypeEvidence::named("integer"))
            } else if text.parse::<i64>().is_ok() {
                Some(rgctl_plugin_api::TypeEvidence::named("bigint"))
            } else {
                None
            };
        }
        if node.named_child_count() != 1 {
            return None;
        }
        node = node.named_child(0)?;
    }
    None
}

pub(crate) fn source_call_signature(
    node: tree_sitter::Node<'_>,
    source: &[u8],
) -> rgctl_plugin_api::CallSignature {
    let mut cursor = node.walk();
    let arguments = node
        .children_by_field_name("parameter", &mut cursor)
        .map(|argument| rgctl_plugin_api::SignatureArgument {
            ty: expression_type(argument, source),
            ..Default::default()
        })
        .collect();
    rgctl_plugin_api::CallSignature {
        arguments,
        ..Default::default()
    }
}

/// Columns belong to their source table, including its schema qualification.
pub(crate) fn column_name(table: &str, column: &str) -> String {
    format!("{table}.{column}")
}

/// Preserve every schema/database component instead of selecting the first
/// identifier child of a qualified object reference.
pub(crate) fn object_name(node: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    let reference = source_name_node(node).filter(|name| name.kind() == "object_reference")?;
    let mut qualified = String::new();
    for field in ["database", "schema", "name"] {
        if let Some(component) = reference.child_by_field_name(field) {
            let component = component.utf8_text(source).ok()?.trim();
            if !qualified.is_empty() {
                qualified.push('.');
            }
            qualified.push_str(&identifier_name(component));
        }
    }
    (!qualified.is_empty()).then_some(qualified)
}

/// PostgreSQL source identifiers fold unquoted ASCII letters. Quoted spelling
/// remains case-sensitive; retain quoting whenever removing it would change a
/// component or turn an embedded dot into a schema separator.
pub(crate) fn identifier_name(component: &str) -> String {
    let Some(quoted) = component
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
    else {
        return component.to_ascii_lowercase();
    };
    let unescaped = quoted.replace("\"\"", "\"");
    let mut bytes = unescaped.bytes();
    let bare_start = bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte == b'_' || !byte.is_ascii());
    if bare_start
        && bytes.all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'_' | b'$')
                || !byte.is_ascii()
        })
    {
        unescaped
    } else {
        format!("\"{}\"", unescaped.replace('"', "\"\""))
    }
}

/// Canonical names can differ from their spelling. Retain the actual source
/// token span instead of searching header text for the normalized name.
pub(crate) fn source_name_node(node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    if node.kind() == "object_reference" {
        return Some(node);
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| child.kind() == "object_reference")
        .or_else(|| node.child_by_field_name("name"))
        .or_else(|| {
            let mut cursor = node.walk();
            node.named_children(&mut cursor)
                .find(|child| child.kind() == "identifier")
        })
}
