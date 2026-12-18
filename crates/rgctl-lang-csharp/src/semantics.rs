//! C# callable ownership and block-local function bindings.
use rgctl_plugin_api::{
    CallNamespace, LanguageSemantics, QualifiedNameOrigin, Relation, RelationType, Symbol,
    no_additional_bindings,
};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 8,
    signature_matcher: Some(match_signature),
    ..LanguageSemantics::new(
        "csharp",
        CallNamespace::Values,
        true,
        no_additional_bindings,
    )
};

/// A member selector requires receiver proof before direct graph resolution.
pub(crate) fn call_binding(node: Node<'_>) -> rgctl_plugin_api::CallBinding {
    match node.child_by_field_name("function").map(|head| head.kind()) {
        Some("member_access_expression" | "member_binding_expression") => {
            rgctl_plugin_api::CallBinding::Receiver
        }
        _ => rgctl_plugin_api::CallBinding::Named,
    }
}

/// Source identity allocation and indexed receiver evidence. Lexical call
/// lookup is supplied by the shared native binding collector.
type NominalConstraintBounds = Option<Vec<Box<str>>>;
type DeclarationConstraintBounds = HashMap<Box<str>, NominalConstraintBounds>;

#[derive(Default)]
pub(crate) struct LocalCallables<'source> {
    ordinals: HashMap<(usize, &'source str), u32>,
    fields: HashMap<String, HashMap<String, Option<String>>>,
    types: HashMap<String, rgctl_plugin_api::SymbolType>,
    partial_types: HashSet<String>,
    constraint_bounds: HashMap<u32, DeclarationConstraintBounds>,
    namespace_scopes: Vec<NamespaceScope>,
    namespace_prefixes: Vec<Vec<Vec<Box<str>>>>,
    direct_namespace_prefixes: Vec<Vec<Vec<Box<str>>>>,
    type_contexts: HashMap<u32, TypeContext>,
    alias_targets: HashMap<u32, AliasTarget>,
    nested_types: HashMap<String, HashMap<String, String>>,
    nested_type_names: HashSet<String>,
}

#[derive(Default)]
struct NamespaceScope {
    prefix: String,
    parent: Option<usize>,
    imports: Vec<String>,
}

struct TypeContext {
    namespace: usize,
    owners: Vec<String>,
}

struct AliasTarget {
    spelling: String,
    namespace: usize,
}

pub(crate) struct CallOwner<'a> {
    pub(crate) from: &'a Symbol,
    pub(crate) receiver: Option<&'a Symbol>,
}

impl<'source> LocalCallables<'source> {
    pub(crate) fn index_fields(&mut self, root: Node<'_>, source: &[u8], symbols: &[Symbol]) {
        // Scope ownership and using directives are indexed once. Type lookup
        // later emits exact candidate groups without scanning declarations.
        self.namespace_scopes.push(NamespaceScope::default());
        let type_names: HashMap<_, _> = symbols
            .iter()
            .filter_map(|symbol| {
                Some((
                    symbol.start_byte? as usize,
                    symbol.qualified_name.as_deref()?,
                ))
            })
            .collect();
        let mut stack = vec![(root, 0usize)];
        let mut namespaces = vec![(root.end_byte(), 0usize)];
        let mut types: Vec<(usize, String)> = Vec::new();
        while let Some((node, depth)) = stack.pop() {
            if depth > 2048 {
                continue;
            }
            while namespaces.len() > 1
                && namespaces
                    .last()
                    .is_some_and(|(end, _)| *end <= node.start_byte())
            {
                namespaces.pop();
            }
            while types
                .last()
                .is_some_and(|(end, _)| *end <= node.start_byte())
            {
                types.pop();
            }
            let mut namespace = namespaces.last().map_or(0, |(_, namespace)| *namespace);
            if matches!(
                node.kind(),
                "namespace_declaration" | "file_scoped_namespace_declaration"
            ) {
                if let Some(name) = crate::plugin::namespace_name(node, source) {
                    for part in name.split('.') {
                        let parent = &self.namespace_scopes[namespace].prefix;
                        let prefix = if parent.is_empty() {
                            part.to_owned()
                        } else {
                            format!("{parent}.{part}")
                        };
                        let index = self.namespace_scopes.len();
                        self.namespace_scopes.push(NamespaceScope {
                            prefix,
                            parent: Some(namespace),
                            imports: Vec::new(),
                        });
                        namespace = index;
                    }
                    let end = if node.kind() == "file_scoped_namespace_declaration" {
                        root.end_byte()
                    } else {
                        node.end_byte()
                    };
                    namespaces.push((end, namespace));
                }
            } else if matches!(
                node.kind(),
                "class_declaration"
                    | "struct_declaration"
                    | "record_declaration"
                    | "interface_declaration"
            ) {
                if let Some(name) = type_names.get(&node.start_byte()) {
                    if let Some((_, owner)) = types.last()
                        && let Some(local) = node
                            .child_by_field_name("name")
                            .and_then(|name| name.utf8_text(source).ok())
                    {
                        self.nested_types
                            .entry(owner.clone())
                            .or_default()
                            .insert(local.to_owned(), (*name).to_owned());
                        self.nested_type_names.insert((*name).to_owned());
                    }
                    types.push((node.end_byte(), (*name).to_owned()));
                }
                if let Ok(start) = u32::try_from(node.start_byte()) {
                    self.type_contexts.insert(
                        start,
                        TypeContext {
                            namespace,
                            owners: types.iter().rev().map(|(_, name)| name.clone()).collect(),
                        },
                    );
                }
            } else if node.kind() == "using_directive" {
                if let Ok(raw) = node.utf8_text(source) {
                    let text = raw.trim().strip_prefix("global ").unwrap_or(raw.trim());
                    if let Some(text) = text.strip_prefix("using ") {
                        let text = text.trim().trim_end_matches(';').trim();
                        if let Some((_, target)) = text.split_once('=') {
                            if let Ok(start) = u32::try_from(node.start_byte()) {
                                self.alias_targets.insert(
                                    start,
                                    AliasTarget {
                                        spelling: target.trim().to_owned(),
                                        namespace,
                                    },
                                );
                            }
                        } else if !text.starts_with("static ") && !text.is_empty() {
                            self.namespace_scopes[namespace]
                                .imports
                                .push(text.to_owned());
                        }
                    }
                }
            }
            let mut cursor = node.walk();
            let start = stack.len();
            for child in node.named_children(&mut cursor) {
                stack.push((child, depth + 1));
            }
            stack[start..].reverse();
        }
        self.namespace_prefixes = (0..self.namespace_scopes.len())
            .map(|scope| self.build_namespace_lookup("", scope, true))
            .collect();
        self.direct_namespace_prefixes = (0..self.namespace_scopes.len())
            .map(|scope| self.build_namespace_lookup("", scope, false))
            .collect();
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

        // Expand generic-parameter chains once per declaration. Each call only
        // looks up its receiver's already-flattened nominal contract bounds.
        for symbol in symbols {
            let Some((start, signature)) =
                symbol.start_byte.zip(symbol.callable_signature.as_deref())
            else {
                continue;
            };
            let parameters = signature
                .type_parameters
                .iter()
                .chain(&signature.owner_type_parameters);
            let bounds = parameters
                .map(|parameter| {
                    (
                        parameter.name.clone(),
                        nominal_constraint_bounds(signature, parameter),
                    )
                })
                .collect::<HashMap<_, _>>();
            if !bounds.is_empty() {
                self.constraint_bounds.insert(start, bounds);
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

    fn qualified(prefix: &str, raw: &str) -> Box<str> {
        if prefix.is_empty() {
            raw.into()
        } else if raw.is_empty() {
            prefix.into()
        } else {
            format!("{prefix}.{raw}").into()
        }
    }

    fn build_namespace_lookup(
        &self,
        raw: &str,
        namespace: usize,
        include_imports: bool,
    ) -> Vec<Vec<Box<str>>> {
        if let Some(global) = raw.strip_prefix("global::") {
            return vec![vec![global.into()]];
        }
        let mut groups = Vec::new();
        let mut scope = Some(namespace);
        while let Some(index) = scope {
            let current = &self.namespace_scopes[index];
            groups.push(vec![Self::qualified(&current.prefix, raw)]);
            if include_imports && !current.imports.is_empty() {
                // Directives at one lexical namespace level are equal-priority
                // candidates. Relative namespace paths are expanded at their
                // declaration scope, never by a repository basename search.
                let mut import_scope = Some(index);
                let mut imported = Vec::new();
                while let Some(import_index) = import_scope {
                    let import_context = &self.namespace_scopes[import_index];
                    for target in &current.imports {
                        if let Some(global) = target.strip_prefix("global::") {
                            if import_index == index {
                                imported.push(Self::qualified(global, raw));
                            }
                        } else {
                            let prefix = Self::qualified(&import_context.prefix, target);
                            imported.push(Self::qualified(&prefix, raw));
                        }
                    }
                    import_scope = import_context.parent;
                }
                imported.sort();
                imported.dedup();
                if !imported.is_empty() {
                    groups.push(imported);
                }
            }
            scope = current.parent;
        }
        groups
    }

    fn namespace_lookup(
        &self,
        raw: &str,
        namespace: usize,
        include_imports: bool,
    ) -> Vec<Vec<Box<str>>> {
        if let Some(global) = raw.strip_prefix("global::") {
            return vec![vec![global.into()]];
        }
        let prefixes = if include_imports {
            &self.namespace_prefixes[namespace]
        } else {
            &self.direct_namespace_prefixes[namespace]
        };
        prefixes
            .iter()
            .map(|group| {
                group
                    .iter()
                    .map(|prefix| Self::qualified(prefix, raw))
                    .collect()
            })
            .collect()
    }

    /// Only source-authorized namespace/type families enter pass-2 lookup.
    fn source_type_lookup(
        &self,
        raw: &str,
        receiver: Option<&Symbol>,
        imports: &rgctl_plugin_api::ImportCallIndex<'_>,
        at: usize,
    ) -> Option<Box<rgctl_plugin_api::ReceiverTypeLookup>> {
        let raw = raw.trim();
        let raw = raw.split('<').next().unwrap_or(raw).trim();
        if raw.is_empty() || matches!(raw, "dynamic" | "var") || raw.contains(['[', ']', '?', '('])
        {
            return None;
        }
        if let Some(global) = raw.strip_prefix("global::") {
            return Some(Box::new(rgctl_plugin_api::ReceiverTypeLookup {
                scopes: vec![vec![global.into()]],
                field_chain: Vec::new(),
            }));
        }
        let (local, suffix) = raw.split_once('.').unwrap_or((raw, ""));
        let context = receiver
            .and_then(|receiver| receiver.start_byte)
            .and_then(|start| self.type_contexts.get(&start));
        let mut scopes = Vec::new();
        if let Some(context) = context {
            for owner in &context.owners {
                if let Some(nested) = self
                    .nested_types
                    .get(owner)
                    .and_then(|types| types.get(local))
                {
                    let nested = if suffix.is_empty() {
                        nested.clone().into_boxed_str()
                    } else {
                        Self::qualified(nested, suffix)
                    };
                    // Existing nested declaration QNames may omit outer types.
                    // This is exact AST ownership, not a basename guess.
                    scopes.push(vec![nested]);
                    return Some(Box::new(rgctl_plugin_api::ReceiverTypeLookup {
                        scopes,
                        field_chain: Vec::new(),
                    }));
                }
                scopes.push(vec![Self::qualified(owner, raw)]);
            }
        }
        if let Some(alias) = imports.select(local, None, u32::try_from(at).ok()?) {
            let target = self.alias_targets.get(&alias.binding_start)?;
            let mut namespace = Some(context.map_or(0, |context| context.namespace));
            while let Some(index) = namespace {
                if index == target.namespace {
                    break;
                }
                let current = &self.namespace_scopes[index];
                let count = 1 + usize::from(!current.imports.is_empty());
                for group in self.namespace_prefixes[index].iter().take(count) {
                    scopes.push(
                        group
                            .iter()
                            .map(|prefix| Self::qualified(prefix, raw))
                            .collect(),
                    );
                }
                namespace = current.parent;
            }
            if !alias.unresolved {
                scopes.extend(self.alias_lookup(alias.binding_start, suffix)?.scopes);
            }
            return Some(Box::new(rgctl_plugin_api::ReceiverTypeLookup {
                scopes,
                field_chain: Vec::new(),
            }));
        }
        scopes.extend(self.namespace_lookup(
            raw,
            context.map_or(0, |context| context.namespace),
            true,
        ));
        Some(Box::new(rgctl_plugin_api::ReceiverTypeLookup {
            scopes,
            field_chain: Vec::new(),
        }))
    }

    fn alias_lookup(
        &self,
        start: u32,
        suffix: &str,
    ) -> Option<Box<rgctl_plugin_api::ReceiverTypeLookup>> {
        let target = self.alias_targets.get(&start)?;
        let spelling = if suffix.is_empty() {
            target.spelling.clone()
        } else {
            format!("{}.{suffix}", target.spelling)
        };
        Some(Box::new(rgctl_plugin_api::ReceiverTypeLookup {
            scopes: self.namespace_lookup(&spelling, target.namespace, false),
            field_chain: Vec::new(),
        }))
    }

    pub(crate) fn attach_import_call(
        &self,
        call: rgctl_plugin_api::ImportCall,
        relation: &mut Relation,
    ) {
        let suffix = call
            .member
            .as_deref()
            .and_then(|member| member.rsplit_once('.'))
            .map_or("", |(prefix, _)| prefix);
        if relation
            .receiver_type_lookup
            .as_ref()
            .and_then(|lookup| lookup.scopes.first())
            .is_some_and(|group| {
                group.len() == 1 && self.nested_type_names.contains(group[0].as_ref())
            })
        {
            // A lexical nested type hides the namespace alias entirely.
            return;
        }
        if relation.receiver_type_lookup.is_none() {
            relation.receiver_type_lookup = (!call.unresolved)
                .then(|| self.alias_lookup(call.binding_start, suffix))
                .flatten();
        }
        relation.call_binding = rgctl_plugin_api::CallBinding::Receiver;
        relation.dispatch = None;
        relation.to_identity_discriminator = None;
        relation.import_call = Some(Box::new(call));
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn annotate_call(
        &self,
        node: Node<'_>,
        source: &[u8],
        owner: CallOwner<'_>,
        visibility: &rgctl_plugin_api::BindingVisibility<'_>,
        signatures: &crate::signature::Index,
        imports: &rgctl_plugin_api::ImportCallIndex<'_>,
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
                        // A type variable authorizes its declared contract only,
                        // never a nominal type named T or runtime implementations.
                        let bounds = owner
                            .from
                            .start_byte
                            .and_then(|start| self.constraint_bounds.get(&start))
                            .and_then(|parameters| {
                                binding.and_then(|ty| parameters.get(ty.spelling.as_ref()))
                            })
                            .and_then(Option::as_deref);
                        let contracts = bounds.and_then(|bounds| {
                            bounds
                                .iter()
                                .map(|bound| {
                                    self.source_type_lookup(
                                        bound,
                                        owner.receiver,
                                        imports,
                                        node.start_byte(),
                                    )
                                    .map(|lookup| *lookup)
                                })
                                .collect::<Option<Vec<_>>>()
                        });
                        relation.to = method.clone();
                        relation.dispatch = None;
                        relation.receiver_type_lookup = None;
                        relation.receiver_type_constraints = None;
                        if let Some(mut contracts) = contracts {
                            if contracts.len() == 1 {
                                relation.receiver_type_lookup = contracts.pop().map(Box::new);
                            } else if !contracts.is_empty() {
                                relation.receiver_type_constraints =
                                    Some(contracts.into_boxed_slice());
                            }
                        }
                        relation.to_type_hint = None;
                        relation.to_qualified_hint = None;
                        relation.to_identity_discriminator = None;
                        relation.indirect_call = false;
                        relation.exact_callable_resolution = true;
                    } else if let Some(ty) = binding
                        .map(|ty| ty.spelling.as_ref())
                        .or_else(|| {
                            visibility
                                .binding_at(expression, node.start_byte())
                                .is_none()
                                .then_some(*expression)
                                .filter(|name| {
                                    self.declared_type(name, owner.receiver).is_some()
                                        || imports
                                            .select(
                                                name.split('.').next().unwrap_or(name),
                                                None,
                                                u32::try_from(node.start_byte())
                                                    .unwrap_or(u32::MAX),
                                            )
                                            .is_some()
                                })
                        })
                        .or_else(|| {
                            member.and_then(|(expr_node, _)| {
                                infer_csharp_fluent_receiver_type(
                                    expr_node, source, signatures, visibility,
                                )
                            })
                        })
                        .or_else(|| {
                            (!relation.inferred_callable_owner)
                                .then_some(relation.to_type_hint.as_deref())
                                .flatten()
                        })
                        && let Some(lookup) =
                            self.source_type_lookup(ty, owner.receiver, imports, node.start_byte())
                    {
                        let partial = self
                            .declared_type(ty, owner.receiver)
                            .filter(|owner| self.partial_types.contains(owner));
                        relation.to = method.clone();
                        // Retain native source hints for extraction consumers;
                        // the ordered lookup proof alone authorizes the owner.
                        relation.to_identity_discriminator = None;
                        relation.dispatch = None;
                        if let Some(partial) = partial {
                            relation.call_binding = rgctl_plugin_api::CallBinding::Qualified;
                            relation.to_qualified_hint = Some(format!("{partial}.{method}"));
                            relation.receiver_type_lookup = None;
                        } else {
                            relation.receiver_type_lookup = Some(lookup);
                        }
                    } else if let Some(lookup) = member.and_then(|(expr_node, _)| {
                        self.resolve_member_field_chain_lookup(
                            expr_node,
                            source,
                            owner.receiver,
                            visibility,
                            signatures,
                            imports,
                            node.start_byte(),
                        )
                    }) {
                        relation.to = method.clone();
                        relation.to_identity_discriminator = None;
                        relation.dispatch = None;
                        relation.receiver_type_lookup = Some(lookup);
                        relation.indirect_call = false;
                        relation.exact_callable_resolution = true;
                    } else if matches!(*expression, "parent" | "super") {
                        // These are ordinary C# identifiers, not parent-call syntax.
                        relation.to_type_hint = None;
                        relation.to_qualified_hint = None;
                    }
                }
            }
        }
    }
    fn field_type_for_owner(&self, owner: &str, field: &str) -> Option<Option<&str>> {
        let simple = owner
            .split('<')
            .next()
            .unwrap_or(owner)
            .trim()
            .trim_end_matches('?');
        if let Some(fields) = self.fields.get(simple) {
            return fields.get(field).map(Option::as_deref);
        }
        let leaf = simple.rsplit('.').next().unwrap_or(simple);
        let mut found: Option<Option<&str>> = None;
        for (owner_qn, fields) in &self.fields {
            if owner_qn.rsplit('.').next() == Some(leaf)
                && let Some(ty) = fields.get(field)
            {
                if found.is_some() {
                    return None;
                }
                found = Some(ty.as_deref());
            }
        }
        found
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_member_field_chain_lookup(
        &self,
        expr: Node<'_>,
        source: &[u8],
        enclosing: Option<&Symbol>,
        visibility: &rgctl_plugin_api::BindingVisibility<'_>,
        signatures: &crate::signature::Index,
        imports: &rgctl_plugin_api::ImportCallIndex<'_>,
        at: usize,
    ) -> Option<Box<rgctl_plugin_api::ReceiverTypeLookup>> {
        if expr.kind() != "member_access_expression" {
            return None;
        }
        let mut field_chain = [""; 16];
        let mut field_len = 0usize;
        let mut cur = expr;
        for _ in 0..16 {
            if cur.kind() != "member_access_expression" {
                break;
            }
            let fname = cur
                .child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .trim();
            if fname.is_empty() {
                return None;
            }
            let inner = cur.child_by_field_name("expression")?;
            field_chain[field_len] = fname;
            field_len += 1;
            cur = inner;
        }
        if field_len == 0 || cur.kind() == "member_access_expression" {
            return None;
        }
        let field_chain = &field_chain[..field_len];
        let mut cur_type: String = if cur.kind() == "this_expression"
            || cur.utf8_text(source).ok().map(str::trim) == Some("this")
        {
            let recv = enclosing?;
            recv.qualified_name
                .as_deref()
                .unwrap_or(&recv.name)
                .to_owned()
        } else if cur.kind() == "identifier" {
            let ident = cur.utf8_text(source).ok()?.trim();
            signatures
                .binding_type(ident, at, visibility)?
                .spelling
                .to_string()
        } else {
            infer_csharp_fluent_receiver_type(cur, source, signatures, visibility)?.to_owned()
        };

        let mut idx = field_chain.len();
        while idx > 0 {
            idx -= 1;
            let fname = field_chain[idx];
            match self.field_type_for_owner(&cur_type, fname) {
                Some(Some(next_ty)) => {
                    cur_type = next_ty.trim().trim_end_matches('?').to_owned();
                }
                Some(None) => return None,
                None => {
                    let mut lookup = self.source_type_lookup(&cur_type, enclosing, imports, at)?;
                    for rem in (0..=idx).rev() {
                        lookup.field_chain.push(field_chain[rem].into());
                    }
                    return Some(lookup);
                }
            }
        }
        self.source_type_lookup(&cur_type, enclosing, imports, at)
    }
}

/// Iteratively infer a receiver type from C# `new T()`, static factories (`T.Create()`),
/// and fluent builder chains (`new Builder().WithX()`, `builder.WithX()`).
fn infer_csharp_fluent_receiver_type<'a>(
    mut expr: Node<'_>,
    source: &'a [u8],
    signatures: &'a crate::signature::Index,
    visibility: &rgctl_plugin_api::BindingVisibility<'_>,
) -> Option<&'a str> {
    if !matches!(
        expr.kind(),
        "object_creation_expression"
            | "invocation_expression"
            | "parenthesized_expression"
            | "await_expression"
    ) {
        return None;
    }
    for _ in 0..32 {
        match expr.kind() {
            "parenthesized_expression" | "await_expression" => {
                expr = expr.named_child(0)?;
            }
            "object_creation_expression" => {
                let ty = expr
                    .child_by_field_name("type")?
                    .utf8_text(source)
                    .ok()?
                    .trim();
                return (!ty.is_empty()).then_some(ty);
            }
            "invocation_expression" => {
                let func = expr.child_by_field_name("function")?;
                if func.kind() != "member_access_expression" {
                    return None;
                }
                let method = func
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                    .map(str::trim)?;
                let inner = func.child_by_field_name("expression")?;
                if rgctl_plugin_helpers::is_factory_constructor_method(method)
                    && matches!(inner.kind(), "identifier" | "member_access_expression")
                    && let Ok(raw_ty) = inner.utf8_text(source)
                {
                    let raw_ty = raw_ty.trim();
                    let leaf = raw_ty.rsplit('.').next().unwrap_or(raw_ty);
                    if rgctl_plugin_helpers::is_user_type_name(leaf) {
                        return Some(raw_ty);
                    }
                }
                if rgctl_plugin_helpers::is_fluent_builder_method(method) {
                    expr = inner;
                    continue;
                }
                return None;
            }
            "identifier" => {
                let name = expr.utf8_text(source).ok()?.trim();
                return signatures
                    .binding_type(name, expr.start_byte(), visibility)
                    .map(|ty| ty.spelling.as_ref());
            }
            _ => return None,
        }
    }
    None
}

/// Expand conjunctions such as `T : U` / `U : ILeft, IRight` without
/// treating a type parameter as a nominal source type named U. Parameter owners
/// retain lexical scope; a method parameter must not supply a class constraint.
fn nominal_constraint_bounds(
    signature: &rgctl_plugin_api::CallableSignature,
    parameter: &rgctl_plugin_api::SignatureTypeParameter,
) -> Option<Vec<Box<str>>> {
    let mut pending = vec![(parameter, 0usize)];
    let mut expanded = HashSet::new();
    let mut nominal = Vec::new();
    while let Some((parameter, depth)) = pending.pop() {
        if depth > 2048 {
            return None;
        }
        if parameter.bounds.is_empty() {
            continue;
        }
        if !expanded.insert((parameter.owner.as_ref(), parameter.name.as_ref())) {
            continue;
        }
        for bound in &parameter.bounds {
            let same_owner = signature
                .type_parameters
                .iter()
                .chain(&signature.owner_type_parameters)
                .find(|candidate| candidate.name == *bound && candidate.owner == parameter.owner);
            let inherited = signature
                .owner_type_parameters
                .iter()
                .find(|candidate| candidate.name == *bound);
            if let Some(parameter) = same_owner.or(inherited) {
                pending.push((parameter, depth + 1));
            } else if signature
                .type_parameters
                .iter()
                .any(|candidate| candidate.name == *bound)
            {
                // The matching spelling belongs to a different lexical owner.
                // Missing owner evidence cannot authorize a nominal fallback.
                return None;
            } else {
                nominal.push(bound.clone());
            }
        }
    }
    nominal.sort_unstable();
    nominal.dedup();
    (!nominal.is_empty()).then_some(nominal)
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
