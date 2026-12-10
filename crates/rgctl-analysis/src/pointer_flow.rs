//! Sparse intra-procedural pointer facts and their store effects.

use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use smallvec::SmallVec;

use crate::cfg::{BasicBlock, ControlFlowGraph, DefVar};
use crate::hash_maps::{FxHashMap, FxHashSet};
use crate::operands::StatementRef;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct PointerFacts {
    pub operations: Vec<(StatementRef, PointerOperation)>,
    pub address_taken: Vec<String>,
    pub has_nested_callable: bool,
}

impl PointerFacts {
    pub fn has_stores(&self) -> bool {
        self.operations
            .iter()
            .any(|(_, op)| matches!(op, PointerOperation::Store(_)))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum PointerOperation {
    Assign { local: String, value: PointerValue },
    Store(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum PointerValue {
    Address(String),
    Copy(String),
}

#[derive(Default)]
pub(crate) struct IndirectWrite {
    pub definite: BTreeSet<String>,
    pub possible: BTreeSet<String>,
}

pub(crate) type IndirectWrites = FxHashMap<StatementRef, IndirectWrite>;

#[derive(Clone, Default, PartialEq, Eq)]
struct Targets<'a> {
    locals: FxHashSet<&'a str>,
    unknown: bool,
}

type PointerState<'a> = FxHashMap<&'a str, Targets<'a>>;

struct PointerFlow<'a> {
    operations: FxHashMap<StatementRef, SmallVec<[&'a PointerOperation; 1]>>,
    address_taken: FxHashSet<&'a str>,
    has_nested_callable: bool,
}

/// Resolve only functions for which lowering captured a native pointer store.
pub(crate) fn resolve_indirect_writes(cfg: &ControlFlowGraph) -> IndirectWrites {
    let facts = &cfg.pointer_facts;
    if !facts.has_stores() || facts.address_taken.is_empty() {
        return IndirectWrites::default();
    }
    let mut flow = PointerFlow {
        operations: FxHashMap::default(),
        address_taken: facts.address_taken.iter().map(String::as_str).collect(),
        has_nested_callable: facts.has_nested_callable,
    };
    for (at, op) in &facts.operations {
        flow.operations.entry(*at).or_default().push(op);
    }

    let mut inputs = FxHashMap::default();
    let mut outputs = FxHashMap::default();
    let mut pending = VecDeque::from([cfg.entry]);
    let mut queued = FxHashSet::from_iter([cfg.entry]);
    while let Some(id) = pending.pop_front() {
        queued.remove(&id);
        let mut incoming = if id == cfg.entry {
            Some(PointerState::default())
        } else {
            None
        };
        for pred in cfg.predecessors(id) {
            if let Some(state) = outputs.get(pred) {
                if let Some(input) = &mut incoming {
                    merge_pointers(input, state);
                } else {
                    incoming = Some(state.clone());
                }
            }
        }
        let Some(input) = incoming else { continue };
        let mut output = input.clone();
        flow.transfer(&cfg.blocks[&id], &mut output, |_, _| {});
        inputs.insert(id, input);
        if outputs.get(&id) != Some(&output) {
            outputs.insert(id, output);
            pending.extend(
                cfg.successors(id)
                    .iter()
                    .copied()
                    .filter(|id| queued.insert(*id)),
            );
        }
    }

    let mut writes = IndirectWrites::default();
    for (id, mut state) in inputs {
        flow.transfer(&cfg.blocks[&id], &mut state, |at, targets| {
            if targets.locals.is_empty() {
                return;
            }
            let write = writes.entry(at).or_default();
            let dest = if !targets.unknown && targets.locals.len() == 1 {
                &mut write.definite
            } else {
                &mut write.possible
            };
            dest.extend(targets.locals.iter().map(|name| (*name).to_owned()));
        });
    }
    writes
}

fn merge_pointers<'a>(into: &mut PointerState<'a>, from: &PointerState<'a>) {
    for (&local, targets) in into.iter_mut() {
        if let Some(other) = from.get(local) {
            targets.locals.extend(&other.locals);
            targets.unknown |= other.unknown;
        } else {
            targets.unknown = true;
        }
    }
    for (&local, other) in from {
        into.entry(local).or_insert_with(|| Targets {
            locals: other.locals.clone(),
            unknown: true,
        });
    }
}

impl<'a> PointerFlow<'a> {
    fn read(&self, state: &PointerState<'a>, local: &str) -> Targets<'a> {
        let mut targets = state.get(local).cloned().unwrap_or_else(|| Targets {
            unknown: true,
            ..Targets::default()
        });
        // An addressable pointer slot or a captured local may be rebound indirectly.
        targets.unknown |= self.has_nested_callable || self.address_taken.contains(local);
        targets
    }

    fn transfer(
        &self,
        block: &'a BasicBlock,
        state: &mut PointerState<'a>,
        mut store: impl FnMut(StatementRef, Targets<'a>),
    ) {
        for (index, statement) in block.statements.iter().enumerate() {
            let at = StatementRef {
                block: block.id,
                index: index as u32,
            };
            let mut assignments = SmallVec::<[(&str, Targets<'a>); 1]>::new();
            for op in self.operations.get(&at).into_iter().flatten() {
                match op {
                    PointerOperation::Store(pointer) => store(at, self.read(state, pointer)),
                    PointerOperation::Assign { local, value } => {
                        let targets = match value {
                            PointerValue::Address(target) => Targets {
                                locals: FxHashSet::from_iter([target.as_str()]),
                                unknown: false,
                            },
                            PointerValue::Copy(source) => self.read(state, source),
                        };
                        assignments.push((local.as_str(), targets));
                    }
                }
            }
            // Evaluate every RHS and pointer address before any LHS writes.
            for defined in &statement.defined_vars {
                if let DefVar::Local(local) = defined {
                    state.remove(local.as_str());
                }
            }
            for (local, targets) in assignments {
                if !targets.locals.is_empty() {
                    state.insert(local, targets);
                }
            }
        }
    }
}
