//! Source adapters for the shared UUID-based override resolver.
use super::*;
use rgctl_graph::override_resolution::{OverrideConstraint, OverrideMethod};
use rgctl_plugin_api::{
    DispatchKind, DispatchPolicy, DispatchTypeKind, HeritageKind, OverrideCapability,
};

pub(super) struct PendingMethod {
    id: Uuid,
    owner: Box<str>,
    file: u32,
    name: Box<str>,
    identity: Option<Box<str>>,
    capability: OverrideCapability,
    constraint: Option<Box<str>>,
    signature_family: bool,
    declaration: bool,
}
pub(super) fn capability(symbol: &Symbol) -> OverrideCapability {
    if symbol.override_identity_str() == Some("")
        || matches!(
            symbol.name.as_str(),
            "<clinit>" | "<instanceinit>" | "<init>"
        )
    {
        OverrideCapability::NONE
    } else {
        symbol.override_capability.unwrap_or_default()
    }
}
impl GraphBuilder {
    pub(crate) fn register_dispatch_policy(&mut self, file: &str, policy: DispatchPolicy) {
        let file_id = self.intern_file(file);
        self.dispatch_policies.insert(file_id, policy);
    }
    pub(super) fn index_dispatch_symbol(
        &mut self,
        symbol: &Symbol,
        node: SymbolNodeParts<'_>,
        file: u32,
    ) {
        let is_type = matches!(
            node.node_type,
            NodeType::Class
                | NodeType::Struct
                | NodeType::Interface
                | NodeType::Enum
                | NodeType::Module
                | NodeType::Annotation
        );
        if is_type || (node.node_type == NodeType::TypeAlias && symbol.language_str() == Some("go"))
        {
            let kind = symbol.dispatch_kind.unwrap_or(
                if matches!(node.node_type, NodeType::Interface | NodeType::Annotation) {
                    DispatchTypeKind::Interface
                } else {
                    DispatchTypeKind::Class
                },
            );
            let policy = self
                .dispatch_policies
                .get(&file)
                .copied()
                .unwrap_or_default();
            self.override_resolver.add_type(node.id, kind, policy);
            self.dispatch_type_kinds.insert(node.id, kind);
            self.dispatch_type_names.insert(
                node.id,
                symbol
                    .qualified_name
                    .as_deref()
                    .unwrap_or(&symbol.name)
                    .into(),
            );
            if matches!(
                node.node_type,
                NodeType::Struct | NodeType::Class | NodeType::Interface
            ) && let Some(lang) = symbol
                .language_str()
                .or_else(|| self.import_file_languages.get(&file).map(AsRef::as_ref))
                .or_else(|| self.file_str(file).and_then(infer_dispatch_lang_from_path))
                && matches!(
                    lang,
                    "rust" | "java" | "csharp" | "typescript" | "kotlin" | "python" | "cpp"
                )
                && !symbol.fields.is_empty()
            {
                for field in &symbol.fields {
                    if let Some(raw_ty) = field.field_type.as_deref()
                        && let Some(cleaned) = clean_field_type_for_lang(lang, raw_ty)
                    {
                        self.type_field_types.insert(
                            (node.id, field.name.as_str().into()),
                            (cleaned.into(), file),
                        );
                    }
                }
            }
            self.dispatch_ready = false;
        }
        if !matches!(
            symbol.symbol_type,
            SymbolType::Function | SymbolType::Method
        ) || symbol.is_superseded_definition()
            || (symbol.qualified_name_origin != rgctl_plugin_api::QualifiedNameOrigin::Native
                && symbol.dispatch_owner.is_none())
        {
            return;
        }
        let Some((inferred_owner, method)) = symbol
            .qualified_name
            .as_deref()
            .and_then(split_owner_method)
        else {
            return;
        };
        self.pending_override_methods.push(PendingMethod {
            id: node.id,
            owner: symbol
                .dispatch_owner
                .as_deref()
                .unwrap_or(inferred_owner)
                .into(),
            file,
            name: method.into(),
            identity: symbol
                .override_identity_str()
                .or_else(|| symbol.identity_discriminator_str())
                .filter(|s| !s.is_empty())
                .map(Into::into),
            capability: capability(symbol),
            constraint: symbol.override_owner_str().map(Into::into),
            signature_family: symbol.language_str() == Some("typescript"),
            declaration: symbol.callable_role_str() == Some("declaration"),
        });
        self.dispatch_ready = false;
    }
    pub(super) fn resolve_dispatch_type(&self, name: &str, file: Option<&str>) -> Option<Uuid> {
        let ids = self
            .symbols_by_qualified
            .get(name)
            .map(SmallVec::as_slice)
            .or_else(|| {
                (!name.contains('.') && !name.contains("::"))
                    .then(|| self.symbols_by_suffix.get(name).map(SmallVec::as_slice))
                    .flatten()
            })?;
        let eligible = |id: &Uuid| {
            self.dispatch_type_kinds.contains_key(id) && !self.external_stub_ids.contains(id)
        };
        if let Some(file) = file
            && let Some(local) = unique_matching(ids, |id| {
                eligible(id)
                    && self
                        .symbol_files
                        .get(id)
                        .and_then(|index| self.file_str(*index))
                        == Some(file)
            })
        {
            return Some(local);
        }
        unique_matching(ids, eligible)
    }
    /// Typed receiver/owner facts never bind through a globally unique suffix.
    fn resolve_exact_dispatch_type(&self, name: &str, file: Option<&str>) -> Option<Uuid> {
        self.resolve_exact_dispatch_type_for_call(name, file, None)
    }

    fn resolve_exact_dispatch_type_for_call(
        &self,
        name: &str,
        file: Option<&str>,
        proof: Option<&Relation>,
    ) -> Option<Uuid> {
        let eligible = |id: &Uuid| {
            self.dispatch_type_kinds.contains_key(id)
                && !self.external_stub_ids.contains(id)
                && proof.is_none_or(|relation| self.call_language_compatible(id, relation))
        };
        // Go methods may be declared in any file of the receiver's package.
        if !name.contains('.')
            && let Some(anchor) = file
            && let Some(file_id) = self.lookup_file_id(anchor)
            && self
                .import_file_languages
                .get(&file_id)
                .is_some_and(|l| l.as_ref() == "go")
        {
            if let Some(packages) = self.go_package_ids_cache.as_ref()
                && let Some(&package_id) = packages.get(&file_id)
                && let Some(ids) = self
                    .go_owners_cache
                    .get(&package_id)
                    .and_then(|m| m.get(name))
            {
                return unique_matching(ids, eligible);
            }
            let directory = std::path::Path::new(anchor).parent();
            let package = self.import_file_modules.get(&file_id);
            let ids = self
                .symbols_by_suffix
                .get(name)
                .or_else(|| self.symbols_by_qualified.get(name))?;
            return unique_matching(ids, |id| {
                eligible(id)
                    && self.symbol_files.get(id).is_some_and(|f| {
                        self.import_file_modules.get(f) == package
                            && self
                                .file_str(*f)
                                .and_then(|p| std::path::Path::new(p).parent())
                                == directory
                    })
            });
        }
        if let Some(ids) = self.symbols_by_qualified.get(name) {
            if let Some(file) = file
                && let Some(local) = unique_matching(ids, |id| {
                    eligible(id)
                        && self
                            .symbol_files
                            .get(id)
                            .and_then(|index| self.file_str(*index))
                            == Some(file)
                })
            {
                return Some(local);
            }
            return unique_matching(ids, eligible);
        }
        let file = file?;
        let ids = self.symbols_by_suffix.get(name)?;
        unique_matching(ids, |id| {
            eligible(id)
                && self
                    .symbol_files
                    .get(id)
                    .and_then(|index| self.file_str(*index))
                    == Some(file)
        })
    }

    pub(super) fn inherited_signature_candidates(&self, chain: &[Uuid], name: &str) -> Vec<Uuid> {
        if chain.len() == 1 {
            return self
                .override_resolver
                .direct_methods(chain[0], name)
                .to_vec();
        }
        let mut candidates = Vec::new();
        let mut hidden: FxHashSet<&str> = FxHashSet::default();
        let mut layer: SmallVec<[&str; 4]> = SmallVec::new();
        for ancestor in chain {
            let direct = self.override_resolver.direct_methods(*ancestor, name);
            if direct.is_empty() {
                continue;
            }
            layer.clear();
            for id in direct {
                let identity = self.method_identities.get(id).map(String::as_str);
                if identity.is_some_and(|identity| hidden.contains(identity)) {
                    continue;
                }
                candidates.push(*id);
                if let Some(identity) = identity {
                    layer.push(identity);
                }
            }
            hidden.extend(layer.drain(..));
        }
        candidates
    }

    fn drain_pending_override_methods(&mut self) {
        if self.pending_override_methods.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_override_methods);
        let mut unresolved = Vec::new();
        let has_pending_go = self.has_go_types
            && pending.iter().any(|m| {
                self.import_file_languages
                    .get(&m.file)
                    .is_some_and(|l| l.as_ref() == "go")
            });
        let run_go_setup = self.has_go_types
            && (has_pending_go || !self.go_embedded_fields.is_empty() || !self.go_dispatch_indexed);
        let packages = if run_go_setup {
            if let Some(cached) = self.go_package_ids_cache.take() {
                cached
            } else {
                self.go_package_ids()
            }
        } else {
            FxHashMap::default()
        };
        let mut go_owners = FxHashMap::<(u32, &str), SmallVec<[Uuid; 1]>>::default();
        if !packages.is_empty() {
            go_owners.reserve(self.dispatch_type_names.len());
            for (id, name) in &self.dispatch_type_names {
                if let Some(package) = self.symbol_files.get(id).and_then(|f| packages.get(f)) {
                    let leaf = name.rsplit('.').next().unwrap_or(name);
                    go_owners.entry((*package, leaf)).or_default().push(*id);
                }
            }
        }
        let aliases = if run_go_setup {
            Self::go_signature_aliases(&self.go_aliases, &self.dispatch_type_names, &packages)
        } else {
            FxHashMap::default()
        };
        let alias_by_id: FxHashMap<_, _> = if run_go_setup {
            self.go_aliases
                .iter()
                .map(|(id, file, rhs)| (*id, (*file, rhs.as_ref())))
                .collect()
        } else {
            FxHashMap::default()
        };
        if !self.go_dispatch_indexed {
            for list in go_owners.values().filter(|ids| ids.len() > 1) {
                if list
                    .iter()
                    .map(|id| self.symbol_files.get(id))
                    .any(|f| f != self.symbol_files.get(&list[0]))
                {
                    for &id in list {
                        self.go_structural.add_conditional_type(id);
                    }
                }
            }
        }
        // The field belongs to this particular source declaration, including a local
        // type shadowing a package type. Do not resolve its owner by simple name.
        for (owner, file, ty) in std::mem::take(&mut self.go_embedded_fields) {
            let name = ty
                .trim_start_matches('*')
                .split('[')
                .next()
                .unwrap_or(&ty)
                .trim();
            if let Some(ids) = packages.get(&file).and_then(|p| go_owners.get(&(*p, name))) {
                for &base in ids {
                    self.override_resolver.add_base(
                        owner,
                        base,
                        rgctl_plugin_api::HeritageKind::Embedding,
                    );
                }
            } else {
                for base in self.go_type_targets(file, name, !name.contains('.')) {
                    self.override_resolver.add_base(
                        owner,
                        base,
                        rgctl_plugin_api::HeritageKind::Embedding,
                    );
                }
            }
        }
        // Nested map allows zero-alloc `&str` probes on cache hits.
        let mut imported: FxHashMap<u32, FxHashMap<Box<str>, Option<Uuid>>> = FxHashMap::default();
        let mut type_ids = self.go_structural.take_type_ids();
        let mut lookup = |builder: &Self, file: u32, name: &str| {
            use super::go_values::TypeTarget;
            let local_package = *packages.get(&file)?;
            let leaf = name.rsplit('.').next()?;
            let local = (!name.contains('.'))
                .then(|| go_owners.get(&(local_package, name)))
                .flatten();
            let (package, defined) = if let Some(ids) = local {
                (local_package, ids.iter().min().copied())
            } else {
                // A builtin or local predeclared name cannot be supplied by a dot import.
                if !name.contains('.') && !name.starts_with(char::is_uppercase) {
                    return None;
                }
                let file_cache = imported.entry(file).or_default();
                let id = if let Some(&cached) = file_cache.get(name) {
                    cached?
                } else {
                    let computed = builder
                        .go_type_targets(file, name, !name.contains('.'))
                        .into_iter()
                        .min();
                    file_cache.insert(name.into(), computed);
                    computed?
                };
                let package = *packages.get(builder.symbol_files.get(&id)?)?;
                (package, Some(id))
            };
            match aliases
                .get(&package)
                .and_then(|a| a.get(leaf))
                .map(Vec::as_slice)
            {
                Some([(decl_file, rhs)]) => Some(TypeTarget::Alias(*decl_file, rhs)),
                Some(_) => Some(TypeTarget::Alternatives(format!(
                    "0goAlias_{package}_{leaf}"
                ))),
                None => defined.map(|id| {
                    let next = type_ids.len() as u32;
                    let dense = *type_ids.entry(id).or_insert(next);
                    TypeTarget::Defined(dense)
                }),
            }
        };
        let mut expand_scratch = super::go_values::ExpandScratch::default();
        let mut new_build_aliases: Vec<(Box<str>, Vec<Box<str>>)> = Vec::new();
        if !self.go_dispatch_indexed {
            for (&package, names) in &aliases {
                for (name, options) in names.iter().filter(|(_, options)| options.len() > 1) {
                    let normalized = options
                        .iter()
                        .map(|&(file, rhs)| {
                            super::go_values::expand_signature_aliases(
                                rhs,
                                |f, n| lookup(self, f, n),
                                file,
                                &[],
                                &mut expand_scratch,
                            )
                            .map(String::into_boxed_str)
                            .unwrap_or_else(|| rhs.into())
                        })
                        .collect();
                    new_build_aliases
                        .push((format!("0goAlias_{package}_{name}").into(), normalized));
                }
            }
        }
        let mut new_alias_contracts: Vec<(Uuid, Box<str>)> = Vec::new();
        let mut new_alt_owners: Vec<(Uuid, Uuid)> = Vec::new();
        let mut resolved_methods: Vec<OverrideMethod> = Vec::with_capacity(pending.len());
        let mut new_member_ids: Vec<Uuid> = Vec::with_capacity(pending.len());
        let mut alias_seen = FxHashSet::default();
        for method in pending {
            let file = self.file_str(method.file);
            let package = packages.get(&method.file).copied();
            let owners = package.and_then(|p| go_owners.get(&(p, method.owner.as_ref())));
            let owner = if let Some(owners) = owners {
                owners
                    .iter()
                    .filter(|id| self.symbol_files.get(id) == Some(&method.file))
                    .min()
                    .or_else(|| owners.iter().min())
                    .copied()
            } else {
                self.resolve_exact_dispatch_type(&method.owner, file)
                    .or_else(|| {
                        file.filter(|f| {
                            self.import_file_languages
                                .get(&method.file)
                                .is_some_and(|l| l.as_ref() == "rust")
                                || f.ends_with(".rs")
                        })
                        .and_then(|f| self.resolve_rust_same_crate_type(&method.owner, f, None))
                    })
            };
            let Some(owner) = owner else {
                unresolved.push(method);
                continue;
            };
            let constraint = match method.constraint.as_deref() {
                None => OverrideConstraint::Any,
                Some("<inherent>") => OverrideConstraint::None,
                Some(selected) => {
                    let selected = selected.strip_prefix("trait:").unwrap_or(selected);
                    self.resolve_exact_dispatch_type(selected, file)
                        .map(OverrideConstraint::Only)
                        .unwrap_or(OverrideConstraint::None)
                }
            };
            if !alias_by_id.is_empty() {
                let mut alias_owner = owner;
                alias_seen.clear();
                while let Some(&(decl_file, rhs)) = alias_by_id.get(&alias_owner) {
                    if !alias_seen.insert(alias_owner) {
                        break;
                    }
                    let Some(base) = self.go_alias_target(decl_file, rhs) else {
                        break;
                    };
                    new_alt_owners.push((base, method.id));
                    alias_owner = base;
                }
            }
            if matches!(
                self.node_types.get(&owner),
                Some(
                    NodeType::Class
                        | NodeType::Struct
                        | NodeType::Interface
                        | NodeType::Enum
                        | NodeType::Annotation
                )
            ) {
                new_member_ids.push(method.id);
            }
            if let Some(owners) = owners
                && self.symbol_files.get(&owner) != Some(&method.file)
            {
                for &alternative in owners.iter().filter(|&&id| id != owner) {
                    new_alt_owners.push((alternative, method.id));
                }
            }
            if package.is_some()
                && let Some(identity) = method.identity.as_ref()
            {
                let parameters = self
                    .callable_signatures
                    .get(&method.id)
                    .map(|s| s.owner_type_parameters.as_slice())
                    .unwrap_or_default();
                if let Some(expanded) = super::go_values::expand_signature_aliases(
                    identity,
                    |f, n| lookup(self, f, n),
                    method.file,
                    parameters,
                    &mut expand_scratch,
                ) {
                    new_alias_contracts.push((method.id, expanded.into_boxed_str()));
                }
            }
            resolved_methods.push(OverrideMethod {
                id: method.id,
                owner,
                name: method.name,
                identity: method.identity,
                capability: method.capability,
                constraint,
                signature_family: method.signature_family,
                declaration: method.declaration,
            });
        }
        drop(lookup);
        drop(aliases);
        drop(alias_by_id);
        let go_owners_owned: Vec<(u32, Box<str>, SmallVec<[Uuid; 1]>)> =
            if run_go_setup && self.go_owners_cache.is_empty() && !go_owners.is_empty() {
                go_owners
                    .into_iter()
                    .map(|((pkg, leaf), ids)| (pkg, leaf.into(), ids))
                    .collect()
            } else {
                Vec::new()
            };
        self.go_structural.restore_type_ids(type_ids);
        for (alias, options) in new_build_aliases {
            self.go_structural.add_build_alias(alias, options);
        }
        for (id, contract) in new_alias_contracts {
            self.go_structural.add_alias_contract(id, contract);
        }
        for (owner, method_id) in new_alt_owners {
            self.override_resolver
                .add_alternative_owner(owner, method_id);
        }
        for id in new_member_ids {
            self.member_method_ids.insert(id);
        }
        for method in resolved_methods {
            self.override_resolver.add_method(method);
        }
        if run_go_setup {
            for (pkg, leaf, ids) in go_owners_owned {
                self.go_owners_cache
                    .entry(pkg)
                    .or_default()
                    .insert(leaf, ids);
            }
            self.go_package_ids_cache = Some(packages);
            self.go_dispatch_indexed = true;
        }
        self.pending_override_methods = if self.indexes_built {
            Vec::new()
        } else {
            unresolved
        };
    }

    /// Derive receiver membership from exact declaring types, not name aliases.
    pub(super) fn index_dispatch_members(&mut self) {
        self.drain_pending_override_methods();
    }

    pub(super) fn prepare_dispatch(&mut self) {
        if self.dispatch_ready {
            return;
        }
        self.drain_pending_override_methods();
        self.override_resolver.prepare();
        self.dispatch_ready = true;
    }
    pub(super) fn record_dispatch_base(&mut self, child: Uuid, parent: Uuid, relation: &Relation) {
        if !self.dispatch_type_kinds.contains_key(&child)
            || !self.dispatch_type_kinds.contains_key(&parent)
        {
            return;
        }
        let role = relation.heritage_kind.unwrap_or_else(|| {
            if self.dispatch_type_kinds.get(&parent) == Some(&DispatchTypeKind::Mixin)
                || relation.relation_type == RelationType::IncludesClass
            {
                HeritageKind::Mixin
            } else if self.dispatch_type_kinds.get(&parent) == Some(&DispatchTypeKind::Interface)
                || relation.relation_type == RelationType::Implements
            {
                HeritageKind::Interface
            } else {
                HeritageKind::Class
            }
        });
        self.override_resolver.add_base(child, parent, role);
        self.dispatch_ready = false;
    }
    fn resolve_receiver_type_lookup(
        &self,
        lookup: &rgctl_plugin_api::ReceiverTypeLookup,
        relation: &Relation,
    ) -> Option<Uuid> {
        let is_rust = relation.language_str() == Some("rust");
        let mut base_type = None;
        for scope in &lookup.scopes {
            let mut selected = None;
            for name in scope {
                if is_rust
                    && name.contains("::")
                    && let Some(id) = self
                        .resolve_rust_crate_path(
                            name,
                            &relation.location.file,
                            false,
                            Some(relation),
                        )
                        .filter(|id| {
                            self.dispatch_type_kinds.contains_key(id)
                                && !self.external_stub_ids.contains(id)
                        })
                {
                    if selected.is_some_and(|previous| previous != id) {
                        return None;
                    }
                    selected = Some(id);
                    continue;
                }
                if let Some(ids) = self.symbols_by_qualified.get(name.as_ref()) {
                    for id in ids.iter().filter(|id| {
                        self.dispatch_type_kinds.contains_key(id)
                            && !self.external_stub_ids.contains(id)
                            && self.call_language_compatible(id, relation)
                    }) {
                        if selected.is_some_and(|previous| previous != *id) {
                            return None;
                        }
                        selected = Some(*id);
                    }
                }
                if selected.is_none()
                    && !name.contains("::")
                    && !name.contains('.')
                    && let Some(id) =
                        self.resolve_imported_type(&relation.location.file, name.as_ref(), relation)
                {
                    if selected.is_some_and(|previous| previous != id) {
                        return None;
                    }
                    selected = Some(id);
                }
                if is_rust
                    && selected.is_none()
                    && (!name.contains("::")
                        || Path::new(&relation.location.file)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .is_some_and(|stem| {
                                name.strip_prefix(stem)
                                    .is_some_and(|rest| rest.starts_with("::"))
                            }))
                    && let Some(id) = self.resolve_rust_same_crate_type(
                        name.as_ref(),
                        &relation.location.file,
                        Some(relation),
                    )
                {
                    if selected.is_some_and(|previous| previous != id) {
                        return None;
                    }
                    selected = Some(id);
                }
                if (is_rust || !lookup.field_chain.is_empty())
                    && selected.is_none()
                    && !name.contains("::")
                    && !name.contains('.')
                    && let Some(ids) = self.symbols_by_suffix.get(name.as_ref())
                    && ids.len() <= 16
                {
                    for id in ids.iter().filter(|id| {
                        self.dispatch_type_kinds.contains_key(id)
                            && !self.external_stub_ids.contains(id)
                            && self.call_language_compatible(id, relation)
                    }) {
                        if selected.is_some_and(|previous| previous != *id) {
                            return None;
                        }
                        selected = Some(*id);
                    }
                }
            }
            if selected.is_some() {
                base_type = selected;
                break;
            }
        }
        let mut current = base_type?;
        if lookup.field_chain.is_empty() {
            return Some(current);
        }
        for field_name in lookup.field_chain.iter().take(16) {
            let (field_ty, def_file_id) =
                self.type_field_types.get(&(current, field_name.clone()))?;
            let def_file = self.file_str(*def_file_id)?;
            current = self.resolve_field_target_type(current, field_ty, def_file, relation)?;
        }
        Some(current)
    }

    fn resolve_field_target_type(
        &self,
        owner_id: Uuid,
        field_ty: &str,
        def_file: &str,
        relation: &Relation,
    ) -> Option<Uuid> {
        let is_rust = relation.language_str() == Some("rust");
        let is_valid = |id: &Uuid| {
            self.dispatch_type_kinds.contains_key(id)
                && !self.external_stub_ids.contains(id)
                && self.call_language_compatible(id, relation)
        };
        // 1. Explicit qualified path (`crate::...`, `mod::Type`, `pkg.Type`).
        if field_ty.contains("::") || field_ty.contains('.') {
            if is_rust
                && field_ty.contains("::")
                && let Some(id) = self
                    .resolve_rust_crate_path(field_ty, def_file, false, Some(relation))
                    .filter(|id| is_valid(id))
            {
                return Some(id);
            }
            let stripped = field_ty.strip_prefix("crate::").unwrap_or(field_ty);
            if let Some(ids) = self.symbols_by_qualified.get(stripped) {
                let mut selected = None;
                for id in ids.iter().filter(|id| is_valid(id)) {
                    if selected.is_some_and(|prev| prev != *id) {
                        return None;
                    }
                    selected = Some(*id);
                }
                if selected.is_some() {
                    return selected;
                }
            }
        }
        let simple = field_ty
            .rsplit("::")
            .next()
            .unwrap_or(field_ty)
            .rsplit('.')
            .next()
            .unwrap_or(field_ty);
        // 1b. Same-file type in the defining struct/class's file (beats unrelated files).
        if !field_ty.contains("::")
            && !field_ty.contains('.')
            && let Some(ids) = self.symbols_by_suffix.get(simple)
        {
            let mut selected = None;
            for id in ids.iter().filter(|id| {
                is_valid(id)
                    && self
                        .symbol_files
                        .get(id)
                        .and_then(|index| self.file_str(*index))
                        == Some(def_file)
            }) {
                if selected.is_some_and(|prev| prev != *id) {
                    return None;
                }
                selected = Some(*id);
            }
            if selected.is_some() {
                return selected;
            }
        }
        // 1c. Type explicitly imported into `def_file` (e.g. `import { Repo } from './repo'`).
        if !field_ty.contains("::")
            && !field_ty.contains('.')
            && let Some(id) = self.resolve_imported_type(def_file, simple, relation)
        {
            return Some(id);
        }
        // 2. Sibling type in the defining struct/class's module/package/namespace.
        if let Some(owner_qn) = self.dispatch_type_names.get(&owner_id) {
            let sibling_sep = if owner_qn.contains("::") {
                Some("::")
            } else if owner_qn.contains('.') {
                Some(".")
            } else {
                None
            };
            if let Some(sep) = sibling_sep
                && let Some((prefix, _)) = owner_qn.rsplit_once(sep)
            {
                let candidate = format!("{prefix}{sep}{field_ty}");
                if let Some(ids) = self.symbols_by_qualified.get(candidate.as_str()) {
                    let mut selected = None;
                    for id in ids.iter().filter(|id| is_valid(id)) {
                        if selected.is_some_and(|prev| prev != *id) {
                            return None;
                        }
                        selected = Some(*id);
                    }
                    if selected.is_some() {
                        return selected;
                    }
                }
            }
        }
        // 3. Unambiguous language-compatible type by exact simple suffix (bounded `<= 16`).
        if let Some(ids) = self.symbols_by_suffix.get(simple)
            && ids.len() <= 16
        {
            let mut selected = None;
            for id in ids.iter().filter(|id| is_valid(id)) {
                if selected.is_some_and(|prev| prev != *id) {
                    return None;
                }
                selected = Some(*id);
            }
            if selected.is_some() {
                return selected;
            }
        }
        None
    }

    /// Resolve a Rust split-`impl` type name (e.g. `graph_builder_dispatch::GraphBuilder`
    /// or `GraphBuilder`) to the unique `struct`/`enum`/`trait` declared in the same Rust crate.
    /// Rust's orphan rule guarantees inherent `impl` blocks live in the defining crate.
    fn resolve_rust_same_crate_type(
        &self,
        name: &str,
        anchor_file: &str,
        proof: Option<&Relation>,
    ) -> Option<Uuid> {
        let leaf = name.rsplit("::").next().unwrap_or(name);
        if leaf.is_empty() || !leaf.starts_with(|c: char| c.is_ascii_uppercase()) {
            return None;
        }
        let anchor_crate = rust_crate_scope_key(anchor_file)?;
        let ids = self.symbols_by_suffix.get(leaf)?;
        if ids.len() > 64 {
            return None;
        }
        unique_matching(ids, |id| {
            self.dispatch_type_kinds.contains_key(id)
                && !self.external_stub_ids.contains(id)
                && proof.is_none_or(|rel| self.call_language_compatible(id, rel))
                && self
                    .symbol_files
                    .get(id)
                    .and_then(|f| self.file_str(*f))
                    .is_some_and(|path| {
                        path.ends_with(".rs") && rust_crate_scope_key(path) == Some(anchor_crate)
                    })
        })
    }

    /// Resolve a simple type name via `file_path`'s explicit import table (e.g.
    /// `import { Repo } from './repo'` in TS, `from repo import Repo` in Python,
    /// `import com.acme.Repo` in Java/Kotlin). Fail-closed on ambiguity.
    fn resolve_imported_type(
        &self,
        file_path: &str,
        simple_name: &str,
        relation: &Relation,
    ) -> Option<Uuid> {
        let by_file = self.file_imports_index.get(file_path)?;
        let module = by_file.get(simple_name)?;
        let is_valid = |id: &Uuid| {
            self.dispatch_type_kinds.contains_key(id)
                && !self.external_stub_ids.contains(id)
                && self.call_language_compatible(id, relation)
        };
        // Direct exact qualified match (e.g. `com.acme.Repo` or `acme::Repo`).
        if let Some(ids) = self.symbols_by_qualified.get(module.as_str()) {
            let mut selected = None;
            for id in ids.iter().filter(|id| is_valid(id)) {
                if selected.is_some_and(|prev| prev != *id) {
                    return None;
                }
                selected = Some(*id);
            }
            if selected.is_some() {
                return selected;
            }
        }
        // Module-qualified match (`module.Simple` or file path stem matching `module`).
        let cleaned = strip_import_extension(module)
            .trim_start_matches("./")
            .trim_start_matches("../")
            .trim_matches(['.', '/', ':']);
        if cleaned.is_empty() {
            return None;
        }
        let dot_mod = cleaned.replace(['/', '\\'], ".").replace("::", ".");
        let slash_mod = cleaned.replace(['.', '\\'], "/").replace("::", "/");
        let ids = self.symbols_by_suffix.get(simple_name)?;
        if ids.len() > 32 {
            return None;
        }
        let exact_qn = format!("{dot_mod}.{simple_name}");
        let suffix_qn = format!(".{dot_mod}.{simple_name}");
        let suffix_path = format!("/{slash_mod}");
        let suffix_index = format!("/{slash_mod}/index");
        let suffix_init = format!("/{slash_mod}/__init__");
        let mut selected = None;
        for id in ids.iter().filter(|id| is_valid(id)) {
            let qn_matches = self.dispatch_type_names.get(id).is_some_and(|qn| {
                let qn_dot: std::borrow::Cow<'_, str> = if qn.contains("::") {
                    std::borrow::Cow::Owned(qn.replace("::", "."))
                } else {
                    std::borrow::Cow::Borrowed(qn.as_ref())
                };
                qn_dot.as_ref() == dot_mod
                    || qn_dot.as_ref() == exact_qn
                    || qn_dot.ends_with(&suffix_qn)
            });
            let file_matches = self
                .symbol_files
                .get(id)
                .and_then(|f| self.file_str(*f))
                .is_some_and(|path| {
                    let norm: std::borrow::Cow<'_, str> = if path.contains('\\') {
                        std::borrow::Cow::Owned(path.replace('\\', "/"))
                    } else {
                        std::borrow::Cow::Borrowed(path)
                    };
                    let stem = strip_import_extension(norm.as_ref());
                    stem == slash_mod
                        || stem.ends_with(&suffix_path)
                        || stem.ends_with(&suffix_index)
                        || stem.ends_with(&suffix_init)
                });
            if qn_matches || file_matches {
                if selected.is_some_and(|prev| prev != *id) {
                    return None;
                }
                selected = Some(*id);
            }
        }
        selected
    }

    /// Resolve only the declared bound family. Missing or ambiguous bounds
    /// leave the call uncertain; runtime implementations never enter this set.
    fn resolve_csharp_constraint_call(
        &self,
        constraints: &[rgctl_plugin_api::ReceiverTypeLookup],
        relation: &Relation,
    ) -> Option<Uuid> {
        let mut owners = Vec::with_capacity(constraints.len());
        for constraint in constraints {
            owners.push(self.resolve_receiver_type_lookup(constraint, relation)?);
        }
        owners.sort_unstable();
        owners.dedup();
        let method = relation
            .to
            .rsplit(['.', '#'])
            .next()
            .unwrap_or(&relation.to);
        let method = method.rsplit("::").next().unwrap_or(method);
        let mut candidates = Vec::new();
        for owner in &owners {
            // Reuse the authoritative prepared hierarchy. Every inherited
            // overload remains available until applicability is established.
            for ancestor in self.override_resolver.chain(*owner) {
                if self.csharp_incomplete_bases.contains(ancestor) {
                    // Known bounds alone do not prove that their inherited
                    // overload families are complete. Preserve uncertainty.
                    return None;
                }
                candidates
                    .extend_from_slice(self.override_resolver.direct_methods(*ancestor, method));
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        candidates.retain(|id| self.dispatch_candidate_eligible(id, relation));
        let (Some(call), Some(matcher)) = (
            relation.call_signature.as_deref(),
            self.lookup_file_id(&relation.location.file)
                .and_then(|file| self.signature_matchers.get(&file)),
        ) else {
            return unique_matching(&candidates, |_| true);
        };
        let mut applicable = Vec::with_capacity(candidates.len());
        for id in candidates {
            let declaration = self.callable_signatures.get(&id)?;
            match matcher(declaration, call) {
                rgctl_plugin_api::SignatureMatch::Applicable(_) => applicable.push(id),
                rgctl_plugin_api::SignatureMatch::Inapplicable => {}
                // Unknown applicability could change which hierarchy tier wins.
                // Neither a sole derived candidate nor a first inherited family
                // proves the target in that case.
                rgctl_plugin_api::SignatureMatch::Possible(_) => return None,
            }
        }
        let mut hidden_owners = FxHashSet::default();
        let mut applicable_owners = FxHashSet::default();
        for id in &applicable {
            applicable_owners.insert(self.override_resolver.method(*id)?.owner);
        }
        let class_applies = applicable_owners
            .iter()
            .any(|owner| self.dispatch_type_kinds.get(owner) == Some(&DispatchTypeKind::Class));
        for owner in &applicable_owners {
            hidden_owners.extend(
                self.override_resolver
                    .chain(*owner)
                    .iter()
                    .copied()
                    .filter(|ancestor| ancestor != owner),
            );
        }
        applicable.retain(|id| {
            self.override_resolver.method(*id).is_some_and(|method| {
                !hidden_owners.contains(&method.owner)
                    && (!class_applies
                        || self.dispatch_type_kinds.get(&method.owner)
                            != Some(&DispatchTypeKind::Interface))
            })
        });
        self.select_signature_candidate(&applicable, relation, |_| true)
            .unwrap_or_else(|| unique_matching(&applicable, |_| true))
    }

    pub(super) fn resolve_dispatch_call(&self, relation: &Relation) -> Option<Option<Uuid>> {
        if let Some(constraints) = relation.receiver_type_constraints.as_deref() {
            return Some(if relation.language_str() == Some("csharp") {
                self.resolve_csharp_constraint_call(constraints, relation)
            } else {
                // Applicability-tier inheritance policy is language-specific.
                None
            });
        }
        let dispatch = relation.dispatch.as_deref();
        let lookup = relation.receiver_type_lookup.as_deref();
        if dispatch.is_none() && lookup.is_none() {
            return None;
        }
        let owner = if let Some(lookup) = lookup {
            self.resolve_receiver_type_lookup(lookup, relation)
        } else {
            dispatch.and_then(|dispatch| {
                self.resolve_exact_dispatch_type_for_call(
                    &dispatch.owner,
                    Some(&relation.location.file),
                    Some(relation),
                )
            })
        };
        let Some(owner) = owner else {
            return relation.extension_receiver_type.is_none().then_some(None);
        };
        let kind = dispatch.map_or(DispatchKind::Receiver, |dispatch| dispatch.kind);
        let method = relation
            .to
            .rsplit(['.', '#'])
            .next()
            .unwrap_or(&relation.to);
        let method = method.rsplit("::").next().unwrap_or(method);
        let selected = dispatch
            .and_then(|dispatch| dispatch.selector.as_deref())
            .and_then(|name| {
                self.resolve_exact_dispatch_type_for_call(
                    name,
                    Some(&relation.location.file),
                    Some(relation),
                )
            });
        if matches!(
            kind,
            DispatchKind::NamedParent | DispatchKind::TraitImplementation
        ) && selected.is_none()
        {
            return Some(None);
        }
        let skip_self = kind == DispatchKind::Parent;
        let start = if kind == DispatchKind::NamedParent {
            let selected = selected?;
            if !self.override_resolver.chain(owner).contains(&selected) {
                return Some(None);
            }
            selected
        } else {
            owner
        };
        let candidates = if kind == DispatchKind::TraitImplementation {
            let selected = selected?;
            let implementations: Vec<_> = self
                .override_resolver
                .direct_methods(owner, method)
                .iter()
                .copied()
                .filter(|id| {
                    self.override_resolver.method(*id).is_some_and(|method| {
                        method.constraint == OverrideConstraint::Only(selected)
                    })
                })
                .collect();
            if implementations.is_empty() && self.override_resolver.chain(owner).contains(&selected)
            {
                self.override_resolver
                    .visible_methods(selected, method, false)
            } else {
                implementations
            }
        } else if relation.language_str() == Some("ruby")
            && let Some(instance) = relation
                .to_qualified_hint
                .as_deref()
                .filter(|name| name.contains('#') || name.contains('.'))
                .map(|name| name.contains('#'))
        {
            // Side is supplied by Ruby lexical/receiver proof. An unrelated
            // singleton method must neither win nor hide an inherited instance
            // method with the same selector (and vice versa).
            self.override_resolver
                .chain(start)
                .iter()
                .skip(usize::from(skip_self))
                .find_map(|ancestor| {
                    let methods: Vec<_> = self
                        .override_resolver
                        .direct_methods(*ancestor, method)
                        .iter()
                        .copied()
                        .filter(|id| {
                            self.ruby_method_sides.get(id) == Some(&instance)
                                && self.dispatch_candidate_eligible(id, relation)
                        })
                        .collect();
                    (!methods.is_empty()).then_some(methods)
                })
                .unwrap_or_default()
        } else if relation.language_str() == Some("java") && relation.call_signature.is_some() {
            let chain = self.override_resolver.chain(start);
            let chain = if skip_self {
                chain.get(1..).unwrap_or_default()
            } else {
                chain
            };
            self.inherited_signature_candidates(chain, method)
        } else {
            self.override_resolver
                .visible_methods(start, method, skip_self)
        };
        let candidates: Vec<_> = candidates
            .into_iter()
            .filter(|id| self.dispatch_candidate_eligible(id, relation))
            .collect();
        if candidates.is_empty() {
            // An absent member permits the language-proven extension family.
            // A present but ambiguous/inapplicable family remains terminal.
            return relation.extension_receiver_type.is_none().then_some(None);
        }
        if self.override_resolver.policy(start) == Some(DispatchPolicy::EmbeddingPromotion)
            && candidates.len() != 1
        {
            // Go selector ambiguity cannot be resolved by choosing argument types.
            return Some(None);
        }
        if let Some(chosen) = self.select_signature_candidate(&candidates, relation, |_| true) {
            return Some(chosen);
        }
        if let Some(identity) = relation.to_identity_discriminator_str()
            && let Some(chosen) = unique_matching(&candidates, |id| {
                self.callable_identities
                    .get(id)
                    .map(AsRef::as_ref)
                    .or_else(|| self.method_identities.get(id).map(String::as_str))
                    .unwrap_or("")
                    == identity
            })
        {
            return Some(Some(chosen));
        }
        Some(unique_matching(&candidates, |_| true))
    }
}

/// Strip language-specific reference, pointer, nullable, smart-pointer, and generic
/// wrappers from a declared field type to recover its nominal target type.
fn rust_crate_scope_key(path: &str) -> Option<&str> {
    let trimmed = path.trim_start_matches("./");
    if let Some(idx) = trimmed.rfind("/src/") {
        return Some(&trimmed[..idx + 4]);
    }
    if trimmed.starts_with("src/") {
        return Some("src");
    }
    if let Some((parent, _)) = trimmed.rsplit_once('/') {
        return Some(parent);
    }
    Some("")
}

fn infer_dispatch_lang_from_path(path: &str) -> Option<&'static str> {
    let ext = Path::new(path).extension()?.to_str()?;
    match ext.to_ascii_lowercase().as_str() {
        "rs" => Some("rust"),
        "java" => Some("java"),
        "cs" => Some("csharp"),
        "ts" | "tsx" | "mts" | "cts" => Some("typescript"),
        "kt" | "kts" => Some("kotlin"),
        "py" | "pyi" => Some("python"),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "h" => Some("cpp"),
        _ => None,
    }
}

fn clean_field_type_for_lang<'a>(lang: &str, raw: &'a str) -> Option<&'a str> {
    if lang == "rust" {
        return clean_rust_field_type(raw);
    }
    let mut s = raw.trim();
    for _ in 0..8 {
        s = s.trim();
        for prefix in [
            "const ",
            "volatile ",
            "readonly ",
            "final ",
            "struct ",
            "class ",
        ] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim_start();
            }
        }
        s = s.trim_end_matches(['?', '*', '&', ' ']);
        if lang == "cpp"
            && let Some(lt) = s.find('<')
            && s.ends_with('>')
        {
            let outer = s[..lt].trim();
            let tail = outer.rsplit("::").next().unwrap_or(outer);
            if matches!(tail, "unique_ptr" | "shared_ptr" | "weak_ptr") {
                let inner = s[lt + 1..s.len() - 1].trim();
                s = inner.split(',').next()?.trim();
                continue;
            }
            s = outer;
            break;
        }
        if lang == "python" {
            // Unwrap `Optional[T]`, `T | None`, `None | T`, `Annotated[T, ...]`.
            if let Some(rest) = s
                .strip_prefix("Optional[")
                .and_then(|r| r.strip_suffix(']'))
            {
                s = rest.trim();
                continue;
            }
            if let Some(rest) = s
                .strip_prefix("Annotated[")
                .and_then(|r| r.strip_suffix(']'))
            {
                s = rest.split(',').next()?.trim();
                continue;
            }
            if s.contains('|') {
                let non_none: Vec<&str> = s
                    .split('|')
                    .map(str::trim)
                    .filter(|p| !p.is_empty() && *p != "None")
                    .collect();
                if non_none.len() == 1 {
                    s = non_none[0];
                    continue;
                }
            }
            if let Some(lb) = s.find('[') {
                s = s[..lb].trim();
            }
            break;
        }
        if lang == "typescript" && s.contains('|') {
            let non_null: Vec<&str> = s
                .split('|')
                .map(str::trim)
                .filter(|p| !p.is_empty() && !matches!(*p, "null" | "undefined"))
                .collect();
            if non_null.len() == 1 {
                s = non_null[0];
                continue;
            }
        }
        if let Some(lt) = s.find('<') {
            s = s[..lt].trim();
        }
        break;
    }
    let s = s.trim().trim_start_matches("::");
    let tail = s
        .rsplit("::")
        .next()
        .unwrap_or(s)
        .rsplit('.')
        .next()
        .unwrap_or(s);
    if !rgctl_plugin_helpers::is_user_type_name(tail) {
        return None;
    }
    Some(s)
}

/// Strip Rust reference, lifetime, smart-pointer (`Box`/`Arc`/`Rc`/`Pin`), and generic
/// argument syntax from a declared struct field type to recover its nominal target type.
fn clean_rust_field_type(raw: &str) -> Option<&str> {
    let mut s = raw.trim();
    for _ in 0..8 {
        s = s.trim();
        if let Some(rest) = s.strip_prefix('&') {
            s = rest.trim_start();
            if s.starts_with('\'') {
                let ws = s.find(char::is_whitespace)?;
                s = s[ws..].trim_start();
            }
            if let Some(rest) = s.strip_prefix("mut ") {
                s = rest.trim_start();
            }
            continue;
        }
        if let Some(rest) = s.strip_prefix("dyn ") {
            s = rest.trim_start();
            continue;
        }
        if let Some(lt) = s.find('<')
            && s.ends_with('>')
        {
            let outer = s[..lt].trim();
            let outer_tail = outer.rsplit("::").next().unwrap_or(outer);
            if matches!(outer_tail, "Box" | "Arc" | "Rc" | "Pin") {
                let inner = s[lt + 1..s.len() - 1].trim();
                // Skip leading lifetime argument if present (`Pin<&'a mut T>` / `Box<T>`).
                let chosen = inner
                    .split(',')
                    .map(str::trim)
                    .find(|part| !part.is_empty() && !part.starts_with('\''))?;
                s = chosen;
                continue;
            }
            s = outer;
            break;
        }
        break;
    }
    let s = s.trim();
    let tail = s.rsplit("::").next().unwrap_or(s);
    if tail.is_empty()
        || !tail.starts_with(|c: char| c.is_ascii_uppercase())
        || matches!(
            tail,
            "String"
                | "Vec"
                | "Option"
                | "Result"
                | "Box"
                | "Arc"
                | "Rc"
                | "HashMap"
                | "HashSet"
                | "BTreeMap"
                | "BTreeSet"
                | "VecDeque"
                | "Path"
                | "PathBuf"
                | "Cow"
                | "Cell"
                | "RefCell"
                | "Mutex"
                | "RwLock"
                | "OnceLock"
                | "PhantomData"
        )
    {
        return None;
    }
    Some(s)
}
