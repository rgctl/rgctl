//! HCL source ownership and declaration identity, separate from Terraform lookup.
use rgctl_plugin_api::{
    CallNamespace, Error, LanguageSemantics, QualifiedNameOrigin, Result, SymbolType,
    no_additional_bindings,
};
use std::collections::HashMap;
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 3,
    ..LanguageSemantics::new(
        "hcl",
        CallNamespace::Structural,
        true,
        no_additional_bindings,
    )
};

pub(crate) struct SourceBlock {
    pub block_type: String,
    pub name: String,
    pub qualified_name: String,
    pub origin: QualifiedNameOrigin,
    pub symbol_type: SymbolType,
}

/// Counters are file-local and keyed by the immediate source owner and header.
/// Matching unnamed siblings necessarily retain source-order identity; positions
/// and body hashes never participate. Unrelated siblings do not advance a family.
#[derive(Default)]
pub(crate) struct SourceOwners {
    occurrences: HashMap<(Option<usize>, String), usize>,
}

impl SourceOwners {
    pub fn declaration(
        &mut self,
        node: Node<'_>,
        source: &[u8],
        owner: Option<(usize, &str)>,
    ) -> Result<Option<SourceBlock>> {
        let Some((block_type, labels)) = block_header(node, source) else {
            return Ok(None);
        };
        let symbol_type = match block_type.as_str() {
            "variable" | "output" => SymbolType::Variable,
            "resource" | "data" => SymbolType::Struct,
            _ => SymbolType::Module,
        };
        let mut name = block_type.clone();
        let mut family = encode_component(&block_type);
        for label in labels {
            name.push('.');
            name.push_str(&label);
            family.push('.');
            family.push_str(&encode_component(&label));
        }
        // A provider alias is semantic header information even though Terraform
        // spells it as an immediate attribute. Inspect no nested block/body values.
        if block_type == "provider" {
            if let Some(alias) = provider_alias(node, source) {
                family.push_str("::@alias[");
                family.push_str(&encode_component(&alias));
                family.push(']');
            }
        }
        let count = self
            .occurrences
            .entry((owner.map(|(index, _)| index), family.clone()))
            .or_default();
        *count = count
            .checked_add(1)
            .ok_or_else(|| Error::PluginError("HCL source occurrence overflow".to_owned()))?;
        let mut qualified_name = match owner {
            Some((_, prefix)) => format!("{prefix}::{family}"),
            None => family,
        };
        if *count > 1 {
            qualified_name.push_str("::@occ[");
            qualified_name.push_str(&count.to_string());
            qualified_name.push(']');
        }
        let origin = if owner.is_some() || qualified_name != name {
            QualifiedNameOrigin::Lexical
        } else {
            QualifiedNameOrigin::Native
        };
        Ok(Some(SourceBlock {
            block_type,
            name,
            qualified_name,
            origin,
            symbol_type,
        }))
    }
}

/// Decode source labels before encoding QN components, so equivalent HCL escapes
/// name the same value. No Unicode normalization changes user identifiers.
fn literal_value(text: &str) -> Option<String> {
    let content = text.strip_prefix('"')?.strip_suffix('"')?;
    let mut value = String::with_capacity(content.len());
    let mut chars = content.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next()? {
                'n' => value.push('\n'),
                'r' => value.push('\r'),
                't' => value.push('\t'),
                '"' => value.push('"'),
                '\\' => value.push('\\'),
                escape @ ('u' | 'U') => {
                    let mut codepoint = 0_u32;
                    for _ in 0..if escape == 'u' { 4 } else { 8 } {
                        codepoint = codepoint.checked_mul(16)? + chars.next()?.to_digit(16)?;
                    }
                    value.push(char::from_u32(codepoint)?);
                }
                _ => return None,
            },
            '$' if chars.as_str().starts_with("${") => {
                let _ = chars.next();
                value.push('$');
            }
            '%' if chars.as_str().starts_with("%{") => {
                let _ = chars.next();
                value.push('%');
            }
            '"' => return None,
            _ => value.push(ch),
        }
    }
    Some(value)
}

fn block_header(node: Node<'_>, source: &[u8]) -> Option<(String, Vec<String>)> {
    let mut block_type = None;
    let mut labels = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "identifier" if block_type.is_none() => {
                block_type = Some(child.utf8_text(source).ok()?.to_owned());
            }
            "identifier" => labels.push(child.utf8_text(source).ok()?.to_owned()),
            "string_lit" => labels.push(literal_value(child.utf8_text(source).ok()?)?),
            "block_start" => break,
            _ => {}
        }
    }
    Some((block_type?, labels))
}

fn provider_alias(node: Node<'_>, source: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    let body = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "body")?;
    let mut body_cursor = body.walk();
    let mut alias = None;
    let mut seen = false;
    for attribute in body.named_children(&mut body_cursor) {
        if attribute.kind() != "attribute" {
            continue;
        }
        let mut attribute_cursor = attribute.walk();
        let mut parts = attribute.named_children(&mut attribute_cursor);
        let Some(name) = parts.find(|child| child.kind() == "identifier") else {
            continue;
        };
        if name.utf8_text(source).ok()? != "alias" {
            continue;
        }
        // Duplicate/computed aliases are not a known logical provider address.
        if seen {
            return None;
        }
        seen = true;
        let Some(mut value) = parts.find(|child| child.kind() == "expression") else {
            continue;
        };
        while matches!(value.kind(), "expression" | "literal_value")
            && value.named_child_count() == 1
        {
            let Some(child) = value.named_child(0) else {
                break;
            };
            value = child;
        }
        if value.kind() == "string_lit" {
            alias = value.utf8_text(source).ok().and_then(literal_value);
        }
    }
    alias
}

/// Literal components cannot impersonate generated `::@alias[...]` / `::@occ[...]`
/// path segments. Escaping '%' makes the encoding injective, including '%2E'.
fn encode_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_ascii() && !ch.is_ascii_alphanumeric() && !matches!(ch, '_' | '-') {
            let byte = ch as u8;
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 15) as usize] as char);
        } else {
            encoded.push(ch);
        }
    }
    encoded
}

/// Terraform traversal namespaces are independent of source block ownership.
/// Local iteration variables take precedence over the reserved root spelling.
pub(crate) fn observe_traversal_bindings<'s>(
    node: Node<'_>,
    source: &'s [u8],
    bindings: &mut rgctl_plugin_api::LexicalCallTargets<'s>,
) {
    if node.kind() == "for_intro" {
        let Some(parent) = node.parent() else { return };
        for name in node.named_children(&mut node.walk()) {
            if name.kind() == "identifier" {
                bindings.bind_value_in_range(
                    name,
                    name,
                    source,
                    node.end_byte(),
                    parent.end_byte(),
                );
            }
        }
    } else if node.kind() == "block" {
        // A Terraform dynamic block's iterator is visible in content and labels,
        // while its for_each expression still uses the enclosing namespace.
        let Some((kind, labels)) = block_header(node, source) else {
            return;
        };
        if kind != "dynamic" {
            return;
        }
        // Only these names can hide a Terraform traversal namespace. Static
        // spellings also handle escaped source labels without borrowing decoding buffers.
        let default = labels.first().and_then(|name| match name.as_str() {
            "var" => Some("var"),
            "data" => Some("data"),
            "module" => Some("module"),
            _ => None,
        });
        let Some(body) = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "body")
        else {
            return;
        };
        let mut iterator = None;
        for attribute in body.named_children(&mut body.walk()) {
            if attribute.kind() != "attribute" {
                continue;
            }
            let mut cursor = attribute.walk();
            let mut parts = attribute.named_children(&mut cursor);
            let Some(name) = parts.find(|child| child.kind() == "identifier") else {
                continue;
            };
            if name.utf8_text(source).ok() != Some("iterator") {
                continue;
            }
            let Some(expression) = parts.find(|child| child.kind() == "expression") else {
                continue;
            };
            let Some(variable) = expression
                .named_child(0)
                .filter(|child| child.kind() == "variable_expr")
            else {
                return;
            };
            iterator = variable
                .named_child(0)
                .filter(|child| child.kind() == "identifier");
        }
        // Literal label nodes cannot be passed as identifier binders. Resolve the
        // default iterator to the actual source label token through explicit name ranges.
        let default_node = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "string_lit");
        for child in body.named_children(&mut body.walk()) {
            let attribute_name = (child.kind() == "attribute")
                .then(|| {
                    child
                        .named_children(&mut child.walk())
                        .find(|part| part.kind() == "identifier")
                })
                .flatten()
                .and_then(|name| name.utf8_text(source).ok());
            if matches!(attribute_name, Some("for_each" | "iterator")) {
                continue;
            }
            if let Some(name) = iterator {
                bindings.bind_value_in_range(
                    name,
                    name,
                    source,
                    child.start_byte(),
                    child.end_byte(),
                );
            } else if let Some((default, name)) = default.zip(default_node) {
                // Bind the identifier content, excluding the source quotes.
                // This uses the named-value API because a string label is not an identifier AST node.
                bindings.bind_value_name_in_range(
                    default,
                    name,
                    child.start_byte(),
                    child.end_byte(),
                );
            }
        }
    }
}

pub(crate) fn traversal_reference(
    node: Node<'_>,
    source: &[u8],
    owner: &str,
    directory: &str,
    file: &str,
    locals: &rgctl_plugin_api::BindingVisibility<'_>,
) -> Option<rgctl_plugin_api::Relation> {
    let root = node.named_child(0)?;
    let name = root.utf8_text(source).ok()?;
    if locals.contains(name, root.start_byte()) {
        return None;
    }
    let (namespace, count) = match name {
        "var" => ("variable", 1),
        "data" => ("data", 2),
        "module" => ("module", 1),
        _ => return None,
    };
    let mut target = namespace.to_owned();
    let mut attribute = node;
    for _ in 0..count {
        attribute = attribute.next_named_sibling()?;
        if attribute.kind() != "get_attr" {
            return None;
        }
        let identifier = attribute.named_child(0)?;
        if identifier.kind() != "identifier" {
            return None;
        }
        target.push('.');
        target.push_str(&encode_component(identifier.utf8_text(source).ok()?));
    }
    Some(rgctl_plugin_api::Relation {
        from: owner.to_owned(),
        to: target.clone(),
        relation_type: rgctl_plugin_api::RelationType::References,
        location: rgctl_plugin_api::SourceLocation {
            file: file.to_owned(),
            start_line: node.start_position().row + 1,
            start_column: node.start_position().column,
            end_line: attribute.end_position().row + 1,
            end_column: attribute.end_position().column,
        },
        to_qualified_hint: Some(format!("{directory}.{target}")),
        to_qualified_hint_origin: QualifiedNameOrigin::Package,
        language: Some("hcl".into()),
        ..Default::default()
    })
}
