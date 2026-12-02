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
        self.dispatch_policies.insert(file.into(), policy);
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
        if is_type {
            let kind = symbol.dispatch_kind.unwrap_or(
                if matches!(node.node_type, NodeType::Interface | NodeType::Annotation) {
                    DispatchTypeKind::Interface
                } else {
                    DispatchTypeKind::Class
                },
            );
            let policy = self
                .dispatch_policies
                .get(&symbol.location.file)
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
        let eligible = |id: &Uuid| {
            self.dispatch_type_kinds.contains_key(id) && !self.external_stub_ids.contains(id)
        };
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

    fn inherited_signature_candidates(&self, chain: &[Uuid], name: &str) -> Vec<Uuid> {
        let mut candidates = Vec::new();
        let mut hidden = FxHashSet::default();
        for ancestor in chain {
            let mut layer = FxHashSet::default();
            for id in self.override_resolver.direct_methods(*ancestor, name) {
                let identity = self.method_identities.get(id);
                if identity.is_some_and(|identity| hidden.contains(identity)) {
                    continue;
                }
                candidates.push(*id);
                if let Some(identity) = identity {
                    layer.insert(identity.clone());
                }
            }
            hidden.extend(layer);
        }
        candidates
    }

    /// Derive receiver membership from exact declaring types, not name aliases.
    pub(super) fn index_dispatch_members(&mut self) {
        let members: Vec<_> = self
            .pending_override_methods
            .iter()
            .filter_map(|method| {
                let owner =
                    self.resolve_exact_dispatch_type(&method.owner, self.file_str(method.file))?;
                matches!(
                    self.node_types.get(&owner),
                    Some(
                        NodeType::Class
                            | NodeType::Struct
                            | NodeType::Interface
                            | NodeType::Enum
                            | NodeType::Annotation
                    )
                )
                .then_some(method.id)
            })
            .collect();
        self.member_method_ids.extend(members);
    }

    pub(super) fn prepare_dispatch(&mut self) {
        if self.dispatch_ready {
            return;
        }
        let pending = std::mem::take(&mut self.pending_override_methods);
        let mut unresolved = Vec::new();
        for method in pending {
            let file = self.file_str(method.file);
            let Some(owner) = self.resolve_exact_dispatch_type(&method.owner, file) else {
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
    pub(super) fn resolve_dispatch_call(&self, relation: &Relation) -> Option<Option<Uuid>> {
        let dispatch = relation.dispatch.as_deref()?;
        let Some(owner) =
            self.resolve_exact_dispatch_type(&dispatch.owner, Some(&relation.location.file))
        else {
            return Some(None);
        };
        let method = relation
            .to
            .rsplit(['.', '#'])
            .next()
            .unwrap_or(&relation.to);
        let method = method.rsplit("::").next().unwrap_or(method);
        let selected = dispatch
            .selector
            .as_deref()
            .and_then(|name| self.resolve_exact_dispatch_type(name, Some(&relation.location.file)));
        if matches!(
            dispatch.kind,
            DispatchKind::NamedParent | DispatchKind::TraitImplementation
        ) && selected.is_none()
        {
            return Some(None);
        }
        let skip_self = dispatch.kind == DispatchKind::Parent;
        let start = if dispatch.kind == DispatchKind::NamedParent {
            let selected = selected?;
            if !self.override_resolver.chain(owner).contains(&selected) {
                return Some(None);
            }
            selected
        } else {
            owner
        };
        let candidates = if dispatch.kind == DispatchKind::TraitImplementation {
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
        if candidates.is_empty() {
            return Some(None);
        }
        if self.override_resolver.policy(start) == Some(DispatchPolicy::GoPromotion)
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
                self.method_identities
                    .get(id)
                    .map(String::as_str)
                    .unwrap_or("")
                    == identity
            })
        {
            return Some(Some(chosen));
        }
        Some(unique_matching(&candidates, |_| true))
    }
}
