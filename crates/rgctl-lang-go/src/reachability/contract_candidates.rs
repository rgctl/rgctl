//! Conservative contract targets when the receiver's type declaration is missing.
use rgctl_plugin_api::{CallableMemberKind, SymbolVisibility};
use rustc_hash::FxHashMap;
use std::path::Path;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct GoContractCandidates {
    contracts: FxHashMap<Uuid, usize>,
    methods: Vec<Vec<Uuid>>,
    method_groups: FxHashMap<Uuid, usize>,
    contract_groups: Vec<Vec<Uuid>>,
}

type Selector<'a> = (&'a str, Option<&'a Path>);

/// Collect contract and method roles during the provider's declaration pass.
/// Methods can precede their contracts in the snapshot.
#[derive(Default)]
pub(super) struct ContractCollector<'a> {
    groups: FxHashMap<Selector<'a>, usize>,
    methods: Vec<(Selector<'a>, Uuid)>,
    candidates: GoContractCandidates,
}

impl<'a> ContractCollector<'a> {
    pub(super) fn record(
        &mut self,
        id: Uuid,
        name: &'a str,
        file: &'a str,
        visibility: SymbolVisibility,
        role: CallableMemberKind,
    ) {
        let public = match visibility {
            SymbolVisibility::Public => true,
            SymbolVisibility::Unknown => name.starts_with(char::is_uppercase),
            _ => false,
        };
        let private = (!public).then(|| Path::new(file).parent()).flatten();
        let selector = (name, private);
        match role {
            CallableMemberKind::Contract => {
                let group = *self.groups.entry(selector).or_insert_with(|| {
                    let group = self.candidates.methods.len();
                    self.candidates.methods.push(Vec::new());
                    self.candidates.contract_groups.push(Vec::new());
                    group
                });
                self.candidates.contracts.insert(id, group);
                self.candidates.contract_groups[group].push(id);
            }
            CallableMemberKind::Receiver => self.methods.push((selector, id)),
            CallableMemberKind::Free => {}
        }
    }

    pub(super) fn finish(mut self) -> GoContractCandidates {
        for (selector, id) in self.methods {
            if let Some(&group) = self.groups.get(&selector) {
                self.candidates.methods[group].push(id);
                self.candidates.method_groups.insert(id, group);
            }
        }
        self.candidates
    }
}

impl GoContractCandidates {
    pub(super) fn group(&self, id: Uuid) -> Option<usize> {
        self.contracts.get(&id).copied()
    }

    pub(super) fn contracts_for(&self, id: Uuid) -> &[Uuid] {
        self.method_groups
            .get(&id)
            .map_or(&[], |&g| self.contract_groups[g].as_slice())
    }

    pub(super) fn targets(&self, id: Uuid) -> &[Uuid] {
        self.contracts
            .get(&id)
            .map_or(&[], |&group| self.methods[group].as_slice())
    }
}
