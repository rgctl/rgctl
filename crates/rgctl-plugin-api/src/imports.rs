//! Indexed selection of source-written import bindings. Adapters supply syntax
//! evidence; qualified-name hints alone never prove that an alias was used.
use crate::{ImportBinding, ImportCall, Symbol};
use std::collections::{BTreeSet, HashMap, HashSet};

struct Candidate<'a> {
    binding: &'a ImportBinding,
    start: u32,
}

struct VisibleInterval {
    start: u32,
    end: u32,
    winner: usize,
    ambiguous: bool,
}

struct LocalBindings<'a> {
    candidates: Vec<Candidate<'a>>,
    intervals: Vec<VisibleInterval>,
    default_members: Vec<VisibleInterval>,
    named_members: HashMap<&'a str, Vec<VisibleInterval>>,
}

impl<'a> LocalBindings<'a> {
    fn new(candidates: Vec<Candidate<'a>>) -> Self {
        let intervals = Self::intervals_for(&candidates, |_| true);
        let default_members = Self::intervals_for(&candidates, |binding| !binding.has_show);
        let names: HashSet<&str> = candidates
            .iter()
            .flat_map(|candidate| candidate.binding.show.iter().chain(&candidate.binding.hide))
            .map(AsRef::as_ref)
            .collect();
        let named_members = names
            .into_iter()
            .map(|name| {
                let intervals = Self::intervals_for(&candidates, |binding| {
                    (!binding.has_show || binding.show.iter().any(|item| item.as_ref() == name))
                        && !binding.hide.iter().any(|item| item.as_ref() == name)
                });
                (name, intervals)
            })
            .collect();
        Self {
            candidates,
            intervals,
            default_members,
            named_members,
        }
    }

    fn intervals_for(
        candidates: &[Candidate<'a>],
        allowed: impl Fn(&ImportBinding) -> bool,
    ) -> Vec<VisibleInterval> {
        let mut events = Vec::with_capacity(candidates.len().saturating_mul(2));
        for (index, candidate) in candidates.iter().enumerate() {
            if !allowed(candidate.binding) {
                continue;
            }
            let (start, end) = candidate.binding.scope.unwrap_or((0, u32::MAX));
            if start >= end {
                continue;
            }
            events.push((start, true, index));
            events.push((end, false, index));
        }
        events.sort_unstable();
        let mut active = BTreeSet::new();
        let mut intervals: Vec<VisibleInterval> = Vec::with_capacity(events.len());
        let mut offset = 0;
        while offset < events.len() {
            let position = events[offset].0;
            while offset < events.len() && events[offset].0 == position {
                let (_, enters, index) = events[offset];
                let width = candidates[index]
                    .binding
                    .scope
                    .map_or(u32::MAX, |(a, b)| b.saturating_sub(a));
                if enters {
                    active.insert((width, index));
                } else {
                    active.remove(&(width, index));
                }
                offset += 1;
            }
            let Some(&(end, _, _)) = events.get(offset) else {
                break;
            };
            let mut visible = active.iter();
            let Some(&(width, winner)) = visible.next() else {
                continue;
            };
            let ambiguous = visible
                .next()
                .is_some_and(|&(next_width, _)| next_width == width);
            if let Some(previous) = intervals.last_mut()
                && previous.end == position
                && previous.winner == winner
                && previous.ambiguous == ambiguous
            {
                previous.end = end;
            } else {
                intervals.push(VisibleInterval {
                    start: position,
                    end,
                    winner,
                    ambiguous,
                });
            }
        }
        intervals
    }

    fn at(intervals: &[VisibleInterval], at: u32) -> Option<&VisibleInterval> {
        let limit = intervals.partition_point(|interval| interval.start <= at);
        intervals
            .get(limit.checked_sub(1)?)
            .filter(|interval| at < interval.end)
    }
}

/// Built once per file. Visibility intervals resolve the narrowest lexical
/// binding in O(log K), including files with many scopes reusing one alias.
pub struct ImportCallIndex<'a> {
    by_local: HashMap<&'a str, LocalBindings<'a>>,
}

impl<'a> ImportCallIndex<'a> {
    pub fn new(symbols: &'a [Symbol]) -> Self {
        let mut by_local: HashMap<&str, Vec<_>> = HashMap::new();
        for symbol in symbols {
            let Some(binding) = symbol.import_binding.as_deref() else {
                continue;
            };
            if binding.type_only || binding.exported || binding.arity.is_some() {
                continue;
            }
            let Some(start) = symbol.start_byte else {
                continue;
            };
            by_local
                .entry(&binding.local)
                .or_default()
                .push(Candidate { binding, start });
        }
        Self {
            by_local: by_local
                .into_iter()
                .map(|(name, candidates)| (name, LocalBindings::new(candidates)))
                .collect(),
        }
    }

    /// None means no visible local import. A visible but ambiguous or filtered
    /// import returns explicit unresolved provenance so generic declaration
    /// resolution cannot capture an unrelated same-spelled callable.
    pub fn select(&self, local: &str, member: Option<&str>, at: u32) -> Option<ImportCall> {
        let bindings = self.by_local.get(local)?;
        let visible = LocalBindings::at(&bindings.intervals, at)?;
        let allowed = member.map_or(Some(visible), |member| {
            let first = member.split(['.', ':', '\\']).next().unwrap_or(member);
            LocalBindings::at(
                bindings
                    .named_members
                    .get(first)
                    .unwrap_or(&bindings.default_members),
                at,
            )
        });
        let (interval, filtered) = allowed.map_or((visible, true), |interval| (interval, false));
        let winner = &bindings.candidates[interval.winner];
        let binding = winner.binding;
        Some(ImportCall {
            binding_start: winner.start,
            local: binding.local.clone(),
            member: member.map(Into::into),
            unresolved: interval.ambiguous || filtered,
        })
    }
}

/// Indexed named-call imports whose language syntax explicitly lists arities.
/// Syntax adapters supply the argument count; visibility and ambiguity retain
/// the same rules as ordinary source import bindings.
pub struct ImportArityCallIndex<'a> {
    by_arity: HashMap<u16, ImportCallIndex<'a>>,
}
impl<'a> ImportArityCallIndex<'a> {
    pub fn new(symbols: &'a [Symbol]) -> Self {
        let mut groups: HashMap<u16, HashMap<&str, Vec<Candidate<'a>>>> = HashMap::new();
        for symbol in symbols {
            let Some(binding) = symbol.import_binding.as_deref() else {
                continue;
            };
            if binding.type_only || binding.exported {
                continue;
            }
            let (Some(arity), Some(start)) = (binding.arity, symbol.start_byte) else {
                continue;
            };
            groups
                .entry(arity)
                .or_default()
                .entry(&binding.local)
                .or_default()
                .push(Candidate { binding, start });
        }
        Self {
            by_arity: groups
                .into_iter()
                .map(|(arity, groups)| {
                    (
                        arity,
                        ImportCallIndex {
                            by_local: groups
                                .into_iter()
                                .map(|(name, candidates)| (name, LocalBindings::new(candidates)))
                                .collect(),
                        },
                    )
                })
                .collect(),
        }
    }

    pub fn select(&self, local: &str, arity: u16, at: u32) -> Option<ImportCall> {
        self.by_arity.get(&arity)?.select(local, None, at)
    }
}
