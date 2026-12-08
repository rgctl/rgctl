//! Conservative contract targets when the receiver's type declaration is missing.
use rgctl_error::Result;
use rgctl_graph::{columnar_snapshot::ColumnarGraphMmap, schema::NodeType};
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

impl GoContractCandidates {
    pub(super) fn from_snapshot(col: &ColumnarGraphMmap) -> Result<Self> {
        // Interface methods have a MethodElem signature starting with the selector.
        // Receiver declarations start with the func keyword and receiver list. The
        // signature column retains the declaration even if the receiver type's file
        // is outside this snapshot. Only group selectors occurring in a contract.
        let mut groups = FxHashMap::default();
        let mut result = Self::default();
        for contracts in [true, false] {
            for row in 0..col.node_count() {
                if col.node_type_at(row)? != NodeType::Function {
                    continue;
                }
                let Some(file) = col.node_file_path_str(row)?.filter(|p| p.ends_with(".go")) else {
                    continue;
                };
                let method = col.node_name_str(row)?;
                let Some(signature) = col.node_signature_str(row)? else {
                    continue;
                };
                let package = Path::new(file).parent();
                let private = (!method.starts_with(char::is_uppercase)).then_some(package);
                let selector = (method, private);
                if contracts {
                    if !signature
                        .strip_prefix(method)
                        .is_some_and(|rest| rest.trim_start().starts_with(['(', '/']))
                    {
                        continue;
                    }
                    let group = *groups.entry(selector).or_insert_with(|| {
                        result.methods.push(Vec::new());
                        result.contract_groups.push(Vec::new());
                        result.methods.len() - 1
                    });
                    let id = col.node_id_at(row)?;
                    result.contracts.insert(id, group);
                    result.contract_groups[group].push(id);
                } else if let Some(&group) = groups.get(&selector) {
                    // Only the first source line is stored for a concrete method.
                    // Comments or a newline after func can hide the receiver list.
                    if !signature.strip_prefix("func").is_some_and(|rest| {
                        let rest = rest.trim_start();
                        rest.starts_with(['(', '/']) || rest.is_empty()
                    }) {
                        continue;
                    }
                    let id = col.node_id_at(row)?;
                    result.methods[group].push(id);
                    result.method_groups.insert(id, group);
                }
            }
        }
        Ok(result)
    }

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
