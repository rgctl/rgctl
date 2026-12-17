//! Link native expression occurrences to scoped CFG positions while lowering.
use super::*;
use crate::hash_maps::{FxHashMap, FxHashSet};
use crate::operands::*;

#[derive(Default)]
pub(super) struct OperandAnchors {
    names: FxHashMap<String, OperandNameId>,
    values: FxHashMap<(u32, u32), ExpressionId>,
    assignments: FxHashMap<(u32, u32), ExpressionId>,
    reads: Vec<(OperandSpan, ExpressionId, OperandNameId)>,
    slots: FxHashMap<String, LocalSlotId>,
}

fn checked_index(value: usize) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::ParseError {
        file: "source".into(),
        line: 0,
        message: "local operand index exceeds u32".into(),
    })
}

impl OperandAnchors {
    pub(super) fn new(facts: &FunctionOperands) -> Self {
        let mut result = Self::default();
        if facts.status != OperandStatus::Captured {
            return result;
        }
        result.names.reserve(facts.names.len());
        for (i, name) in facts.names.iter().enumerate() {
            result.names.insert(name.clone(), OperandNameId(i as u32));
        }
        let selectors: FxHashSet<_> = if facts.language == OperandLanguage::Java {
            facts.calls.iter().map(|call| call.callee).collect()
        } else {
            FxHashSet::default()
        };
        result.values.reserve(facts.expressions.len());
        for (i, expression) in facts.expressions.iter().enumerate() {
            let id = ExpressionId(i as u32);
            if let Some(span) = expression.span {
                result.values.insert((span.start, span.end), id);
                if let ExpressionKind::Name(name) = expression.kind
                    && !selectors.contains(&id)
                {
                    result.reads.push((span, id, name));
                }
            }
        }
        for assignment in &facts.assignment_values {
            result.assignments.insert(
                (assignment.target.start, assignment.target.end),
                assignment.value,
            );
        }
        result
            .reads
            .sort_by_key(|(span, id, _)| (span.start, span.end, id.0));
        result
    }

    pub(super) fn has_slot(&self, scoped: &str) -> bool {
        self.slots.contains_key(scoped)
    }
}

impl CfgBuilder<'_> {
    fn operand_statement(&self) -> Result<StatementRef> {
        Ok(StatementRef {
            block: self.current_block,
            index: checked_index(self.cfg.blocks[&self.current_block].statements.len())?,
        })
    }

    fn operand_slot(&mut self, scoped: &str) -> Result<LocalSlotId> {
        if let Some(&slot) = self.operand_anchors.slots.get(scoped) {
            return Ok(slot);
        }
        let name = if let Some(&name) = self.operand_anchors.names.get(scoped) {
            name
        } else {
            let id = OperandNameId(checked_index(self.cfg.operands.names.len())?);
            self.cfg.operands.names.push(scoped.into());
            self.operand_anchors.names.insert(scoped.into(), id);
            id
        };
        let slot = LocalSlotId(checked_index(self.cfg.operands.local_slots.len())?);
        let declared = if self.cfg.operands.language == OperandLanguage::Go {
            let bare = scoped.split_once('#').map_or(scoped, |(bare, _)| bare);
            self.scope_frames
                .iter()
                .rev()
                .find_map(|frame| frame.get(bare))
                .is_some_and(|binding| binding == scoped)
        } else {
            false
        };
        self.cfg
            .operands
            .local_slots
            .push(LocalSlot::new(name, declared));
        self.operand_anchors.slots.insert(scoped.into(), slot);
        Ok(slot)
    }

    fn operand_slot_for_raw_name(&mut self, raw_name: OperandNameId) -> Result<LocalSlotId> {
        // Fast path: resolve against scope frames without allocating a String on slot hit.
        if let Some(bare) = self.cfg.operands.operand_name(raw_name) {
            let scoped = self.resolve_local_ref(bare);
            if let Some(&slot) = self.operand_anchors.slots.get(scoped) {
                return Ok(slot);
            }
            let owned = scoped.to_owned();
            return self.operand_slot(&owned);
        }
        self.operand_slot("")
    }

    pub(super) fn capture_formal_write(&mut self, scoped: &str, value: ExpressionId) -> Result<()> {
        let slot = self.operand_slot(scoped)?;
        let statement = self.operand_statement()?;
        self.cfg.operands.local_writes.push(LocalWriteFact {
            slot,
            value: Some(value),
            statement,
        });
        Ok(())
    }

    pub(super) fn capture_local_reads(&mut self, node: Node<'_>, used: &[String]) -> Result<()> {
        if self.cfg.operands.status != OperandStatus::Captured
            || used.is_empty()
            || self.operand_anchors.reads.is_empty()
        {
            return Ok(());
        }
        let start = checked_index(node.start_byte())?;
        let end = checked_index(node.end_byte())?;
        let first = self
            .operand_anchors
            .reads
            .partition_point(|(span, _, _)| span.start < start);
        let last = self
            .operand_anchors
            .reads
            .partition_point(|(span, _, _)| span.start < end);
        let selected: smallvec::SmallVec<[(ExpressionId, OperandNameId); 4]> =
            self.operand_anchors.reads[first..last]
                .iter()
                .filter(|(span, _, name)| {
                    span.end <= end
                        && self
                            .cfg
                            .operands
                            .operand_name(*name)
                            .is_some_and(|n| used.iter().any(|v| v == n))
                })
                .map(|(_, value, name)| (*value, *name))
                .collect();
        let statement = self.operand_statement()?;
        for (value, raw_name) in selected {
            let slot = self.operand_slot_for_raw_name(raw_name)?;
            self.cfg.operands.local_uses.push(LocalUseFact {
                value,
                slot,
                statement,
            });
        }
        Ok(())
    }

    pub(super) fn capture_local_writes(
        &mut self,
        node: Node<'_>,
        source: &[u8],
        defined: &[DefVar],
    ) -> Result<()> {
        if self.cfg.operands.status != OperandStatus::Captured
            || !defined.iter().any(|d| matches!(d, DefVar::Local(_)))
        {
            return Ok(());
        }
        let candidates = crate::operands::local_write_sources(node);
        let statement = self.operand_statement()?;
        for definition in defined {
            let DefVar::Local(scoped) = definition else {
                continue;
            };
            let mut matches = candidates.iter().filter(|(target, _)| {
                matches!(
                    target.kind(),
                    "identifier" | "simple_identifier" | "variable_name" | "variable"
                ) && target.utf8_text(source).ok().is_some_and(|raw| {
                    self.resolve_local_ref(raw.trim_start_matches('$')) == scoped.as_str()
                })
            });
            let candidate = matches.next();
            let value = if matches.next().is_none() {
                candidate
                    .and_then(|(_, rhs)| *rhs)
                    .and_then(|rhs| {
                        let key = (
                            u32::try_from(rhs.start_byte()).ok()?,
                            u32::try_from(rhs.end_byte()).ok()?,
                        );
                        self.operand_anchors.values.get(&key).copied()
                    })
                    .or_else(|| {
                        let (target, _) = candidate?;
                        let key = (
                            u32::try_from(target.start_byte()).ok()?,
                            u32::try_from(target.end_byte()).ok()?,
                        );
                        self.operand_anchors.assignments.get(&key).copied()
                    })
            } else {
                None
            };
            let slot = self.operand_slot(scoped)?;
            self.cfg.operands.local_writes.push(LocalWriteFact {
                slot,
                value,
                statement,
            });
            if value.is_none() {
                self.cfg.operands.diagnostics.push(OperandDiagnostic {
                    span: OperandSpan {
                        start: checked_index(node.start_byte())?,
                        end: checked_index(node.end_byte())?,
                    },
                    kind: OperandDiagnosticKind::LocalWriteShape,
                });
            }
        }
        Ok(())
    }
}
