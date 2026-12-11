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
    pub(super) fn go_empty_interface_id() -> Uuid {
        rgctl_graph::stable_key::deterministic_node_id_with_discriminator(
            Some("<builtin>"),
            "any",
            NodeType::Interface,
            Some("builtin.any"),
            None,
        )
    }

    pub(super) fn resolve_go_embedded_any(
        &mut self,
        file: u32,
        relation: &Relation,
        resolved: Option<Uuid>,
    ) -> Option<Uuid> {
        // Unqualified lowercase names cannot come from a dot import. Check
        // the admitted package declarations before falling back to the universe.
        let directory = std::path::Path::new(self.file_str(file)?).parent()?;
        let is_local = |id: &Uuid| {
            self.symbol_files.get(id).is_some_and(|&decl_file| {
                self.import_file_modules.get(&decl_file) == self.import_file_modules.get(&file)
                    && self
                        .file_str(decl_file)
                        .and_then(|path| std::path::Path::new(path).parent())
                        == Some(directory)
            })
        };
        if let Some(local) = resolved.filter(is_local) {
            return Some(local);
        }
        if let Some(ids) = relation
            .to_qualified_hint
            .as_ref()
            .and_then(|name| self.symbols_by_qualified.get(name))
        {
            let mut local = ids.iter().filter(|id| is_local(id)).copied();
            if let Some(target) = local.next() {
                return (local.next().is_none() && self.dispatch_type_kinds.contains_key(&target))
                    .then_some(target);
            }
        }
        let id = Self::go_empty_interface_id();
        if !self.node_types.contains_key(&id) {
            // Use the same zero-parent structural fact as a literal empty
            // interface. The builtin serves as an embedding parent only.
            let mut node = rgctl_graph::schema::Node::new(NodeType::Interface, "any")
                .with_qualified_name("builtin.any")
                .with_property("language".into(), "go".into())
                .with_property("structural_contract_parents".into(), "0".into())
                .with_property("is_builtin".into(), "true".into());
            node.id = id;
            self.commit_node(node);
        }
        Some(id)
    }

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
        let packages = if self.has_go_types {
            self.go_package_ids()
        } else {
            FxHashMap::default()
        };
        let mut go_owners = FxHashMap::<(u32, &str), SmallVec<[Uuid; 1]>>::default();
        if !packages.is_empty() {
            for (id, name) in &self.dispatch_type_names {
                if let Some(package) = self.symbol_files.get(id).and_then(|f| packages.get(f)) {
                    let leaf = name.rsplit('.').next().unwrap_or(name);
                    go_owners.entry((*package, leaf)).or_default().push(*id);
                }
            }
        }
        let aliases =
            Self::go_signature_aliases(&self.go_aliases, &self.dispatch_type_names, &packages);
        let alias_by_id: FxHashMap<_, _> = self
            .go_aliases
            .iter()
            .map(|(id, file, rhs)| (*id, (*file, rhs.as_ref())))
            .collect();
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
        let mut imported = FxHashMap::default();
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
                let id = (*imported.entry((file, name.to_owned())).or_insert_with(|| {
                    builder
                        .go_type_targets(file, name, !name.contains('.'))
                        .into_iter()
                        .min()
                }))?;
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
                None => defined.map(TypeTarget::Defined),
            }
        };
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
                        )
                        .map(String::into_boxed_str)
                        .unwrap_or_else(|| rhs.into())
                    })
                    .collect();
                self.go_structural
                    .add_build_alias(format!("0goAlias_{package}_{name}").into(), normalized);
            }
        }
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
            let mut alias_owner = owner;
            let mut seen = FxHashSet::default();
            while let Some(&(decl_file, rhs)) = alias_by_id.get(&alias_owner) {
                if !seen.insert(alias_owner) {
                    break;
                }
                let Some(base) = self.go_alias_target(decl_file, rhs) else {
                    break;
                };
                self.override_resolver
                    .add_alternative_owner(base, method.id);
                alias_owner = base;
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
                self.member_method_ids.insert(method.id);
            }
            if let Some(owners) = owners
                && self.symbol_files.get(&owner) != Some(&method.file)
            {
                for &alternative in owners.iter().filter(|&&id| id != owner) {
                    self.override_resolver
                        .add_alternative_owner(alternative, method.id);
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
                ) {
                    self.go_structural
                        .add_alias_contract(method.id, expanded.into_boxed_str());
                }
            }
            self.override_resolver.add_method(OverrideMethod {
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
        for scope in &lookup.scopes {
            let mut selected = None;
            for name in scope {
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
            }
            if selected.is_some() {
                return selected;
            }
        }
        None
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
