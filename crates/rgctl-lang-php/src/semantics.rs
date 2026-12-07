//! php ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 5,
    ..LanguageSemantics::new(
        "php",
        CallNamespace::NamedCallables,
        true,
        no_additional_bindings,
    )
};

/// PHP function imports live in their named callable namespace; variables do
/// not shadow them. Class imports are namespace/type prefixes instead.
pub(crate) fn import_binding(
    clause: tree_sitter::Node<'_>,
    source: &[u8],
    local: &str,
    target: &str,
) -> rgctl_plugin_api::ImportBinding {
    let declaration = clause
        .parent()
        .filter(|parent| parent.kind() == "namespace_use_declaration");
    let function = clause
        .utf8_text(source)
        .is_ok_and(|text| text.trim_start().starts_with("function "))
        || declaration
            .and_then(|n| n.utf8_text(source).ok())
            .is_some_and(|text| text.trim_start().starts_with("use function "));
    let (module, imported) = if function {
        target
            .rsplit_once('\\')
            .map_or((None, Some(target.into())), |(owner, member)| {
                (Some(owner.into()), Some(member.into()))
            })
    } else {
        (Some(target.into()), None)
    };
    rgctl_plugin_api::ImportBinding {
        local: local.into(),
        target: target.into(),
        module,
        imported,
        ..Default::default()
    }
}

/// Build namespace intervals once. Unbracketed namespace headers extend until
/// the next header; bracketed bodies retain their actual syntax interval.
pub(crate) fn scope_imports(
    root: tree_sitter::Node<'_>,
    source: &[u8],
    symbols: &mut [rgctl_plugin_api::Symbol],
) {
    let mut cursor = root.walk();
    let namespaces: Vec<_> = root
        .named_children(&mut cursor)
        .filter(|node| node.kind() == "namespace_definition")
        .collect();
    let ranges: Vec<_> = namespaces
        .iter()
        .enumerate()
        .map(|(index, namespace)| {
            let end = if namespace.child_by_field_name("body").is_some() {
                namespace.end_byte()
            } else {
                namespaces
                    .get(index + 1)
                    .map_or(root.end_byte(), |next| next.start_byte())
            };
            (namespace.start_byte() as u32, end as u32)
        })
        .collect();
    for symbol in symbols {
        let Some(binding) = symbol.import_binding.as_mut() else {
            continue;
        };
        let Some(start) = symbol.start_byte else {
            continue;
        };
        let index = ranges.partition_point(|&(begin, _)| begin <= start);
        if let Some(&(begin, end)) = index.checked_sub(1).and_then(|index| ranges.get(index)) {
            if start < end {
                binding.scope = Some((begin, end));
                let owner = namespaces[index - 1]
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(source).ok())
                    .unwrap_or("<global>");
                binding.scope_owner = Some(format!("namespace:{owner}").into_boxed_str());
            }
        }
    }
}

/// Retain the exact binding before PHP's existing emitter expands its alias.
/// Buckets and namespace ranges prevent cross-file or cross-namespace capture.
pub(crate) struct ImportCalls<'a> {
    by_local: std::collections::HashMap<String, Vec<&'a rgctl_plugin_api::Symbol>>,
}
impl<'a> ImportCalls<'a> {
    pub(crate) fn new(symbols: &'a [rgctl_plugin_api::Symbol]) -> Self {
        let mut by_local: std::collections::HashMap<String, Vec<_>> =
            std::collections::HashMap::new();
        for symbol in symbols {
            if let Some(binding) = symbol.import_binding.as_deref() {
                by_local
                    .entry(binding.local.to_ascii_lowercase())
                    .or_default()
                    .push(symbol);
            }
        }
        Self { by_local }
    }
    pub(crate) fn annotate(
        &self,
        call: tree_sitter::Node<'_>,
        source: &[u8],
        relations: &mut [rgctl_plugin_api::Relation],
    ) {
        let (local, member) = match call.kind() {
            "function_call_expression" => {
                let Some(function) = call.child_by_field_name("function") else {
                    return;
                };
                if function.kind() != "name" {
                    return;
                }
                let Ok(local) = function.utf8_text(source) else {
                    return;
                };
                (local, None)
            }
            "scoped_call_expression" => {
                let Some(scope) = call.child_by_field_name("scope") else {
                    return;
                };
                if scope.kind() != "name" {
                    return;
                }
                let Ok(local) = scope.utf8_text(source) else {
                    return;
                };
                let Some(member) = call
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                else {
                    return;
                };
                (local, Some(member))
            }
            _ => return,
        };
        let Some(candidates) = self.by_local.get(&local.to_ascii_lowercase()) else {
            return;
        };
        let at = call.start_byte() as u32;
        let mut visible = candidates.iter().filter(|symbol| {
            symbol.import_binding.as_deref().is_some_and(|binding| {
                binding
                    .scope
                    .is_none_or(|(start, end)| start <= at && at < end)
            })
        });
        let Some(symbol) = visible.next() else {
            return;
        };
        let unresolved = visible.next().is_some();
        let Some(start) = symbol.start_byte else {
            return;
        };
        for relation in relations {
            if relation.relation_type == rgctl_plugin_api::RelationType::Calls
                && !relation.indirect_call
            {
                relation.import_call = Some(Box::new(rgctl_plugin_api::ImportCall {
                    unresolved,
                    binding_start: start,
                    local: symbol
                        .import_binding
                        .as_ref()
                        .map_or(local, |b| &b.local)
                        .into(),
                    member: member.map(Into::into),
                }));
            }
        }
    }
}

/// PHP namespace fallback applies to unqualified function names only. Absolute
/// and explicitly relative names retain their exact source qualification.
pub(crate) struct NamespaceCalls<'a> {
    functions: std::collections::HashMap<String, &'a str>,
}
impl<'a> NamespaceCalls<'a> {
    pub(crate) fn new(symbols: &'a [rgctl_plugin_api::Symbol]) -> Self {
        Self {
            functions: symbols
                .iter()
                .filter(|symbol| symbol.symbol_type == rgctl_plugin_api::SymbolType::Function)
                .filter_map(|symbol| symbol.qualified_name.as_deref())
                .filter(|name| !name.contains('.'))
                .map(|name| (name.to_ascii_lowercase(), name))
                .collect(),
        }
    }
    pub(crate) fn annotate(
        &self,
        call: tree_sitter::Node<'_>,
        source: &[u8],
        relations: &mut [rgctl_plugin_api::Relation],
    ) {
        if call.kind() != "function_call_expression" {
            return;
        }
        let Some(function) = call.child_by_field_name("function") else {
            return;
        };
        if !matches!(function.kind(), "name" | "qualified_name" | "relative_name") {
            return;
        }
        let Ok(written) = function.utf8_text(source) else {
            return;
        };
        for relation in relations {
            if relation.relation_type != rgctl_plugin_api::RelationType::Calls
                || relation.indirect_call
                || relation.import_call.is_some()
            {
                continue;
            }
            let namespace = relation
                .from
                .rsplit_once('\\')
                .map(|(namespace, _)| namespace);
            let (target, fallback) = if let Some(absolute) = written.strip_prefix('\\') {
                (absolute.to_owned(), None)
            } else if let Some(relative) = written.strip_prefix("namespace\\") {
                (
                    namespace.map_or_else(
                        || relative.to_owned(),
                        |namespace| format!("{namespace}\\{relative}"),
                    ),
                    None,
                )
            } else if written.contains('\\') {
                (
                    namespace.map_or_else(
                        || written.to_owned(),
                        |namespace| format!("{namespace}\\{written}"),
                    ),
                    None,
                )
            } else if let Some(namespace) = namespace {
                (format!("{namespace}\\{written}"), Some(written))
            } else {
                (written.to_owned(), None)
            };
            let target = self
                .functions
                .get(&target.to_ascii_lowercase())
                .copied()
                .unwrap_or(&target)
                .to_owned();
            relation.to = target.clone();
            relation.to_qualified_hint = Some(target);
            relation.to_qualified_hint_origin = rgctl_plugin_api::QualifiedNameOrigin::Package;
            relation.fallback_qualified_hint = fallback.map(|name| {
                self.functions
                    .get(&name.to_ascii_lowercase())
                    .copied()
                    .unwrap_or(name)
                    .into()
            });
            relation.to_type_hint = None;
            relation.to_identity_discriminator = None;
            relation.inferred_callable_owner = false;
        }
    }
}

/// Static methods participate in PHP override contracts; private methods and
/// constructors do not. A final method may override but cannot be overridden.
pub(crate) fn method_capability(symbol: &mut rgctl_plugin_api::Symbol) {
    use rgctl_plugin_api::OverrideCapability;
    if symbol.name == "__construct"
        || symbol
            .modifiers
            .iter()
            .any(|modifier| modifier == "private")
    {
        symbol.override_capability = Some(OverrideCapability::NONE);
    } else if symbol.modifiers.iter().any(|modifier| modifier == "final") {
        symbol.override_capability = Some(OverrideCapability {
            inheritable: false,
            ..OverrideCapability::ALL
        });
    }
}
