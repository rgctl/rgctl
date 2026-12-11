//! elixir ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 5,
    signature_matcher: Some(match_signature),
    ..LanguageSemantics::new(
        "elixir",
        CallNamespace::NamedCallables,
        true,
        no_additional_bindings,
    )
};

// Import visibility is established once at the declaration during extraction;
// call resolution uses the resulting per-file interval index, never AST parents.
fn binding_scope(node: tree_sitter::Node<'_>) -> Option<(u32, u32)> {
    let mut parent = node.parent();
    while let Some(scope) = parent {
        if matches!(
            scope.kind(),
            "source_file"
                | "program"
                | "compilation_unit"
                | "translation_unit"
                | "namespace_definition"
                | "namespace_declaration"
                | "file_scoped_namespace_declaration"
                | "declaration_list"
                | "field_declaration_list"
                | "template_body"
                | "class_body"
                | "block"
                | "compound_statement"
                | "do_block"
        ) {
            return Some((
                u32::try_from(node.end_byte()).ok()?,
                u32::try_from(scope.end_byte()).ok()?,
            ));
        }
        parent = scope.parent();
    }
    None
}

pub(crate) fn import_binding(
    node: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<Box<rgctl_plugin_api::ImportBinding>> {
    let text = node.utf8_text(source).ok()?.trim().strip_prefix("alias ")?;
    let (target, options) = text.split_once(',').unwrap_or((text, ""));
    let target = target.trim();
    if target.is_empty() || target.contains('{') {
        return None;
    }
    let local = options
        .split_once("as:")
        .map(|(_, alias)| alias.trim())
        .unwrap_or_else(|| target.rsplit('.').next().unwrap_or(target));
    if local.is_empty() || local.contains(',') {
        return None;
    }
    Some(Box::new(rgctl_plugin_api::ImportBinding {
        local: local.into(),
        target: target.into(),
        module: Some(target.into()),
        scope: binding_scope(node),
        ..Default::default()
    }))
}

/// Preserve the actual source callee before generic receiver inference can replace
/// it. Both the import and lexical value lookups are indexed once per file.
pub(crate) fn import_call(
    index: &rgctl_plugin_api::ImportCallIndex<'_>,
    visibility: &rgctl_plugin_api::BindingVisibility,
    node: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<rgctl_plugin_api::ImportCall> {
    let callee = node
        .child_by_field_name("function")
        .or_else(|| node.child_by_field_name("name"))
        .or_else(|| node.named_child(0))?;
    let text = callee.utf8_text(source).ok()?.trim();
    let text = text.trim_start_matches(".");
    let (local, member) = text
        .split_once(".")
        .map_or((text, None), |(local, member)| {
            (local.trim(), Some(member.trim()))
        });
    let at = u32::try_from(node.start_byte()).ok()?;
    if visibility.binding_at(local, node.start_byte()).is_some() {
        return None;
    }
    index.select(local, member, at)
}

/// Stable source declaration owner for binding identity; visibility coordinates
/// are deliberately excluded. Canonical overload facets distinguish callables.
pub(crate) fn import_scope_owner(ctx: &rgctl_plugin_api::SinglePassCtx) -> Option<Box<str>> {
    let frame = [
        ctx.scopes.current_function(),
        ctx.scopes.current_type(),
        ctx.scopes.current_module(),
    ]
    .into_iter()
    .flatten()
    .max_by_key(|frame| frame.depth)?;
    if frame.qualified_prefix.is_empty() {
        return None;
    }
    let mut owner = frame.qualified_prefix.clone();
    if let Some(symbol) = frame.symbol_idx.and_then(|index| ctx.symbols.get(index)) {
        if let Some(namespace) = symbol.resolution_namespace.as_deref() {
            if !owner
                .strip_prefix(namespace)
                .is_some_and(|suffix| suffix.starts_with('.'))
            {
                owner = format!("{namespace}.{owner}");
            }
        }
        if let Some(identity) = symbol
            .identity_discriminator_str()
            .filter(|identity| !identity.is_empty())
        {
            owner.push('\u{1f}');
            owner.push_str(identity);
        }
    }
    Some(owner.into_boxed_str())
}

/// An explicit only-list contributes one real source import binding per member.
/// The directive's existing module node remains; these nodes are its written
/// keyword specifications, never synthesized callable declarations.
pub(crate) fn only_symbols(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    module: &str,
    file: &str,
    owner: Option<Box<str>>,
) -> Vec<rgctl_plugin_api::Symbol> {
    use rgctl_plugin_api::{ImportBinding, Symbol, SymbolType};
    let mut result = Vec::new();
    if module.chars().any(char::is_whitespace) {
        return result;
    }
    let mut cursor = node.walk();
    let Some(arguments) = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "arguments")
    else {
        return result;
    };
    let mut cursor = arguments.walk();
    for options in arguments
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "keywords")
    {
        let mut cursor = options.walk();
        for option in options
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "pair")
        {
            let Some(key) = option
                .child_by_field_name("key")
                .and_then(|key| key.utf8_text(source).ok())
            else {
                continue;
            };
            if key.trim().trim_end_matches(':') != "only" {
                continue;
            }
            let Some(list) = option
                .child_by_field_name("value")
                .filter(|value| value.kind() == "list")
            else {
                continue;
            };
            let mut cursor = list.walk();
            let mut entries: Vec<_> = list.named_children(&mut cursor).collect();
            while let Some(entry) = entries.pop() {
                if entry.kind() == "keywords" {
                    let mut cursor = entry.walk();
                    entries.extend(entry.named_children(&mut cursor));
                    continue;
                }
                if entry.kind() != "pair" {
                    continue;
                }
                let Some(key) = entry.child_by_field_name("key") else {
                    continue;
                };
                let Some(name) = key
                    .utf8_text(source)
                    .ok()
                    .map(|name| name.trim().trim_end_matches(':'))
                else {
                    continue;
                };
                let Some(value) = entry
                    .child_by_field_name("value")
                    .filter(|value| value.kind() == "integer")
                else {
                    continue;
                };
                let Some(raw) = value.utf8_text(source).ok() else {
                    continue;
                };
                let raw = raw.replace('_', "");
                let (digits, radix) = if let Some(raw) = raw.strip_prefix("0x") {
                    (raw, 16)
                } else if let Some(raw) = raw.strip_prefix("0o") {
                    (raw, 8)
                } else if let Some(raw) = raw.strip_prefix("0b") {
                    (raw, 2)
                } else {
                    (raw.as_str(), 10)
                };
                let Ok(arity) = u16::from_str_radix(digits, radix) else {
                    continue;
                };
                if name.is_empty() {
                    continue;
                }
                let target = format!("{module}.{name}");
                let mut symbol = Symbol {
                    name: name.to_owned(),
                    symbol_type: SymbolType::Import,
                    qualified_name: Some(target.clone()),
                    import_binding: Some(Box::new(ImportBinding {
                        local: name.into(),
                        target: target.into_boxed_str(),
                        module: Some(module.into()),
                        imported: Some(name.into()),
                        arity: Some(arity),
                        scope: binding_scope(node),
                        scope_owner: owner.clone(),
                        ..Default::default()
                    })),
                    location: rgctl_plugin_helpers::node_to_location(entry, file),
                    language: Some(std::borrow::Cow::Borrowed("elixir")),
                    ..Default::default()
                };
                rgctl_plugin_helpers::record_symbol_spans(&mut symbol, entry, None);
                if let (Ok(relative), Ok(length)) = (
                    u32::try_from(key.start_byte() - entry.start_byte()),
                    u32::try_from(name.len()),
                ) {
                    if let (Ok(relative), Ok(length)) =
                        (u16::try_from(relative), u16::try_from(length))
                    {
                        symbol.name_rel_offset = Some(relative);
                        symbol.name_token_len = Some(length);
                    } else {
                        symbol.name_span_overflow = Some((relative, length));
                    }
                }
                result.push(symbol);
            }
        }
    }
    result
}

/// Local named functions and imported functions occupy an arity-qualified
/// callable namespace. Callback variables require dot-call syntax in Elixir.
pub(crate) struct OnlyCalls<'a> {
    imports: rgctl_plugin_api::ImportArityCallIndex<'a>,
    locals: std::collections::HashMap<
        &'a str,
        std::collections::HashMap<&'a str, std::collections::HashSet<u16>>,
    >,
}
impl<'a> OnlyCalls<'a> {
    pub(crate) fn new(symbols: &'a [rgctl_plugin_api::Symbol]) -> Self {
        let mut locals: std::collections::HashMap<
            _,
            std::collections::HashMap<_, std::collections::HashSet<_>>,
        > = std::collections::HashMap::new();
        for symbol in symbols.iter().filter(|symbol| {
            matches!(
                symbol.symbol_type,
                rgctl_plugin_api::SymbolType::Function | rgctl_plugin_api::SymbolType::Method
            )
        }) {
            let Some(arity) = symbol
                .override_identity
                .as_deref()
                .and_then(|identity| identity.strip_prefix("arity:"))
                .and_then(|arity| arity.parse::<u16>().ok())
            else {
                continue;
            };
            let Some((module, name)) = symbol
                .qualified_name
                .as_deref()
                .and_then(|name| name.rsplit_once('.'))
            else {
                continue;
            };
            locals
                .entry(module)
                .or_default()
                .entry(name)
                .or_default()
                .insert(arity);
        }
        Self {
            imports: rgctl_plugin_api::ImportArityCallIndex::new(symbols),
            locals,
        }
    }
    pub(crate) fn select(
        &self,
        node: tree_sitter::Node<'_>,
        source: &[u8],
        caller: &rgctl_plugin_api::Symbol,
    ) -> Option<rgctl_plugin_api::ImportCall> {
        let target = node
            .child_by_field_name("target")
            .or_else(|| node.named_child(0))?;
        if target.kind() != "identifier" {
            return None;
        }
        let name = target.utf8_text(source).ok()?;
        let mut cursor = node.walk();
        let arguments = node
            .named_children(&mut cursor)
            .find(|child| child.kind() == "arguments");
        let mut count = if let Some(arguments) = arguments {
            let mut cursor = arguments.walk();
            arguments
                .named_children(&mut cursor)
                .filter(|child| !child.is_extra())
                .count()
        } else {
            0
        };
        let mut cursor = node.walk();
        count += usize::from(
            node.named_children(&mut cursor)
                .any(|child| child.kind() == "do_block"),
        );
        // Only the direct RHS call receives the pipeline's implicit first arg.
        if let Some(parent) = node
            .parent()
            .filter(|parent| parent.kind() == "binary_operator")
        {
            if parent
                .child_by_field_name("right")
                .is_some_and(|right| right.id() == node.id())
                && parent
                    .child_by_field_name("operator")
                    .and_then(|operator| operator.utf8_text(source).ok())
                    == Some("|>")
            {
                count += 1;
            }
        }
        let arity = u16::try_from(count).ok()?;
        let module = caller.qualified_name.as_deref()?.rsplit_once('.')?.0;
        if self
            .locals
            .get(module)
            .and_then(|names| names.get(name))
            .is_some_and(|arities| arities.contains(&arity))
        {
            return None;
        }
        self.imports
            .select(name, arity, u32::try_from(node.start_byte()).ok()?)
    }
}

fn match_signature(
    declaration: &rgctl_plugin_api::CallableSignature,
    call: &rgctl_plugin_api::CallSignature,
) -> rgctl_plugin_api::SignatureMatch {
    rgctl_plugin_api::match_call(
        rgctl_plugin_api::SignatureDialect::Elixir,
        declaration,
        call,
    )
}

/// A remote name in `&Module.function/arity` is a function reference, not an
/// invocation. The grammar represents the remote name itself as a zero-arg call.
pub(crate) fn capture_reference(node: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    let Some(arity) = node
        .parent()
        .filter(|parent| parent.kind() == "binary_operator")
    else {
        return false;
    };
    arity
        .child_by_field_name("left")
        .is_some_and(|left| left.id() == node.id())
        && arity
            .child_by_field_name("operator")
            .and_then(|op| op.utf8_text(source).ok())
            == Some("/")
        && arity.parent().is_some_and(|parent| {
            parent.kind() == "unary_operator"
                && parent
                    .child_by_field_name("operand")
                    .is_some_and(|operand| operand.id() == arity.id())
                && parent
                    .utf8_text(source)
                    .is_ok_and(|text| text.trim_start().starts_with('&'))
        })
}
