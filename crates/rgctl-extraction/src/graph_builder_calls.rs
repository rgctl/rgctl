//! Declaration binding policy shared by serial and parallel Calls resolution.
use super::*;
use rgctl_plugin_api::CallBinding;

impl GraphBuilder {
    pub(super) fn call_language_compatible(&self, id: &Uuid, relation: &Relation) -> bool {
        let actual = self
            .symbol_files
            .get(id)
            .and_then(|file| self.import_file_languages.get(file))
            .map(AsRef::as_ref);
        match (relation.language_str(), actual) {
            (Some(source), Some(target)) if source != target => {
                (matches!(source, "javascript" | "typescript")
                    && matches!(target, "javascript" | "typescript"))
                    || (matches!(source, "c" | "cpp") && matches!(target, "c" | "cpp"))
                    || (matches!(source, "jcl" | "cobol" | "pli")
                        && matches!(target, "jcl" | "cobol" | "pli"))
                    || ((relation.dispatch.is_some()
                        || relation.import_call.is_some()
                        || relation.call_binding == CallBinding::Qualified)
                        && matches!(source, "java" | "kotlin" | "scala" | "groovy")
                        && matches!(target, "java" | "kotlin" | "scala" | "groovy"))
            }
            _ => true, // Legacy graph clients may not register native language facts.
        }
    }

    pub(super) fn call_candidate_eligible(&self, id: &Uuid, relation: &Relation) -> bool {
        self.is_callable_id(*id)
            && match (
                relation.extension_receiver_type.as_deref(),
                self.extension_receivers.get(id),
            ) {
                (Some(actual), Some(expected)) => actual == expected.as_ref(),
                (None, None) => true,
                _ => false,
            }
            && self.extension_scopes.get(id).is_none_or(|&(start, end)| {
                relation
                    .call_site_start_byte
                    .is_some_and(|at| start <= at && at < end)
                    && self
                        .lookup_file_id(&relation.location.file)
                        .is_some_and(|rel_file| self.symbol_files.get(id) == Some(&rel_file))
            })
            && self.call_base_candidate_eligible(id, relation)
    }

    pub(super) fn call_base_candidate_eligible(&self, id: &Uuid, relation: &Relation) -> bool {
        self.is_callable_id(*id)
            && !self.external_stub_ids.contains(id)
            && !self.import_binding_nodes.contains(id)
            && !self.import_superseded_ids.contains(id)
            && self.call_language_compatible(id, relation)
    }

    pub(super) fn dispatch_candidate_eligible(&self, id: &Uuid, relation: &Relation) -> bool {
        if relation.extension_receiver_type.is_some() {
            // A real member takes precedence over an applicable extension.
            // The extension family itself still requires receiver evidence.
            !self.extension_receivers.contains_key(id)
                && self.call_base_candidate_eligible(id, relation)
        } else {
            self.call_candidate_eligible(id, relation)
        }
    }

    pub(super) fn resolve_call_family(
        &self,
        ids: &[Uuid],
        relation: &Relation,
        local: bool,
        free_only: bool,
    ) -> Option<Uuid> {
        // Language and binding eligibility precede locality and uniqueness.
        let rel_file = self.lookup_file_id(&relation.location.file);
        let same_file =
            |id: &Uuid| rel_file.is_some_and(|rf| self.symbol_files.get(id) == Some(&rf));
        let eligible = |id: &Uuid| {
            self.call_candidate_eligible(id, relation)
                && (!free_only || !self.member_method_ids.contains(id))
                // Exact lexical evidence identifies a declaration in the
                // proving file, even when another file repeats its native QName.
                && (!relation.lexical_callable_target || same_file(id))
        };
        let local = local && ids.iter().any(|id| eligible(id) && same_file(id));
        let eligible = |id: &Uuid| eligible(id) && (!local || same_file(id));
        if let Some(selected) = self.select_signature_candidate(ids, relation, eligible) {
            return selected;
        }
        if let Some(identity) = relation.to_identity_discriminator_str() {
            let matching = |id: &Uuid| {
                eligible(id)
                    && self
                        .callable_identities
                        .get(id)
                        .map(AsRef::as_ref)
                        .unwrap_or("")
                        == identity
            };
            return unique_matching(ids, matching).or_else(|| {
                unique_matching(ids, |id| matching(id) && !self.declaration_ids.contains(id))
            });
        }
        if let Some(arguments) = relation.argument_identity_discriminator_str() {
            if let Some(id) = unique_matching(ids, eligible)
                && !self.method_identities.contains_key(&id)
                && !self.declaration_ids.contains(&id)
            {
                return Some(id);
            }
            let matching = |id: &Uuid| {
                eligible(id)
                    && self.callable_parameters.get(id).map(String::as_str) == Some(arguments)
            };
            return unique_matching(ids, matching).or_else(|| {
                unique_matching(ids, |id| matching(id) && !self.declaration_ids.contains(id))
            });
        }
        unique_matching(ids, eligible)
            .or_else(|| {
                unique_matching(ids, |id| eligible(id) && !self.declaration_ids.contains(id))
            })
            .or_else(|| {
                self.c_preferred_impl
                    .get(&relation.to)
                    .copied()
                    .filter(eligible)
            })
    }

    fn resolve_qualified_call_family(&self, name: &str, relation: &Relation) -> Option<Uuid> {
        self.symbols_by_qualified
            .get(name)
            .and_then(|ids| self.resolve_call_family(ids, relation, false, false))
            .or_else(|| {
                (relation.language_str() == Some("rust") && name.contains("::"))
                    .then(|| {
                        self.resolve_rust_crate_path(
                            name,
                            &relation.location.file,
                            true,
                            Some(relation),
                        )
                    })
                    .flatten()
            })
    }

    pub(super) fn resolve_bound_call_target(&self, relation: &Relation) -> Option<Uuid> {
        if relation.indirect_call || relation.call_binding == CallBinding::Unresolved {
            return None;
        }
        if relation.explicit_generic_arity_val().is_some()
            && relation.to_identity_discriminator_str().is_none()
            && relation.call_signature.is_none()
        {
            return None;
        }
        if let Some(selected) = self.resolve_dispatch_call(relation) {
            return selected.filter(|id| self.dispatch_candidate_eligible(id, relation));
        }
        let target = relation
            .to_qualified_hint
            .as_deref()
            .unwrap_or(&relation.to);
        match relation.call_binding {
            CallBinding::Unresolved => None,
            CallBinding::Receiver => {
                // A syntactic selector, inferred QName, or exact-name flag is
                // not receiver proof. Only a language-proven lexical binding is.
                relation
                    .lexical_callable_target
                    .then(|| self.resolve_qualified_call_family(target, relation))
                    .flatten()
            }
            CallBinding::Qualified => self
                .resolve_qualified_call_family(target, relation)
                .or_else(|| {
                    // A language-authorized alternate complete family (PHP's
                    // namespace/global rule), never an implicit basename probe.
                    if self.symbols_by_qualified.get(target).is_some_and(|ids| {
                        ids.iter()
                            .any(|id| self.call_candidate_eligible(id, relation))
                    }) {
                        return None;
                    }
                    relation
                        .fallback_qualified_hint
                        .as_deref()
                        .and_then(|name| self.resolve_qualified_call_family(name, relation))
                }),
            CallBinding::Named => {
                let free_only = relation.is_inferred_callable_owner();
                if let Some(selected) = self.resolve_scoped_callable(
                    target,
                    &relation.location.file,
                    (
                        relation.to_identity_discriminator_str(),
                        relation.argument_identity_discriminator_str(),
                    ),
                    relation.language_str() == Some("java"),
                    false,
                    Some(relation),
                ) {
                    return selected;
                }
                // Inferred owner hints first try their actual owner family.
                // Only a missing family permits the legacy free-function probe.
                if free_only
                    && relation.to_identity_discriminator_str().is_none()
                    && let Some(selected) = self.resolve_scoped_callable(
                        &relation.to,
                        &relation.location.file,
                        (None, relation.argument_identity_discriminator_str()),
                        relation.language_str() == Some("java"),
                        true,
                        Some(relation),
                    )
                {
                    return selected;
                }
                if let Some(fallback) = relation.fallback_qualified_hint.as_deref()
                    && let Some(ids) = self.symbols_by_qualified.get(fallback)
                {
                    return self.resolve_call_family(ids, relation, false, free_only);
                }
                let signature_call = relation.language_str() == Some("java")
                    || relation.is_exact_callable_resolution()
                    || relation.call_signature.is_some();
                if relation.to_identity_discriminator_str().is_some()
                    || (signature_call
                        && (relation.argument_identity_discriminator_str().is_some()
                            || relation.call_signature.is_some()))
                    || relation.to_qualified_hint_origin
                        == rgctl_plugin_api::QualifiedNameOrigin::Package
                {
                    return None;
                }
                if let Some(hint) = relation.to_type_hint.as_deref() {
                    let selector =
                        method_simple_name(&relation.to, relation.to_qualified_hint.as_deref());
                    let simple_hint = type_simple_name(hint);
                    let mut family = String::with_capacity(simple_hint.len() + 2 + selector.len());
                    for sep in [".", "::", "#"] {
                        family.clear();
                        family.push_str(simple_hint);
                        family.push_str(sep);
                        family.push_str(selector);
                        if let Some(ids) = self
                            .symbols_by_qualified
                            .get(&family)
                            .or_else(|| self.symbols_by_suffix.get(&family))
                        {
                            return self.resolve_call_family(ids, relation, true, free_only);
                        }
                    }
                }
                self.symbols_by_suffix
                    .get(&relation.to)
                    .and_then(|ids| self.resolve_call_family(ids, relation, true, free_only))
            }
        }
    }
}
