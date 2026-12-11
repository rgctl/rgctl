//! Java-specific syntax rules for the shared callable-identity pipeline.
//! Signatures remain source identities, not resolved JVM descriptors.
use rgctl_plugin_api::{Error, Result, Symbol};
use tree_sitter::Node;

fn enclosing_type(node: Node<'_>) -> Option<Node<'_>> {
    let mut current = node;
    while let Some(parent) = current.parent() {
        if matches!(
            parent.kind(),
            "class_declaration"
                | "interface_declaration"
                | "record_declaration"
                | "enum_declaration"
                | "annotation_type_declaration"
        ) {
            return Some(parent);
        }
        current = parent;
    }
    None
}

fn append_type_tokens(node: Node, source: &[u8], output: &mut String) -> Result<()> {
    let mut stack = Vec::with_capacity(16);
    stack.push(node);
    while let Some(token) = stack.pop() {
        if matches!(
            token.kind(),
            "annotation" | "marker_annotation" | "line_comment" | "block_comment"
        ) {
            continue;
        }
        if token.child_count() == 0 {
            output.push_str(token.utf8_text(source)?);
        } else {
            for index in (0..token.child_count()).rev() {
                if let Some(child) = token.child(index) {
                    stack.push(child);
                }
            }
        }
    }
    Ok(())
}

pub(super) fn discriminator(node: Node, source: &[u8]) -> Result<String> {
    let owner = if node.kind() == "compact_constructor_declaration" {
        enclosing_type(node).unwrap_or(node)
    } else {
        node
    };
    let Some(parameters) = owner.child_by_field_name("parameters") else {
        return Ok("()".into());
    };
    let mut signature = String::from("(");
    let mut cursor = parameters.walk();
    let mut first = true;
    for parameter in parameters.named_children(&mut cursor) {
        if !matches!(parameter.kind(), "formal_parameter" | "spread_parameter") {
            continue;
        }
        if !first {
            signature.push(',');
        }
        first = false;
        let mut pcursor = parameter.walk();
        let ty = parameter
            .child_by_field_name("type")
            .or_else(|| {
                parameter.named_children(&mut pcursor).find(|child| {
                    !matches!(
                        child.kind(),
                        "modifiers" | "variable_declarator" | "annotation" | "marker_annotation"
                    )
                })
            })
            .ok_or_else(|| Error::ParseError {
                file: "<java>".into(),
                line: parameter.start_position().row + 1,
                message: "Callable parameter has no type".into(),
            })?;
        append_type_tokens(ty, source, &mut signature)?;
        if let Some(dimensions) = parameter.child_by_field_name("dimensions") {
            append_type_tokens(dimensions, source, &mut signature)?;
        }
        if parameter.kind() == "spread_parameter" {
            signature.push_str("[]");
        }
    }
    signature.push(')');
    Ok(signature)
}

pub fn enclosing_discriminator(node: Node, source: &[u8]) -> Result<Option<String>> {
    let mut current = node;
    while let Some(parent) = current.parent() {
        if matches!(
            parent.kind(),
            "method_declaration" | "constructor_declaration" | "compact_constructor_declaration"
        ) {
            return discriminator(parent, source).map(Some);
        }
        current = parent;
    }
    Ok(None)
}

pub(super) fn argument_identity(
    call: Node,
    source: &[u8],
    from: &Symbol,
    mut local_type: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    argument_identity_from(call, source, |name| {
        from.parameters
            .iter()
            .find(|parameter| parameter.name == name)
            .and_then(|parameter| parameter.param_type.clone())
            .or_else(|| local_type(name))
    })
}

pub(super) fn argument_identity_scoped(
    call: Node,
    source: &[u8],
    from: &Symbol,
    mut local_type: impl FnMut(&str) -> Option<Option<String>>,
) -> Option<String> {
    argument_identity_from(call, source, |name| match local_type(name) {
        Some(known) => known,
        None => from
            .parameters
            .iter()
            .find(|parameter| parameter.name == name)
            .and_then(|parameter| parameter.param_type.clone()),
    })
}

fn argument_identity_from(
    call: Node,
    source: &[u8],
    mut local_type: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    let arguments = call.child_by_field_name("arguments")?;
    let mut cursor = arguments.walk();
    let mut types = Vec::new();
    for argument in arguments.named_children(&mut cursor) {
        let text = argument.utf8_text(source).ok()?;
        let ty = match argument.kind() {
            "line_comment" | "block_comment" => continue,
            "string_literal" => "String".to_string(),
            "character_literal" => "char".to_string(),
            "true" | "false" => "boolean".to_string(),
            "decimal_integer_literal"
            | "hex_integer_literal"
            | "octal_integer_literal"
            | "binary_integer_literal" => if text.ends_with(['l', 'L']) {
                "long"
            } else {
                "int"
            }
            .to_string(),
            "decimal_floating_point_literal" | "hex_floating_point_literal" => {
                if text.ends_with(['f', 'F']) {
                    "float"
                } else {
                    "double"
                }
                .to_string()
            }
            "identifier" => local_type(text)?,
            "object_creation_expression" => argument
                .child_by_field_name("type")?
                .utf8_text(source)
                .ok()?
                .to_string(),
            _ => return None,
        };
        types.push(
            ty.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
        );
    }
    Some(format!("({})", types.join(",")))
}

/// Typed evidence complements, but never replaces, the canonical source identity.
/// Java-shaped adapters supply their own nominal-name qualification policy.
pub fn source_signature(
    symbol: &Symbol,
    node: Node<'_>,
    source: &[u8],
    mut qualify: impl FnMut(&str) -> String,
) -> rgctl_plugin_api::CallableSignature {
    use rgctl_plugin_api::{CallableSignature, SignatureParameter};
    let owner = format!(
        "{}\u{1f}{}",
        symbol.qualified_name.as_deref().unwrap_or(&symbol.name),
        symbol.identity_discriminator_str().unwrap_or("")
    );
    let type_parameters = source_type_parameters(node, source, &owner, &mut qualify);
    let mut owner_type_parameters = Vec::new();
    let mut parent = node.parent();
    for _ in 0..2048 {
        let Some(ancestor) = parent else {
            break;
        };
        if matches!(
            ancestor.kind(),
            "class_declaration"
                | "interface_declaration"
                | "record_declaration"
                | "enum_declaration"
                | "trait_declaration"
        ) {
            let name = ancestor
                .child_by_field_name("name")
                .and_then(|name| name.utf8_text(source).ok())
                .unwrap_or("<owner>");
            let enclosing = symbol
                .qualified_name
                .as_deref()
                .and_then(|qualified| qualified.rsplit_once('.').map(|(owner, _)| owner))
                .unwrap_or(name);
            let class_owner = enclosing
                .rmatch_indices(name)
                .find(|(idx, _)| *idx > 0 && enclosing.as_bytes()[*idx - 1] == b'.')
                .map(|(idx, _)| &enclosing[..idx + name.len()])
                .unwrap_or(enclosing);
            owner_type_parameters.extend(source_type_parameters(
                ancestor,
                source,
                class_owner,
                &mut qualify,
            ));
        }
        parent = ancestor.parent();
    }
    // Inner callable parameters shadow same-spelled owner parameters.
    let scope: Vec<_> = if type_parameters.is_empty() && owner_type_parameters.is_empty() {
        Vec::new()
    } else {
        let mut seen = std::collections::HashSet::with_capacity(
            type_parameters.len() + owner_type_parameters.len(),
        );
        type_parameters
            .iter()
            .chain(&owner_type_parameters)
            .filter(|parameter| seen.insert(parameter.name.as_ref()))
            .cloned()
            .collect()
    };
    let parameter_owner = if node.kind() == "compact_constructor_declaration" {
        enclosing_type(node).unwrap_or(node)
    } else {
        node
    };
    let parameters = parameter_owner.child_by_field_name("parameters");
    let mut result = CallableSignature {
        type_parameters,
        owner_type_parameters,
        ..Default::default()
    };
    if let Some(parameters) = parameters {
        let mut cursor = parameters.walk();
        for parameter in parameters.named_children(&mut cursor) {
            if !matches!(parameter.kind(), "formal_parameter" | "spread_parameter") {
                continue;
            }
            let variadic = parameter.kind() == "spread_parameter";
            let mut cursor = parameter.walk();
            let ty = parameter.child_by_field_name("type").or_else(|| {
                parameter.named_children(&mut cursor).find(|child| {
                    !matches!(
                        child.kind(),
                        "modifiers" | "variable_declarator" | "annotation" | "marker_annotation"
                    )
                })
            });
            let name = parameter
                .child_by_field_name("name")
                .or_else(|| {
                    let mut cursor = parameter.walk();
                    parameter
                        .named_children(&mut cursor)
                        .find(|child| child.kind() == "variable_declarator")
                        .and_then(|declarator| declarator.child_by_field_name("name"))
                })
                .and_then(|name| name.utf8_text(source).ok())
                .map(Into::into);
            let ty = ty.and_then(|ty| ty.utf8_text(source).ok()).map(|raw| {
                let mut raw = raw.to_owned();
                if let Some(dimensions) = parameter
                    .child_by_field_name("dimensions")
                    .and_then(|dimensions| dimensions.utf8_text(source).ok())
                {
                    raw.push_str(dimensions);
                }
                if variadic {
                    raw.push_str("[]");
                }
                type_evidence(&raw, &scope, &mut qualify)
            });
            result.parameters.push(SignatureParameter {
                name,
                ty,
                variadic,
                ..Default::default()
            });
        }
    }
    result.return_type = node
        .child_by_field_name("type")
        .and_then(|ty| ty.utf8_text(source).ok())
        .map(|raw| type_evidence(raw, &scope, &mut qualify));
    // Missing syntax is unknown evidence, never an empty invented nominal type.
    if node.kind() == "lambda_expression" && result.parameters.is_empty() {
        result.return_type = None;
    }
    result
}

fn source_type_parameters(
    node: Node<'_>,
    source: &[u8],
    owner: &str,
    qualify: &mut impl FnMut(&str) -> String,
) -> Vec<rgctl_plugin_api::SignatureTypeParameter> {
    let Some(parameters) = node.child_by_field_name("type_parameters") else {
        return Vec::new();
    };
    let mut cursor = parameters.walk();
    parameters
        .named_children(&mut cursor)
        .filter(|parameter| parameter.kind() == "type_parameter")
        .filter_map(|parameter| {
            let mut cursor = parameter.walk();
            let name = parameter
                .child_by_field_name("name")
                .or_else(|| {
                    parameter
                        .named_children(&mut cursor)
                        .find(|child| matches!(child.kind(), "type_identifier" | "identifier"))
                })?
                .utf8_text(source)
                .ok()?;
            let mut bounds = Vec::new();
            let mut cursor = parameter.walk();
            for bound in parameter
                .named_children(&mut cursor)
                .filter(|child| matches!(child.kind(), "type_bound" | "type_bounds"))
            {
                let mut cursor = bound.walk();
                for ty in bound.named_children(&mut cursor) {
                    if let Ok(raw) = ty.utf8_text(source) {
                        bounds.push(qualify(raw).into_boxed_str());
                    }
                }
            }
            Some(rgctl_plugin_api::SignatureTypeParameter {
                name: name.into(),
                owner: owner.into(),
                bounds,
            })
        })
        .collect()
}

fn type_evidence(
    raw: &str,
    scope: &[rgctl_plugin_api::SignatureTypeParameter],
    qualify: &mut impl FnMut(&str) -> String,
) -> rgctl_plugin_api::TypeEvidence {
    let mut spelling = String::with_capacity(raw.len());
    let mut word = String::new();
    let flush =
        |word: &mut String, spelling: &mut String, qualify: &mut dyn FnMut(&str) -> String| {
            if word.is_empty() {
                return;
            }
            if scope
                .iter()
                .any(|parameter| parameter.name.as_ref() == word.as_str())
                || matches!(word.as_str(), "extends" | "super")
            {
                spelling.push_str(word);
            } else {
                spelling.push_str(&qualify(word));
            }
            word.clear();
        };
    for ch in raw.chars() {
        if ch.is_alphanumeric() || matches!(ch, '_' | '$' | '.') {
            word.push(ch);
        } else {
            flush(&mut word, &mut spelling, qualify);
            spelling.push(ch);
        }
    }
    flush(&mut word, &mut spelling, qualify);
    rgctl_plugin_api::TypeEvidence::in_scope(spelling, scope)
}

/// Argument evidence is obtained at the existing call visit. The local-type
/// lookup is the adapter's per-file lexical index, never an ancestor search.
pub fn source_call_signature(
    call: Node<'_>,
    source: &[u8],
    caller: &Symbol,
    mut local_type: impl FnMut(&str) -> Option<String>,
    mut qualify: impl FnMut(&str) -> String,
) -> rgctl_plugin_api::CallSignature {
    use rgctl_plugin_api::{CallSignature, SignatureArgument, TypeEvidence};
    let scope: Vec<_> = caller
        .callable_signature
        .as_deref()
        .filter(|s| !s.type_parameters.is_empty() || !s.owner_type_parameters.is_empty())
        .map(|signature| {
            signature
                .type_parameters
                .iter()
                .chain(&signature.owner_type_parameters)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut result = CallSignature::default();
    if let Some(arguments) = call.child_by_field_name("arguments") {
        let mut cursor = arguments.walk();
        for argument in arguments.named_children(&mut cursor).filter(|argument| {
            !matches!(
                argument.kind(),
                "comment" | "line_comment" | "block_comment"
            )
        }) {
            let raw = argument.utf8_text(source).unwrap_or("");
            let ty = match argument.kind() {
                "string_literal" => Some(TypeEvidence::named("java.lang.String")),
                "character_literal" => Some(TypeEvidence::named("char")),
                "true" | "false" | "boolean_literal" => Some(TypeEvidence::named("boolean")),
                "decimal_integer_literal"
                | "hex_integer_literal"
                | "octal_integer_literal"
                | "binary_integer_literal" => {
                    Some(TypeEvidence::named(if raw.ends_with(['l', 'L']) {
                        "long"
                    } else {
                        "int"
                    }))
                }
                "decimal_floating_point_literal" | "hex_floating_point_literal" => {
                    Some(TypeEvidence::named(if raw.ends_with(['f', 'F']) {
                        "float"
                    } else {
                        "double"
                    }))
                }
                "identifier" => {
                    local_type(raw).map(|raw| type_evidence(&raw, &scope, &mut qualify))
                }
                "object_creation_expression" | "array_creation_expression" | "cast_expression" => {
                    argument
                        .child_by_field_name("type")
                        .and_then(|ty| ty.utf8_text(source).ok())
                        .map(|raw| {
                            let mut raw = raw.to_owned();
                            if argument.kind() == "array_creation_expression" {
                                let mut cursor = argument.walk();
                                let dimensions: usize = argument
                                    .named_children(&mut cursor)
                                    .map(|child| match child.kind() {
                                        "dimensions_expr" => 1,
                                        "dimensions" => child.utf8_text(source).map_or(0, |raw| {
                                            raw.bytes().filter(|&byte| byte == b'[').count()
                                        }),
                                        _ => 0,
                                    })
                                    .sum();
                                for _ in 0..dimensions {
                                    raw.push_str("[]");
                                }
                            }
                            type_evidence(&raw, &scope, &mut qualify)
                        })
                }
                _ => None,
            };
            result.arguments.push(SignatureArgument {
                ty,
                ..Default::default()
            });
        }
    }
    if let Some(arguments) = call.child_by_field_name("type_arguments") {
        let mut cursor = arguments.walk();
        result.type_arguments = Some(
            arguments
                .named_children(&mut cursor)
                .filter_map(|argument| argument.utf8_text(source).ok())
                .map(|raw| type_evidence(raw, &scope, &mut qualify))
                .collect(),
        );
    }
    result
}
