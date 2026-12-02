//! C# callable ownership and block-local function bindings.
use rgctl_plugin_api::{
    CallNamespace, LanguageSemantics, QualifiedNameOrigin, Relation, RelationType, Symbol,
    no_additional_bindings,
};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 4,
    signature_matcher: Some(match_signature),
    ..LanguageSemantics::new(
        "csharp",
        CallNamespace::Values,
        true,
        no_additional_bindings,
    )
};

/// Source identity allocation and indexed receiver evidence. Lexical call
/// lookup is supplied by the shared native binding collector.
#[derive(Default)]
pub(crate) struct LocalCallables<'source> {
    ordinals: HashMap<(usize, &'source str), u32>,
    fields: HashMap<String, HashMap<String, Option<String>>>,
    types: HashMap<String, rgctl_plugin_api::SymbolType>,
    partial_types: HashSet<String>,
}

pub(crate) struct CallOwner<'a> {
    pub(crate) from: &'a Symbol,
    pub(crate) receiver: Option<&'a Symbol>,
}

impl<'source> LocalCallables<'source> {
    pub(crate) fn index_fields(&mut self, symbols: &[Symbol]) {
        for symbol in symbols.iter().filter(|symbol| {
            matches!(
                symbol.symbol_type,
                rgctl_plugin_api::SymbolType::Class
                    | rgctl_plugin_api::SymbolType::Interface
                    | rgctl_plugin_api::SymbolType::Struct
            )
        }) {
            if let Some(name) = &symbol.qualified_name {
                self.types.insert(name.clone(), symbol.symbol_type);
                if symbol
                    .modifiers
                    .iter()
                    .any(|modifier| modifier == "partial")
                {
                    self.partial_types.insert(name.clone());
                }
            }
        }

        for symbol in symbols.iter().filter(|symbol| !symbol.fields.is_empty()) {
            let owner = symbol.qualified_name.as_deref().unwrap_or(&symbol.name);
            self.fields.insert(
                owner.to_owned(),
                symbol
                    .fields
                    .iter()
                    .map(|field| (field.name.clone(), field.field_type.clone()))
                    .collect(),
            );
        }
    }
    pub(crate) fn qualify_local(
        &mut self,
        node: Node<'_>,
        source: &'source [u8],
        symbols: &mut [Symbol],
        owner_index: usize,
        index: usize,
    ) {
        let Some(name) = node
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(source).ok())
        else {
            return;
        };
        let (owners, current) = symbols.split_at_mut(index);
        let owner = &owners[owner_index];
        let symbol = &mut current[0];
        let ordinal = self.ordinals.entry((owner_index, name)).or_default();
        let owner_name = owner.qualified_name.as_deref().unwrap_or(&owner.name);
        symbol.qualified_name = Some(format!("{owner_name}.{}", symbol.name));
        symbol.qualified_name_origin = QualifiedNameOrigin::Lexical;
        // Parent overloads and same-named declarations in sibling blocks must
        // remain distinct without incorporating byte offsets or line numbers.
        symbol.identity_discriminator = Some(
            format!(
                "lexical:{}:{ordinal}:{}",
                owner.identity_discriminator_str().unwrap_or(""),
                symbol.identity_discriminator_str().unwrap_or("")
            )
            .into_boxed_str(),
        );
        *ordinal += 1;
        symbol.callable_signature = Some(crate::signature::declaration(node, source, symbol));
    }

    fn declared_type(&self, raw: &str, receiver: Option<&Symbol>) -> Option<String> {
        let raw = raw.trim().trim_start_matches("global::");
        let raw = raw.split('<').next().unwrap_or(raw);
        if let Some(receiver) = receiver
            && let Some((namespace, _)) = receiver
                .qualified_name
                .as_deref()
                .and_then(|name| name.rsplit_once('.'))
            && !raw.contains('.')
        {
            let qualified = format!("{namespace}.{raw}");
            if self.types.contains_key(&qualified) {
                return Some(qualified);
            }
        }
        self.types.contains_key(raw).then(|| raw.to_owned())
    }

    pub(crate) fn annotate_call(
        &self,
        node: Node<'_>,
        source: &[u8],
        owner: CallOwner<'_>,
        visibility: &rgctl_plugin_api::BindingVisibility<'_>,
        signatures: &crate::signature::Index,
        relations: &mut [Relation],
    ) {
        let explicit_field = node
            .child_by_field_name("function")
            .filter(|function| function.kind() == "member_access_expression")
            .and_then(|function| {
                Some((
                    function.child_by_field_name("expression")?,
                    function.child_by_field_name("name")?,
                ))
            })
            .and_then(|(receiver, method)| {
                let base = receiver.child_by_field_name("expression")?;
                if base.utf8_text(source).ok()?.trim() != "this" {
                    return None;
                }
                Some((
                    receiver
                        .child_by_field_name("name")?
                        .utf8_text(source)
                        .ok()?,
                    method.utf8_text(source).ok()?,
                ))
            });
        let member = node
            .child_by_field_name("function")
            .filter(|function| function.kind() == "member_access_expression")
            .and_then(|function| {
                Some((
                    function.child_by_field_name("expression")?,
                    function.child_by_field_name("name")?,
                ))
            });
        let explicit_receiver = member.and_then(|(expression, name)| {
            let expression = expression.utf8_text(source).ok()?.trim();
            let name = rgctl_plugin_api::callee_name(name, source)?;
            Some((expression, name))
        });
        let bare = node
            .child_by_field_name("function")
            .filter(|function| matches!(function.kind(), "identifier" | "generic_name"));
        let target_name = bare.and_then(|function| rgctl_plugin_api::callee_name(function, source));
        for relation in relations
            .iter_mut()
            .filter(|relation| relation.relation_type == RelationType::Calls)
        {
            relation.from_identity_discriminator =
                owner.from.identity_discriminator_str().map(Into::into);
            if let Some((field, method)) = explicit_field
                && let Some(receiver) = owner.receiver
            {
                let owner = receiver.qualified_name.as_deref().unwrap_or(&receiver.name);
                let ty = self
                    .fields
                    .get(owner)
                    .and_then(|fields| fields.get(field))
                    .and_then(Option::as_deref);
                relation.to = method.to_owned();
                relation.to_type_hint = ty.map(str::to_owned);
                relation.to_qualified_hint = ty.map(|ty| format!("{ty}.{method}"));
                relation.to_identity_discriminator = None;
                relation.inferred_callable_owner = false;
                relation.indirect_call = ty.is_none();
                relation.exact_callable_resolution = true;
            } else if owner.from.qualified_name_origin == QualifiedNameOrigin::Lexical
                && let (Some(name), Some(receiver)) = (target_name.as_deref(), owner.receiver)
            {
                // A local function's lexical owner is not its implicit receiver.
                let owner = receiver.qualified_name.as_deref().unwrap_or(&receiver.name);
                relation.to = name.to_owned();
                relation.to_type_hint = Some(owner.to_owned());
                relation.to_qualified_hint = Some(format!("{owner}.{name}"));
                relation.to_qualified_hint_origin = QualifiedNameOrigin::Native;
                relation.inferred_callable_owner = true;
                relation.to_identity_discriminator = None;
            }
            if let Some((expression, method)) = explicit_receiver.as_ref() {
                if matches!(*expression, "base" | "this") {
                    if let Some(receiver) = owner.receiver {
                        let declared_owner =
                            receiver.qualified_name.as_deref().unwrap_or(&receiver.name);
                        relation.to = method.clone();
                        relation.to_type_hint = Some(declared_owner.to_owned());
                        relation.to_qualified_hint = Some(format!("{declared_owner}.{method}"));
                        relation.to_identity_discriminator = None;
                        relation.dispatch = Some(Box::new(rgctl_plugin_api::CallDispatch {
                            kind: if *expression == "base" {
                                rgctl_plugin_api::DispatchKind::Parent
                            } else {
                                rgctl_plugin_api::DispatchKind::SelfReceiver
                            },
                            owner: declared_owner.into(),
                            selector: None,
                        }));
                        relation.indirect_call = false;
                        relation.exact_callable_resolution = true;
                    }
                } else if !relation.indirect_call {
                    let binding =
                        signatures.binding_type(expression, node.start_byte(), visibility);
                    let generic_receiver = binding.is_some_and(|ty| {
                        ty.type_parameters
                            .iter()
                            .any(|parameter| parameter.name == ty.spelling)
                    });
                    if generic_receiver {
                        // A declared generic variable is not a nominal source type
                        // merely because a class has the same spelling.
                        relation.dispatch = None;
                        relation.to_type_hint = None;
                        relation.to_qualified_hint = None;
                        relation.to_identity_discriminator = None;
                        relation.indirect_call = true;
                        relation.exact_callable_resolution = true;
                    } else if let Some(ty) = binding
                        .map(|ty| ty.spelling.as_ref())
                        .or(relation.to_type_hint.as_deref())
                        && let Some(declared_owner) = self.declared_type(ty, owner.receiver)
                    {
                        relation.to_type_hint = Some(declared_owner.clone());
                        relation.to_qualified_hint = Some(format!("{declared_owner}.{method}"));
                        if !self.partial_types.contains(&declared_owner) {
                            relation.dispatch = Some(Box::new(rgctl_plugin_api::CallDispatch {
                                kind: rgctl_plugin_api::DispatchKind::Receiver,
                                owner: declared_owner.into(),
                                selector: None,
                            }));
                        }
                    } else if matches!(*expression, "parent" | "super") {
                        // These are ordinary C# identifiers, not parent-call syntax.
                        relation.to_type_hint = None;
                        relation.to_qualified_hint = None;
                    }
                }
            }
        }
    }
}

/// Parent selection is authoritative; a later local signature guess may
/// describe the child slot and must not masquerade as the ancestor's identity.
pub(crate) fn finalize_dispatch(relations: &mut [Relation]) {
    for relation in relations {
        if relation
            .dispatch
            .as_deref()
            .is_some_and(|dispatch| dispatch.kind == rgctl_plugin_api::DispatchKind::Parent)
        {
            relation.to_identity_discriminator = None;
        }
    }
}

pub(crate) fn definition(owner: &Symbol, member: &Symbol) -> Relation {
    Relation {
        from: owner
            .qualified_name
            .clone()
            .unwrap_or_else(|| owner.name.clone()),
        to: member
            .qualified_name
            .clone()
            .unwrap_or_else(|| member.name.clone()),
        relation_type: RelationType::Defines,
        location: member.location.clone(),
        from_identity_discriminator: owner.identity_discriminator_str().map(Into::into),
        to_identity_discriminator: member.identity_discriminator_str().map(Into::into),
        language: Some("csharp".into()),
        ..Default::default()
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
        .trim_end_matches(';')
        .trim();
    let text = text
        .strip_prefix("global ")
        .unwrap_or(text)
        .strip_prefix("using ")?
        .trim();
    let (local, target) = text.split_once('=')?;
    let (local, target) = (local.trim(), target.trim().trim_start_matches("global::"));
    if local.is_empty() || target.is_empty() {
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

fn match_signature(
    declaration: &rgctl_plugin_api::CallableSignature,
    call: &rgctl_plugin_api::CallSignature,
) -> rgctl_plugin_api::SignatureMatch {
    rgctl_plugin_api::match_call(
        rgctl_plugin_api::SignatureDialect::CSharp,
        declaration,
        call,
    )
}

/// C# class overrides require the keyword; interface implementation does not.
/// A new slot may implement a direct interface while hiding a class member.
pub(crate) fn override_capability(
    node: Node<'_>,
    symbol: &mut Symbol,
    containing_interface: bool,
    explicit_interface: bool,
) {
    use rgctl_plugin_api::OverrideCapability;
    let has = |token: &str| symbol.modifiers.iter().any(|modifier| modifier == token);
    if node.kind() != "method_declaration" || has("static") || has("private") {
        symbol.override_capability = Some(OverrideCapability::NONE);
        return;
    }
    let public_contract = explicit_interface || containing_interface || has("public");
    symbol.override_capability = Some(OverrideCapability {
        class: has("override") && !explicit_interface,
        interface: public_contract,
        inheritable: !has("sealed")
            && !explicit_interface
            && (containing_interface || has("virtual") || has("abstract") || has("override")),
    });
}

/// Names and declaration spans are indexed once, independent of method lookup.
pub(crate) struct Hierarchy<'a> {
    declarations: HashMap<u32, &'a Symbol>,
    types: HashMap<&'a str, rgctl_plugin_api::SymbolType>,
}
impl<'a> Hierarchy<'a> {
    pub(crate) fn new(symbols: &'a [Symbol]) -> Self {
        let mut declarations = HashMap::new();
        let mut types = HashMap::new();
        for symbol in symbols {
            if !matches!(
                symbol.symbol_type,
                rgctl_plugin_api::SymbolType::Class
                    | rgctl_plugin_api::SymbolType::Interface
                    | rgctl_plugin_api::SymbolType::Struct
            ) {
                continue;
            }
            if let Some(start) = symbol.start_byte {
                declarations.insert(start, symbol);
            }
            if let Some(name) = symbol.qualified_name.as_deref() {
                types.insert(name, symbol.symbol_type);
            }
        }
        Self {
            declarations,
            types,
        }
    }

    fn target(&self, raw: &str, owner: &str) -> String {
        let mut outer = String::with_capacity(raw.len());
        let mut depth = 0usize;
        for character in raw.trim().trim_start_matches("global::").chars() {
            match character {
                '<' => depth += 1,
                '>' => depth = depth.saturating_sub(1),
                '(' if depth == 0 => break,
                _ if depth == 0 && !character.is_whitespace() => outer.push(character),
                _ => {}
            }
        }
        if outer.contains('.') || outer.contains("::") {
            return outer;
        }
        if let Some((namespace, _)) = owner.rsplit_once('.') {
            let qualified = format!("{namespace}.{outer}");
            if self.types.contains_key(qualified.as_str())
                || !self.types.contains_key(outer.as_str())
            {
                return qualified;
            }
        }
        outer
    }

    pub(crate) fn relations(
        &self,
        declaration: Node<'_>,
        source: &[u8],
        file_path: &std::path::Path,
        relations: &mut Vec<Relation>,
    ) {
        use rgctl_plugin_api::{HeritageKind, SymbolType};
        let Some(owner) = u32::try_from(declaration.start_byte())
            .ok()
            .and_then(|start| self.declarations.get(&start))
        else {
            return;
        };
        let Some(owner_name) = owner.qualified_name.as_deref() else {
            return;
        };
        let mut cursor = declaration.walk();
        let bases = declaration.child_by_field_name("bases").or_else(|| {
            declaration
                .named_children(&mut cursor)
                .find(|child| child.kind() == "base_list")
        });
        let Some(bases) = bases else {
            return;
        };
        let mut cursor = bases.walk();
        for (position, base) in bases.named_children(&mut cursor).enumerate() {
            let Ok(raw) = base.utf8_text(source) else {
                continue;
            };
            let target = self.target(raw, owner_name);
            if target.is_empty() {
                continue;
            }
            let interface_owner = owner.symbol_type == SymbolType::Interface;
            let interface_only = declaration.kind() == "struct_declaration"
                || declaration.kind() == "record_declaration"
                    && (0..declaration.child_count()).any(|index| {
                        declaration
                            .child(index)
                            .is_some_and(|child| child.kind() == "struct")
                    });
            let interface_target = self.types.get(target.as_str()) == Some(&SymbolType::Interface);
            let known_class = self
                .types
                .get(target.as_str())
                .is_some_and(|kind| *kind != SymbolType::Interface);
            let relation_type =
                if interface_owner || !interface_only && position == 0 && !interface_target {
                    RelationType::Extends
                } else {
                    RelationType::Implements
                };
            relations.push(Relation {
                from: owner_name.to_owned(),
                to: target.clone(),
                relation_type,
                location: crate::plugin::source_location(base, &file_path.to_string_lossy()),
                to_qualified_hint: Some(target),
                heritage_kind: if interface_owner
                    || interface_only
                    || interface_target
                    || position > 0
                {
                    Some(HeritageKind::Interface)
                } else if known_class {
                    Some(HeritageKind::Class)
                } else {
                    None
                },
                language: Some("csharp".into()),
                ..Default::default()
            });
        }
    }
}
