//! Kotlin-owned naming, declared types, and lexical value-binding rules.
use rgctl_plugin_api::{
    BindingVisibility, CallNamespace, LanguageSemantics, LexicalCallTargets, QualifiedNameOrigin,
    Relation, RelationType, Symbol, SymbolType,
};
use std::collections::HashMap;
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 6,
    signature_matcher: Some(match_signature),
    ..LanguageSemantics::new("kotlin", CallNamespace::Values, true, observe_bindings)
};

/// Named and implicit companion objects must use the same owner in every producer.
pub(crate) fn type_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    if let Some(name) = node.child_by_field_name("name") {
        return name.utf8_text(source).ok().map(|s| s.trim().to_owned());
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if matches!(
            child.kind(),
            "type_identifier" | "simple_identifier" | "identifier"
        ) {
            let name = child.utf8_text(source).ok()?.trim();
            if !name.is_empty() {
                return Some(name.to_owned());
            }
        }
    }
    (node.kind() == "companion_object").then(|| "Companion".to_owned())
}

/// Kotlin-ng leaves parameter and return types unfielded. Read only the direct
/// annotation after ':'; a function body or its return annotation is never a
/// substitute for a parameter's declared type.
pub(crate) fn declared_type(node: Node<'_>, source: &[u8]) -> Option<String> {
    if let Some(ty) = node.child_by_field_name("type") {
        return ty.utf8_text(source).ok().map(|s| s.trim().to_owned());
    }
    let mut after_colon = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == ":" {
            after_colon = true;
        } else if after_colon && (child.is_named() || child.kind() == "dynamic") {
            return child.utf8_text(source).ok().map(|s| s.trim().to_owned());
        }
    }
    None
}

fn observe_bindings<'source>(
    node: Node<'_>,
    source: &'source [u8],
    targets: &mut LexicalCallTargets<'source>,
) {
    if node.kind() != "variable_declaration" {
        return;
    }
    let Some(parent) = node.parent() else { return };
    let owner = if parent.kind() == "multi_variable_declaration" {
        parent.parent()
    } else {
        Some(parent)
    };
    let Some(owner) = owner.filter(|owner| owner.kind() == "for_statement") else {
        return;
    };
    // The loop variable is unavailable while the iterable is evaluated. Kotlin
    // permits either a block or one statement as the body, after the closing ')'.
    let mut after_header = false;
    let mut cursor = owner.walk();
    let body = owner.children(&mut cursor).find(|child| {
        if child.kind() == ")" {
            after_header = true;
            false
        } else {
            after_header && child.is_named()
        }
    });
    let Some(body) = body else { return };
    let mut cursor = node.walk();
    if let Some(name) = node
        .named_children(&mut cursor)
        .find(|child| matches!(child.kind(), "identifier" | "simple_identifier"))
    {
        targets.bind_value_in_range(name, node, source, body.start_byte(), body.end_byte());
    }
}

/// Index companion members once; explicit type receivers and instance receivers
/// use different Kotlin owners even when their method names/signatures match.
pub(crate) struct CompanionCalls<'a> {
    types: HashMap<&'a str, Option<&'a str>>,
    members: HashMap<(&'a str, &'a str), &'a str>,
}

impl<'a> CompanionCalls<'a> {
    pub(crate) fn new(symbols: &'a [Symbol], package: Option<&str>) -> Self {
        let mut types = HashMap::new();
        let mut companions = HashMap::new();
        for symbol in symbols.iter().filter(|symbol| {
            matches!(
                symbol.symbol_type,
                SymbolType::Class | SymbolType::Interface | SymbolType::Enum
            )
        }) {
            let Some(qualified) = symbol.qualified_name.as_deref() else {
                continue;
            };
            for name in [
                Some(symbol.name.as_str()),
                Some(qualified),
                package.and_then(|package| {
                    qualified
                        .strip_prefix(package)
                        .and_then(|rest| rest.strip_prefix('.'))
                }),
            ]
            .into_iter()
            .flatten()
            {
                types
                    .entry(name)
                    .and_modify(|value| {
                        if *value != Some(qualified) {
                            *value = None;
                        }
                    })
                    .or_insert(Some(qualified));
            }
            if symbol.metadata.get("kind").and_then(|kind| kind.as_str())
                == Some("companion_object")
                && let Some((owner, _)) = qualified.rsplit_once('.')
            {
                companions.insert(qualified, owner);
            }
        }
        let mut members = HashMap::new();
        for symbol in symbols.iter().filter(|symbol| {
            matches!(
                symbol.symbol_type,
                SymbolType::Function | SymbolType::Method
            )
        }) {
            let Some(qualified) = symbol.qualified_name.as_deref() else {
                continue;
            };
            if let Some((companion, name)) = qualified.rsplit_once('.')
                && let Some(owner) = companions.get(companion)
            {
                members.insert((*owner, name), qualified);
            }
        }
        Self { types, members }
    }

    pub(crate) fn apply(
        &self,
        node: Node<'_>,
        source: &[u8],
        visibility: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        if node.kind() != "call_expression" {
            return;
        }
        let Some(navigation) = node
            .named_child(0)
            .filter(|node| node.kind() == "navigation_expression")
        else {
            return;
        };
        let Some(receiver) = navigation.named_child(0) else {
            return;
        };
        let Some(method) = navigation.named_child(navigation.named_child_count().saturating_sub(1))
        else {
            return;
        };
        let Ok(receiver_name) = receiver.utf8_text(source) else {
            return;
        };
        let Ok(method_name) = method.utf8_text(source) else {
            return;
        };
        let receiver_name = receiver_name.trim();
        if visibility.contains(receiver_name, receiver.start_byte()) {
            return;
        }
        let Some(owner) = self.types.get(receiver_name).copied().flatten() else {
            return;
        };
        let Some(target) = self.members.get(&(owner, method_name.trim())) else {
            return;
        };
        for relation in relations
            .iter_mut()
            .filter(|relation| relation.relation_type == RelationType::Calls)
        {
            relation.call_binding = rgctl_plugin_api::CallBinding::Qualified;
            relation.to = (*target).to_owned();
            relation.to_qualified_hint = Some((*target).to_owned());
            relation.to_qualified_hint_origin = QualifiedNameOrigin::Native;
            relation.to_type_hint = target.rsplit_once('.').map(|(owner, _)| owner.to_owned());
            relation.to_identity_discriminator = None;
            relation.inferred_callable_owner = false;
        }
    }
}

/// Legacy split extraction shares the native policy and supplied symbol owners.
/// This replaces its existing call walk; it does not parse or walk a second tree.
pub(crate) fn call_relations(
    root: Node<'_>,
    source: &[u8],
    file: &std::path::Path,
    symbols: &[Symbol],
    package: Option<&str>,
    relations: &mut Vec<Relation>,
) -> rgctl_plugin_api::Result<()> {
    let owners: HashMap<_, _> = symbols
        .iter()
        .filter(|symbol| {
            matches!(
                symbol.symbol_type,
                SymbolType::Function | SymbolType::Method
            )
        })
        .map(|symbol| {
            let location = &symbol.location;
            (
                (
                    location.start_line,
                    location.start_column,
                    location.end_line,
                    location.end_column,
                ),
                symbol,
            )
        })
        .collect();
    let mut targets = LexicalCallTargets::with_semantics(&SEMANTICS);
    let mut pending = Vec::with_capacity(symbols.len());
    let mut stack = vec![(root, 0usize, None)];
    while let Some((node, depth, owner)) = stack.pop() {
        if depth > 2048 {
            return Err(rgctl_plugin_api::Error::ParseError {
                file: file.to_path_buf(),
                line: node.start_position().row + 1,
                message: "Kotlin call extraction exceeded the AST depth limit".to_owned(),
            });
        }
        targets.observe(node, source);
        let start = node.start_position();
        let end = node.end_position();
        let owner = owners
            .get(&(start.row + 1, start.column, end.row + 1, end.column))
            .copied()
            .or(owner);
        if (rgctl_plugin_api::KOTLIN_CALL_KINDS.contains(&node.kind())
            || crate::signature::generic_invocation(node, source).is_some())
            && let Some(owner) = owner
        {
            pending.push((node, owner));
        }
        for index in (0..node.child_count()).rev() {
            if let Some(child) = node.child(index) {
                stack.push((child, depth + 1, owner));
            }
        }
    }
    let visibility = targets.value_visibility();
    let companions = CompanionCalls::new(symbols, package);
    let signatures = crate::signature::Index::new(root, source, symbols);
    let index = rgctl_plugin_api::CallFileIndex::new(file, symbols);
    let imports = rgctl_plugin_api::ImportCallIndex::new(symbols);
    let mut import_calls = Vec::new();
    for (node, owner) in pending {
        let start = relations.len();
        if let Some((head, _, _)) = crate::signature::generic_invocation(node, source) {
            let indirect = visibility
                .binding_at(head.utf8_text(source).unwrap_or(""), head.start_byte())
                .is_some();
            rgctl_plugin_api::push_call_relation_from_indexed_head_with_binding(
                node,
                source,
                file,
                symbols,
                &index,
                owner,
                "kotlin",
                (head, indirect),
                crate::signature::Index::binding(node),
                relations,
            );
        } else {
            rgctl_plugin_api::push_call_relation_from_indexed_with_binding(
                node,
                source,
                file,
                symbols,
                &index,
                owner,
                "kotlin",
                crate::signature::Index::binding(node),
                relations,
            );
        }
        signatures.receiver(node, source, owner, &visibility, &mut relations[start..]);
        companions.apply(node, source, &visibility, &mut relations[start..]);
        rgctl_plugin_helpers::callable_identity::call(
            node,
            source,
            rgctl_plugin_helpers::callable_identity::Policy::Kotlin,
            Some(owner),
            &mut relations[start..],
        );
        signatures.annotate(node, source, owner, &visibility, &mut relations[start..]);
        if let Some(call) = import_call(&imports, &visibility, node, source) {
            for (offset, relation) in relations[start..].iter().enumerate() {
                if relation.relation_type == RelationType::Calls
                    && (relation.dispatch.is_none() || relation.extension_receiver_type.is_some())
                {
                    import_calls.push((start + offset, call.clone()));
                }
            }
        }
    }
    rgctl_plugin_helpers::callable_identity::finish_relations(
        rgctl_plugin_helpers::callable_identity::Policy::Kotlin,
        symbols,
        relations,
    );
    targets.apply(file, symbols, relations);
    for (index, call) in import_calls {
        if let Some(relation) = relations.get_mut(index) {
            if !relation.indirect_call {
                relation.import_call = Some(Box::new(call));
            }
        }
    }
    Ok(())
}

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
    let text = node
        .utf8_text(source)
        .ok()?
        .trim()
        .strip_prefix("import ")?
        .trim()
        .trim_end_matches(';')
        .trim();
    let (target, alias) = text
        .split_once(" as ")
        .map_or((text, None), |(target, alias)| (target, Some(alias.trim())));
    let target = target.trim();
    if target.is_empty() || target.ends_with(".*") {
        return None;
    }
    let original = target.rsplit('.').next()?;
    let local = alias.unwrap_or(original);
    if local.is_empty() {
        return None;
    }
    Some(Box::new(rgctl_plugin_api::ImportBinding {
        local: local.into(),
        target: target.into(),
        module: target.rsplit_once('.').map(|(module, _)| module.into()),
        imported: Some(original.into()),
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
    let callee = crate::signature::generic_invocation(node, source)
        .map(|(head, _, _)| head)
        .or_else(|| node.child_by_field_name("function"))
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
        return member.and_then(|member| index.select(member, None, at));
    }
    index.select(local, member, at)
}

fn match_signature(
    declaration: &rgctl_plugin_api::CallableSignature,
    call: &rgctl_plugin_api::CallSignature,
) -> rgctl_plugin_api::SignatureMatch {
    rgctl_plugin_api::match_call(
        rgctl_plugin_api::SignatureDialect::Kotlin,
        declaration,
        call,
    )
}
