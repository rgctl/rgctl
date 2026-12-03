//! puppet ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 5,
    ..LanguageSemantics::new(
        "puppet",
        CallNamespace::NamedCallables,
        true,
        no_additional_bindings,
    )
};

/// Identify the function named by an explicit invocation. Inspect only its
/// callee head: an identifier in the argument list cannot supply a target.
/// Dot syntax names the same function as a bare call and supplies the left
/// expression as its implicit first argument; it is not receiver dispatch.
pub(crate) fn function_name(node: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    let mut head = node
        .named_children(&mut cursor)
        .find(|child| !child.is_extra())?;
    for _ in 0..2048 {
        match head.kind() {
            "identifier" | "class_identifier" => {
                let name = head.utf8_text(source).ok()?;
                return (!name.starts_with('$')).then(|| name.to_owned());
            }
            "expression" | "parenthesized_expression" => {
                let mut cursor = head.walk();
                let mut children = head
                    .named_children(&mut cursor)
                    .filter(|child| !child.is_extra());
                let inner = children.next()?;
                if children.next().is_some() {
                    return None;
                }
                head = inner;
            }
            "field_expression" => {
                let mut cursor = head.walk();
                head = head
                    .named_children(&mut cursor)
                    .filter(|child| !child.is_extra())
                    .last()?;
                if !matches!(head.kind(), "identifier" | "class_identifier") {
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}

/// Bare Puppet declarations retain file-qualified graph identities. Preserve
/// that identity when the actual source spelling proves a global function;
/// namespaced homonyms and synthetic class CFG hosts are not candidates.
pub(crate) fn bind_global_functions(
    symbols: &[rgctl_plugin_api::Symbol],
    relations: &mut [rgctl_plugin_api::Relation],
) {
    use rgctl_plugin_api::{CallBinding, RelationType, SymbolType};
    let mut globals = std::collections::HashMap::new();
    for symbol in symbols {
        if symbol.symbol_type != SymbolType::Function
            || symbol.name.contains("::")
            || symbol
                .qualified_name
                .as_deref()
                .is_some_and(|name| name.starts_with("cfg:"))
        {
            continue;
        }
        globals
            .entry(symbol.name.as_str())
            .and_modify(|candidate| *candidate = None)
            .or_insert(Some(symbol));
    }
    for relation in relations {
        if relation.relation_type != RelationType::Calls
            || relation.call_binding != CallBinding::Named
            || relation.to.contains("::")
        {
            continue;
        }
        let Some(Some(target)) = globals.get(relation.to.as_str()) else {
            continue;
        };
        relation.to_qualified_hint = target.qualified_name.clone();
        relation.to_qualified_hint_origin = target.qualified_name_origin;
        relation.call_binding = CallBinding::Qualified;
    }
}

/// Resource identity is the declared type and title, not a statement ordinal.
pub(crate) fn resource_name(resource_type: &str, title: &str) -> String {
    format!("{}[{title}]", resource_type.to_ascii_lowercase())
}

/// Anonymous source declarations use a stable ordinal within their callable
/// owner, independent of whitespace and unrelated named declarations.
pub(crate) fn lambda_name(owner: &str, ordinal: usize) -> (String, String) {
    let name = format!("lambda[{ordinal}]");
    let qualified = format!("{owner}::{name}");
    (name, qualified)
}

/// Decode only source-proven literal resource titles. Variable interpolation and
/// compound expressions cannot name a particular catalog entry statically.
pub(crate) fn literal_title(mut node: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    for _ in 0..2048 {
        if node.kind() != "expression" {
            break;
        }
        let mut cursor = node.walk();
        let mut children = node
            .named_children(&mut cursor)
            .filter(|child| !child.is_extra());
        node = children.next()?;
        if children.next().is_some() {
            return None;
        }
    }
    let text = node.utf8_text(source).ok()?;
    if node.kind() == "identifier" {
        return text
            .chars()
            .next()
            .is_some_and(char::is_lowercase)
            .then(|| text.to_owned());
    }
    if node.kind() != "string" || node.has_error() {
        return None;
    }
    if node
        .named_children(&mut node.walk())
        .any(|child| matches!(child.kind(), "variable" | "interpolation"))
    {
        return None;
    }
    let quote = text.chars().next()?;
    if !matches!(quote, '\'' | '"') || !text.ends_with(quote) {
        return None;
    }
    let mut decoded = String::with_capacity(text.len().saturating_sub(2));
    let mut chars = text.get(1..text.len().checked_sub(1)?)?.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            if quote == '"' && ch == '$' {
                return None;
            }
            decoded.push(ch);
            continue;
        }
        let escaped = chars.next()?;
        if quote == '\'' {
            if !matches!(escaped, '\\' | '\'') {
                decoded.push('\\');
            }
            decoded.push(escaped);
            continue;
        }
        match escaped {
            '\\' | '\'' | '"' | '$' => decoded.push(escaped),
            'n' => decoded.push('\n'),
            'r' => decoded.push('\r'),
            't' => decoded.push('\t'),
            's' => decoded.push(' '),
            'u' => {
                let mut codepoint = 0u32;
                if chars.peek() == Some(&'{') {
                    chars.next();
                    let mut digits = 0;
                    loop {
                        let digit = chars.next()?;
                        if digit == '}' {
                            break;
                        }
                        digits += 1;
                        if digits > 6 {
                            return None;
                        }
                        codepoint = codepoint
                            .checked_mul(16)?
                            .checked_add(digit.to_digit(16)?)?;
                    }
                    if digits < 2 {
                        return None;
                    }
                } else {
                    for _ in 0..4 {
                        codepoint = codepoint
                            .checked_mul(16)?
                            .checked_add(chars.next()?.to_digit(16)?)?;
                    }
                }
                decoded.push(char::from_u32(codepoint)?);
            }
            _ => {
                // Puppet warns about unknown double-quoted escapes and retains
                // the backslash; single-quoted strings do so without a warning.
                decoded.push('\\');
                decoded.push(escaped);
            }
        }
    }
    Some(decoded)
}

/// A nested reference head is attribute access, not another catalog resource.
/// Emit independent proven titles from a literal multi-resource reference.
pub(crate) fn resource_references(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    mut emit: impl FnMut(String),
) {
    let mut cursor = node.walk();
    let mut children = node
        .named_children(&mut cursor)
        .filter(|child| !child.is_extra());
    let Some(head) = children
        .next()
        .filter(|head| matches!(head.kind(), "identifier" | "class_identifier"))
    else {
        return;
    };
    let Ok(resource_type) = head.utf8_text(source) else {
        return;
    };
    // `$::facts[...]` shares the qualified-head production but is a value
    // lookup. Only a literal type spelling can identify a catalog entry.
    if resource_type.starts_with('$') || head.has_error() {
        return;
    }
    // These parameterized data types share the resource-reference grammar
    // production. Their parameters do not identify resource declarations.
    if matches!(
        resource_type.to_ascii_lowercase().as_str(),
        "array"
            | "hash"
            | "string"
            | "integer"
            | "float"
            | "numeric"
            | "boolean"
            | "optional"
            | "variant"
            | "struct"
            | "tuple"
            | "enum"
            | "pattern"
            | "sensitive"
            | "callable"
            | "type"
            | "resource"
            | "catalogentry"
            | "class"
    ) {
        return;
    }
    for title in children {
        if let Some(title) = literal_title(title, source) {
            emit(resource_name(resource_type, &title));
        }
    }
}

/// Source-proven resource roles for this file. Qualified type aliases and
/// unavailable types must not turn into fabricated catalog-resource stubs.
pub(crate) struct ResourceTypes {
    resources: std::collections::HashSet<String>,
    aliases: std::collections::HashSet<String>,
}
impl ResourceTypes {
    pub(crate) fn new(symbols: &[rgctl_plugin_api::Symbol]) -> Self {
        use rgctl_plugin_api::SymbolType;
        let mut result = Self {
            resources: Default::default(),
            aliases: Default::default(),
        };
        for symbol in symbols {
            match symbol.symbol_type {
                SymbolType::PuppetDefinedType => {
                    result.resources.insert(symbol.name.to_ascii_lowercase());
                }
                SymbolType::PuppetResource => {
                    if let Some((name, _)) = symbol
                        .name
                        .strip_prefix("$dynamic$")
                        .unwrap_or(&symbol.name)
                        .split_once('[')
                    {
                        result.resources.insert(name.to_ascii_lowercase());
                    }
                }
                SymbolType::TypeAlias => {
                    result.aliases.insert(symbol.name.to_ascii_lowercase());
                }
                _ => {}
            }
        }
        result
    }

    pub(crate) fn retain(&self, relation: &rgctl_plugin_api::Relation) -> bool {
        if relation.relation_type != rgctl_plugin_api::RelationType::References
            || relation.to_type_hint.as_deref() != Some("puppetresource")
        {
            return true;
        }
        let target = relation
            .to_qualified_hint
            .as_deref()
            .unwrap_or(&relation.to);
        let Some((resource_type, _)) = target.split_once('[') else {
            return true;
        };
        !self.aliases.contains(resource_type)
            && (!resource_type.contains("::") || self.resources.contains(resource_type))
    }
}
