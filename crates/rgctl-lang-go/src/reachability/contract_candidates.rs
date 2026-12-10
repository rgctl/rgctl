//! Conservative contract targets when the receiver's type declaration is missing.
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
    pub(super) fn record(&mut self, id: Uuid, name: &'a str, file: &'a str, signature: &str) {
        let private = (!name.starts_with(char::is_uppercase))
            .then(|| Path::new(file).parent())
            .flatten();
        let selector = (name, private);
        // The stored declaration signature is available even when the
        // receiver's type declaration is outside the selected snapshot.
        if signature
            .strip_prefix(name)
            .is_some_and(|rest| rest.trim_start().starts_with(['(', '/']))
        {
            let group = *self.groups.entry(selector).or_insert_with(|| {
                let group = self.candidates.methods.len();
                self.candidates.methods.push(Vec::new());
                self.candidates.contract_groups.push(Vec::new());
                group
            });
            self.candidates.contracts.insert(id, group);
            self.candidates.contract_groups[group].push(id);
        }
        if signature.strip_prefix("func").is_some_and(|rest| {
            let rest = rest.trim_start();
            rest.starts_with(['(', '/']) || rest.is_empty()
        }) {
            self.methods.push((selector, id));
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
