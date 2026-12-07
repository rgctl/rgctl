//! groovy ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics};
pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 6,
    dispatch_policy: rgctl_plugin_api::DispatchPolicy::RightmostMixins,
    signature_matcher: Some(match_signature),
    ..LanguageSemantics::new("groovy", CallNamespace::Values, true, observe_bindings)
};

/// Arrow parameters belong to the canonical surrounding Groovy closure.
fn observe_bindings<'s>(
    node: tree_sitter::Node<'_>,
    source: &'s [u8],
    targets: &mut rgctl_plugin_api::LexicalCallTargets<'s>,
) {
    if node.kind() == "closure" {
        if let Some(lambda) = crate::execution::closure_lambda(node)
            && let Some(parameters) = lambda.child_by_field_name("parameters")
        {
            let start = node.start_byte();
            let end = node.end_byte();
            if parameters.kind() == "identifier" {
                targets.bind_value_in_range(parameters, parameters, source, start, end);
            } else {
                for child in parameters.named_children(&mut parameters.walk()) {
                    let name = if child.kind() == "identifier" {
                        Some(child)
                    } else {
                        child.child_by_field_name("name")
                    };
                    if let Some(name) = name {
                        targets.bind_value_in_range(name, child, source, start, end);
                    }
                }
            }
        }
    } else if node.kind() == "variable_declarator"
        && let Some(name) = node.child_by_field_name("name")
        && let Some(value) = node
            .child_by_field_name("value")
            .filter(|value| value.kind() == "closure")
        && let Some((_, end)) = targets.current_scope_range()
    {
        let start = node
            .parent()
            .filter(|parent| parent.kind() == "local_variable_declaration")
            .map_or(node.end_byte(), |parent| parent.end_byte());
        targets.bind_callable_in_range(name, value, source, start, end);
    }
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
    let is_static = text.starts_with("static ");
    let text = text.strip_prefix("static ").unwrap_or(text);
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
    let module = if is_static {
        target.rsplit_once('.').map(|(module, _)| module.into())
    } else {
        Some(target.into())
    };
    Some(Box::new(rgctl_plugin_api::ImportBinding {
        local: local.into(),
        target: target.into(),
        module,
        imported: is_static.then(|| original.into()),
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
    let text = if let (Some(object), Some(name)) = (
        node.child_by_field_name("object"),
        node.child_by_field_name("name"),
    ) {
        std::str::from_utf8(source.get(object.start_byte()..name.end_byte())?)
            .ok()?
            .trim()
    } else {
        node.child_by_field_name("name")
            .or_else(|| node.named_child(0))?
            .utf8_text(source)
            .ok()?
            .trim()
    };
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

fn match_signature(
    declaration: &rgctl_plugin_api::CallableSignature,
    call: &rgctl_plugin_api::CallSignature,
) -> rgctl_plugin_api::SignatureMatch {
    rgctl_plugin_api::match_call(
        rgctl_plugin_api::SignatureDialect::Groovy,
        declaration,
        call,
    )
}

/// Source identities, declared local types and nominal names are indexed once
/// per extraction. Calls only consult these indexes and lexical visibility.
pub(crate) struct SignatureFacts<'tree> {
    declarations: std::collections::HashMap<(u32, u32), tree_sitter::Node<'tree>>,
    callers: std::collections::HashMap<usize, usize>,
    local_types: std::collections::HashMap<(usize, usize), String>,
    names: std::collections::HashMap<String, String>,
    type_kinds: std::collections::HashMap<String, rgctl_plugin_api::DispatchTypeKind>,
    ambiguous_names: std::collections::HashSet<String>,
    package: Option<String>,
    types: Vec<(tree_sitter::Node<'tree>, String, bool)>,
    call_owners: std::collections::HashMap<usize, usize>,
}

impl<'tree> SignatureFacts<'tree> {
    pub(crate) fn new(
        root: tree_sitter::Node<'tree>,
        source: &[u8],
        symbols: &[rgctl_plugin_api::Symbol],
    ) -> Self {
        use rgctl_plugin_api::SymbolType;
        let mut result = Self {
            declarations: Default::default(),
            callers: Default::default(),
            local_types: Default::default(),
            names: Default::default(),
            type_kinds: Default::default(),
            ambiguous_names: Default::default(),
            package: crate::plugin::GroovyPlugin::package_name(root, source),
            types: Vec::new(),
            call_owners: Default::default(),
        };
        let mut callable_spans = std::collections::HashMap::new();
        let mut type_spans = std::collections::HashMap::new();
        for (index, symbol) in symbols.iter().enumerate() {
            if symbol.symbol_type == SymbolType::Function {
                if let (Some(start), Some(end)) = (symbol.start_byte, symbol.end_byte) {
                    callable_spans
                        .entry((start, end))
                        .and_modify(|candidate| *candidate = None)
                        .or_insert(Some(index));
                }
            } else if matches!(
                symbol.symbol_type,
                SymbolType::Class | SymbolType::Interface | SymbolType::Enum | SymbolType::Struct
            ) {
                if let Some(qualified) = &symbol.qualified_name {
                    result.remember_name(&symbol.name, qualified);
                    // A nested name relative to this package is proven by the
                    // actual declaration, rather than a global suffix guess.
                    let relative = result
                        .package
                        .as_deref()
                        .and_then(|package| {
                            qualified
                                .strip_prefix(package)
                                .and_then(|suffix| suffix.strip_prefix('.'))
                        })
                        .map(str::to_owned);
                    if let Some(relative) = relative {
                        result.remember_name(&relative, qualified);
                    }
                    result.type_kinds.insert(
                        qualified.clone(),
                        symbol.dispatch_kind.unwrap_or(
                            if symbol.symbol_type == SymbolType::Interface {
                                rgctl_plugin_api::DispatchTypeKind::Interface
                            } else {
                                rgctl_plugin_api::DispatchTypeKind::Class
                            },
                        ),
                    );
                    if let (Some(start), Some(end)) = (symbol.start_byte, symbol.end_byte) {
                        type_spans.insert(
                            (start, end),
                            (
                                qualified.clone(),
                                symbol.symbol_type == SymbolType::Interface,
                            ),
                        );
                    }
                }
            }
            if let Some(binding) = &symbol.import_binding {
                if binding.imported.is_none() {
                    result.remember_name(&binding.local, &binding.target);
                }
            }
        }
        let mut stack = vec![(root, 0usize)];
        let mut owners: Vec<(usize, usize)> = Vec::new();
        let mut type_owners: Vec<(usize, usize)> = Vec::new();
        while let Some((node, depth)) = stack.pop() {
            if depth > 2048 {
                continue;
            }
            while owners
                .last()
                .is_some_and(|(end, _)| node.start_byte() >= *end)
            {
                owners.pop();
            }
            while type_owners
                .last()
                .is_some_and(|(end, _)| node.start_byte() >= *end)
            {
                type_owners.pop();
            }
            if let (Ok(start), Ok(end)) = (
                u32::try_from(node.start_byte()),
                u32::try_from(node.end_byte()),
            ) {
                if let Some((qualified, interface)) = type_spans.get(&(start, end)) {
                    type_owners.push((node.end_byte(), result.types.len()));
                    result.types.push((node, qualified.clone(), *interface));
                }
                if let Some(Some(index)) = callable_spans.get(&(start, end)) {
                    owners.push((node.end_byte(), *index));
                }
                if matches!(
                    node.kind(),
                    "method_declaration"
                        | "function_definition"
                        | "constructor_declaration"
                        | "compact_constructor_declaration"
                ) {
                    result.declarations.insert((start, end), node);
                }
            }
            if crate::plugin::GROOVY_CALL_KINDS.contains(&node.kind()) {
                if let Some((_, index)) = owners.last() {
                    result.callers.insert(node.start_byte(), *index);
                    if let Some((_, owner)) = type_owners.last() {
                        result.call_owners.insert(node.start_byte(), *owner);
                    }
                }
            }
            if matches!(
                node.kind(),
                "formal_parameter" | "spread_parameter" | "variable_declarator"
            ) {
                let ty = node.child_by_field_name("type").or_else(|| {
                    (node.kind() == "variable_declarator")
                        .then(|| node.parent())
                        .flatten()
                        .and_then(|parent| parent.child_by_field_name("type"))
                });
                if let Some(raw) = ty
                    .and_then(|ty| ty.utf8_text(source).ok())
                    .map(str::trim)
                    .filter(|raw| !matches!(*raw, "def" | "var"))
                {
                    result
                        .local_types
                        .insert((node.start_byte(), node.end_byte()), raw.to_owned());
                }
            }
            let child_start = stack.len();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                stack.push((child, depth + 1));
            }
            stack[child_start..].reverse();
        }
        result
    }

    fn remember_name(&mut self, name: &str, qualified: &str) {
        if self.ambiguous_names.contains(name) {
            return;
        }
        if self
            .names
            .get(name)
            .is_some_and(|previous| previous != qualified)
        {
            self.names.remove(name);
            self.ambiguous_names.insert(name.to_owned());
        } else {
            self.names.insert(name.to_owned(), qualified.to_owned());
        }
    }

    fn qualify(&self, raw: &str) -> String {
        if self.ambiguous_names.contains(raw) {
            return raw.to_owned();
        }
        if let Some(qualified) = self.names.get(raw) {
            return qualified.clone();
        }
        if raw.contains('.')
            || matches!(
                raw,
                "byte"
                    | "short"
                    | "int"
                    | "long"
                    | "float"
                    | "double"
                    | "boolean"
                    | "char"
                    | "void"
            )
        {
            return raw.to_owned();
        }
        if matches!(
            raw,
            "String"
                | "Object"
                | "Number"
                | "Integer"
                | "Long"
                | "Short"
                | "Byte"
                | "Float"
                | "Double"
                | "Character"
                | "Boolean"
                | "Void"
                | "Class"
                | "Throwable"
                | "Exception"
                | "RuntimeException"
                | "Error"
                | "CharSequence"
                | "Comparable"
        ) {
            return format!("java.lang.{raw}");
        }
        self.package
            .as_ref()
            .map_or_else(|| raw.to_owned(), |package| format!("{package}.{raw}"))
    }

    pub(crate) fn annotate_symbols(&self, symbols: &mut [rgctl_plugin_api::Symbol], source: &[u8]) {
        for symbol in symbols {
            if let (Some(start), Some(end)) = (symbol.start_byte, symbol.end_byte) {
                if let Some(&node) = self.declarations.get(&(start, end)) {
                    annotate_override(symbol, node);
                    symbol.callable_signature = Some(Box::new(
                        rgctl_plugin_helpers::callable_identity::java::source_signature(
                            symbol,
                            node,
                            source,
                            |raw| self.qualify(raw),
                        ),
                    ));
                }
            }
        }
    }

    pub(crate) fn append_hierarchy(
        &self,
        source: &[u8],
        file: &std::path::Path,
        relations: &mut Vec<rgctl_plugin_api::Relation>,
    ) {
        use rgctl_plugin_api::{HeritageKind, Relation, RelationType};
        for (declaration, owner, interface) in &self.types {
            for clause in declaration.named_children(&mut declaration.walk()) {
                let relation_type = match clause.kind() {
                    "superclass" | "extends_interfaces" => RelationType::Extends,
                    "super_interfaces" => RelationType::Implements,
                    _ => continue,
                };
                let list = if clause.kind() == "superclass" {
                    Some(clause)
                } else {
                    clause.named_child(0)
                };
                let Some(list) = list else {
                    continue;
                };
                for parent in list.named_children(&mut list.walk()) {
                    let Ok(raw) = parent.utf8_text(source) else {
                        continue;
                    };
                    let written = outer_type(raw);
                    if written.is_empty() {
                        continue;
                    }
                    let qualified_parent = self.qualify(&written);
                    // Same-file declarations prove their kind here. For imported
                    // or unavailable parents, the authoritative graph resolver
                    // can classify only an actual resolved source type.
                    let heritage = self.type_kinds.get(&qualified_parent).map(|kind| {
                        if *kind == rgctl_plugin_api::DispatchTypeKind::Mixin {
                            HeritageKind::Mixin
                        } else if *interface || relation_type == RelationType::Implements {
                            HeritageKind::Interface
                        } else {
                            HeritageKind::Class
                        }
                    });
                    relations.push(Relation {
                        from: owner.clone(),
                        to: written.clone(),
                        relation_type,
                        location: crate::plugin::GroovyPlugin::loc(&file.to_string_lossy(), parent),
                        language: Some(rgctl_plugin_api::intern_language_cow("groovy")),
                        to_qualified_hint: Some(qualified_parent),
                        heritage_kind: heritage,
                        ..Default::default()
                    });
                }
            }
        }
    }

    pub(crate) fn annotate_dispatch(
        &self,
        node: tree_sitter::Node<'_>,
        source: &[u8],
        symbols: &[rgctl_plugin_api::Symbol],
        visibility: &rgctl_plugin_api::BindingVisibility<'_>,
        relations: &mut [rgctl_plugin_api::Relation],
    ) {
        use rgctl_plugin_api::{CallDispatch, DispatchKind, RelationType};
        let Some(object) = node.child_by_field_name("object") else {
            let Some(name) = node.child_by_field_name("name") else {
                return;
            };
            let Ok(name) = name.utf8_text(source) else {
                return;
            };
            if visibility.binding_at(name, node.start_byte()).is_some() {
                return;
            }
            if let Some((_, owner, _)) = self
                .call_owners
                .get(&node.start_byte())
                .and_then(|index| self.types.get(*index))
            {
                for relation in relations.iter_mut().filter(|relation| {
                    relation.relation_type == RelationType::Calls && !relation.indirect_call
                }) {
                    relation.dispatch = Some(Box::new(CallDispatch {
                        kind: DispatchKind::SelfReceiver,
                        owner: owner.clone().into(),
                        selector: None,
                    }));
                }
            }
            return;
        };
        let Ok(text) = object.utf8_text(source) else {
            return;
        };
        let intent = if object.kind() == "super" {
            self.call_owners
                .get(&node.start_byte())
                .and_then(|index| self.types.get(*index))
                .map(|(_, owner, _)| (DispatchKind::Parent, owner.clone()))
        } else if object.kind() == "this" || text == "this" {
            self.call_owners
                .get(&node.start_byte())
                .and_then(|index| self.types.get(*index))
                .map(|(_, owner, _)| (DispatchKind::SelfReceiver, owner.clone()))
        } else if object.kind() == "identifier" {
            let raw = visibility
                .binding_at(text, node.start_byte())
                .and_then(|binding| self.local_types.get(&binding.declaration));
            raw.and_then(|raw| {
                let caller = self
                    .callers
                    .get(&node.start_byte())
                    .and_then(|index| symbols.get(*index))?;
                let generic = caller
                    .callable_signature
                    .as_deref()
                    .is_some_and(|signature| {
                        signature
                            .type_parameters
                            .iter()
                            .chain(&signature.owner_type_parameters)
                            .any(|parameter| raw == parameter.name.as_ref())
                    });
                if generic {
                    for relation in relations
                        .iter_mut()
                        .filter(|relation| relation.relation_type == RelationType::Calls)
                    {
                        relation.dispatch = None;
                        relation.to_qualified_hint = None;
                        relation.to_type_hint = None;
                        relation.to_identity_discriminator = None;
                        relation.indirect_call = true;
                    }
                    None
                } else {
                    Some((DispatchKind::Receiver, self.qualify(&outer_type(raw))))
                }
            })
        } else {
            None
        };
        let Some((kind, owner)) = intent else {
            return;
        };
        for relation in relations.iter_mut().filter(|relation| {
            relation.relation_type == RelationType::Calls && !relation.indirect_call
        }) {
            relation.dispatch = Some(Box::new(CallDispatch {
                kind,
                owner: owner.clone().into(),
                selector: None,
            }));
            if kind == DispatchKind::Parent {
                relation.to = node
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(source).ok())
                    .unwrap_or(&relation.to)
                    .to_owned();
                relation.to_identity_discriminator = None;
            }
        }
    }

    pub(crate) fn call_signature(
        &self,
        node: tree_sitter::Node<'_>,
        source: &[u8],
        symbols: &[rgctl_plugin_api::Symbol],
        visibility: &rgctl_plugin_api::BindingVisibility<'_>,
    ) -> Option<rgctl_plugin_api::CallSignature> {
        let caller = symbols.get(*self.callers.get(&node.start_byte())?)?;
        let mut signature = rgctl_plugin_helpers::callable_identity::java::source_call_signature(
            node,
            source,
            caller,
            |name| {
                visibility
                    .binding_at(name, node.start_byte())
                    .and_then(|binding| self.local_types.get(&binding.declaration))
                    .cloned()
            },
            |raw| self.qualify(raw),
        );
        if let Some(arguments) = node.child_by_field_name("arguments") {
            for (argument, evidence) in arguments
                .named_children(&mut arguments.walk())
                .filter(|argument| {
                    !matches!(
                        argument.kind(),
                        "comment" | "line_comment" | "block_comment"
                    )
                })
                .zip(&mut signature.arguments)
            {
                // Java-shaped grammar token, Groovy String semantics.
                if argument.kind() == "character_literal" {
                    evidence.ty = Some(rgctl_plugin_api::TypeEvidence::named("java.lang.String"));
                }
            }
        }
        Some(signature)
    }
}

fn outer_type(raw: &str) -> String {
    let mut result = String::new();
    let mut depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 && !ch.is_whitespace() => result.push(ch),
            _ => {}
        }
    }
    result
}

fn annotate_override(symbol: &mut rgctl_plugin_api::Symbol, node: tree_sitter::Node<'_>) {
    use rgctl_plugin_api::OverrideCapability;
    let modifiers = node
        .named_children(&mut node.walk())
        .find(|child| child.kind() == "modifiers");
    let mut capability = OverrideCapability::ALL;
    if matches!(
        node.kind(),
        "constructor_declaration" | "compact_constructor_declaration"
    ) {
        capability = OverrideCapability::NONE;
    } else if let Some(modifiers) = modifiers {
        for token in modifiers.children(&mut modifiers.walk()) {
            match token.kind() {
                "private" | "static" => {
                    capability = OverrideCapability::NONE;
                    break;
                }
                "final" => capability.inheritable = false,
                _ => {}
            }
        }
    }
    if capability != OverrideCapability::ALL {
        symbol.override_capability = Some(capability);
    }
}
