//! Candidate invocations over one Go source snapshot and its procedural archive.
//! Operand transfers select targets only when the receiving value is invoked.
//! Build this index on demand. Arity groups stay shared throughout a traversal.
use rgctl_analysis::cfg_pdg_archive::{CfgPdgArchiveMmap, CfgPdgRecord};
use rgctl_analysis::local_value_flow::{LocalFlowDiagnostic, LocalValueFlow};
use rgctl_analysis::operands::*;
use rgctl_analysis::reachability::{
    InvocationCandidates, InvocationProvider, ReachabilityIndex, ReachabilityLanguage,
    RuntimeReachability,
};
use rgctl_error::{Error, Result};
use rgctl_graph::{
    SnapshotNodeStore,
    schema::{EdgeType, NodeType},
};
use rustc_hash::{FxHashMap as Map, FxHashSet as Set};
use std::path::Path;

use uuid::Uuid;

#[path = "reachability/contract_candidates.rs"]
mod contract_candidates;

// Local slot suffixes are CFG scope identities, not part of a Go identifier.
// Exact string interning keeps mutation ownership independent of hash collisions.
fn cell_name(name: &str, decl: &Declarations<'_>) -> u64 {
    decl.cell_names
        .get(name.split('#').next().unwrap_or(name))
        .copied()
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
enum Origin {
    Body(Uuid),
    Formal(Uuid, u32),
    // Look up supplies through an interface without assuming it has a caller.
    ContractArgument(Uuid, u32),
    Returned(Uuid),
    IndirectArgument(u32),
    AllArguments(Uuid),
    Captured(Uuid, u64),
    Cell(Uuid, u64),
    ReflectCall,
    MakeFunc,
    MethodExpression(Uuid),
    Opaque,
    NonCallable,
}

#[derive(Default)]
struct Resolution {
    opaque: bool,
    may_receive_yield: bool,
    reflect_call: bool,
}

#[derive(Debug)]
struct Site {
    offset: u32,
    origins: Vec<Origin>,
    arity: Option<u32>,
    range: bool,
}

/// Runtime reachability using Go invocation evidence.
pub type GoReachability = RuntimeReachability<GoIndex>;

/// Query-local projection. Building it decodes one Go record at a time.
/// It never stores the cross product of invocation sites and compatible bodies.
#[derive(Default)]
pub struct GoIndex {
    verified: Set<Uuid>,
    complete_callers: bool,
    covered: Set<Uuid>,
    implemented_contracts: Map<Uuid, Vec<Uuid>>,
    supplies: Map<Origin, Set<Origin>>,
    indirect_arguments: Map<u32, Set<Origin>>,
    receiver_methods: Set<Uuid>,
    sites: Map<Uuid, Vec<Site>>,
    direct_sites: Map<Uuid, Vec<(u32, Uuid)>>,
    dispatch_sites: Map<Uuid, Vec<(u32, Uuid)>>,
    structural_implementations: Map<Uuid, Vec<Uuid>>,
    arities: Map<u32, Vec<Uuid>>,
    flexible: Vec<Uuid>,
    parents: Map<Uuid, Uuid>,
    declared_cells: Set<(Uuid, u64)>,
    mutated_cells: Set<(Uuid, u64)>,
    escaped_cells: Vec<(Uuid, u64)>,
    range_owners: Vec<Uuid>,
    contract_candidates: contract_candidates::GoContractCandidates,
}

#[derive(Default)]
struct Declarations<'a> {
    names: Map<Uuid, &'a str>,
    files: Map<Uuid, &'a str>,
    package_names: Map<(&'a Path, &'a str), Vec<Uuid>>,
    offsets: Map<(&'a str, u32), Uuid>,
    imports: Map<(&'a str, &'a str), &'a str>,
    dot_reflect: Set<&'a str>,
    methods: Map<(&'a str, &'a str), Vec<Uuid>>,
    initializers: Set<Uuid>,
    parents: Map<Uuid, Uuid>,
    with_children: Set<Uuid>,
    cell_names: Map<String, u64>,
    references: Map<(Uuid, &'a str), Vec<Uuid>>,
    direct: Map<(Uuid, &'a str), Vec<Uuid>>,
    contract_callers: Set<Uuid>,
}

impl GoIndex {
    fn build_index(
        base: &SnapshotNodeStore,
        archive: &CfgPdgArchiveMmap,
        graph: &mut ReachabilityIndex,
    ) -> Result<Self> {
        let col = base.columnar().ok_or_else(|| {
            Error::GraphError("Go reachability requires a columnar snapshot".into())
        })?;
        let mut result = Self::default();
        let mut contracts = contract_candidates::ContractCollector::default();
        let mut decl = Declarations::default();
        let mut spans = Vec::new();
        let mut records = Vec::new();
        for row in 0..col.node_count() {
            let kind = col.node_type_at(row)?;
            let executable = kind == NodeType::Function
                || (kind == NodeType::Variable && col.node_is_package_initializer_at(row)?);
            if executable {
                graph.record_body(col.node_id_at(row)?);
            }
            if !matches!(
                kind,
                NodeType::Import | NodeType::Variable | NodeType::Function
            ) {
                continue;
            }
            let Some(file) = col.node_file_path_str(row)?.filter(|p| p.ends_with(".go")) else {
                continue;
            };
            let name = col.node_name_str(row)?;
            if kind == NodeType::Import {
                if let Some(target) = col.node_qualified_name_str(row)? {
                    if name == "." && target == "reflect" {
                        decl.dot_reflect.insert(file);
                    }
                    decl.imports.insert((file, name), target);
                }
                continue;
            }
            if !executable {
                continue;
            }
            let id = col.node_id_at(row)?;
            let span = col.node_declaration_span_at(row)?;
            records.push((id, row, file, span));
            if let Some((start, end)) = span {
                spans.push((file, start, std::cmp::Reverse(end), id));
            }
            if kind == NodeType::Variable {
                decl.initializers.insert(id);
                decl.names.insert(id, name);
                decl.files.insert(id, file);
            }
            if kind == NodeType::Function {
                if !name.starts_with("$lambda$")
                    && let Some(role) = col.node_callable_member_kind_at(row)?
                {
                    contracts.record(id, name, file, col.node_visibility_at(row)?, role);
                }
                decl.files.insert(id, file);
                decl.names.insert(id, name);
                if let Some((receiver, _)) = col
                    .node_qualified_name_str(row)?
                    .and_then(|n| n.rsplit_once('.'))
                {
                    decl.methods
                        .entry((receiver.rsplit('.').next().unwrap_or(receiver), name))
                        .or_default()
                        .push(id);
                }
                if let Some(parent) = Path::new(file).parent() {
                    decl.package_names
                        .entry((parent, name))
                        .or_default()
                        .push(id);
                }
                if name.starts_with("$lambda$")
                    && let Some((start, _)) = span
                {
                    decl.offsets.insert((file, start), id);
                }
            }
        }
        result.contract_candidates = contracts.finish();
        // Source nesting, rather than generated lambda labels, determines a
        // captured cell's owner. Sort once and retain only the active interval stack.
        spans.sort_unstable();
        let mut parents: Vec<(&str, u32, Uuid)> = Vec::new();
        for (file, start, std::cmp::Reverse(end), id) in spans {
            while parents
                .last()
                .is_some_and(|&(f, e, _)| f != file || start >= e || end > e)
            {
                parents.pop();
            }
            if let Some(&(_, _, parent)) = parents.last() {
                decl.parents.insert(id, parent);
                decl.with_children.insert(parent);
            }
            parents.push((file, end, id));
        }
        result.parents.clone_from(&decl.parents);
        base.for_each_edge(|src, dst, ty| {
            if matches!(ty, EdgeType::Calls | EdgeType::Overrides)
                && graph.contains_body(src)
                && graph.contains_body(dst)
            {
                graph.record_edge(src, dst, ty);
            }
            if decl.files.contains_key(&src) && decl.files.contains_key(&dst) {
                match ty {
                    EdgeType::Calls => {
                        if let Some(&name) = decl.names.get(&dst)
                            && !decl.initializers.contains(&dst)
                        {
                            decl.direct.entry((src, name)).or_default().push(dst);
                        }
                        if result.contract_candidates.group(dst).is_some() {
                            decl.contract_callers.insert(src);
                        }
                    }
                    EdgeType::References => {
                        if let Some(&name) = decl.names.get(&dst)
                            && !decl.initializers.contains(&dst)
                        {
                            decl.references.entry((src, name)).or_default().push(dst);
                        }
                    }
                    EdgeType::Overrides => {
                        result
                            .implemented_contracts
                            .entry(src)
                            .or_default()
                            .push(dst);
                        if result.contract_candidates.group(dst).is_some()
                            && result.contract_candidates.group(src).is_none()
                        {
                            result
                                .structural_implementations
                                .entry(dst)
                                .or_default()
                                .push(src);
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        })?;
        let mut free_functions = Set::default();
        let mut simple = Map::default();
        for (id, row, file, span) in records {
            let hash = col.node_code_hash_str(row)?;
            if let Some(record) = archive.load_record(id)?
                && record.function_id == id
                && record.file_path.as_deref() == Some(file)
                && record.function_name == decl.names[&id]
                && hash == Some(record.code_hash.as_str())
                && span.is_some()
                && span == record.cfg.operands.span.map(|s| (s.start, s.end))
                && record.cfg.operands.status == OperandStatus::Captured
                && record.cfg.operands.language == OperandLanguage::Go
                && record.cfg.operands.valid_references()
            {
                if !decl.initializers.contains(&id) {
                    result.verified.insert(id);
                }
                let ops = &record.cfg.operands;
                if ops.package_function {
                    free_functions.insert(id);
                }
                if ops
                    .local_call_inventory
                    .is_some_and(|n| n as usize == ops.calls.len())
                {
                    // A same-file package declaration is present in every build
                    // admitting the caller. Resolve each native site independently.
                    let callees: Option<Vec<Uuid>> = ops
                        .calls
                        .iter()
                        .map(|c| {
                            let ExpressionKind::Name(name) =
                                ops.expressions[c.callee.0 as usize].kind
                            else {
                                return None;
                            };
                            let ids = decl.direct.get(&(id, ops.operand_name(name)?))?;
                            let [to] = ids.as_slice() else { return None };
                            (decl.files.get(to) == Some(&file)).then_some(*to)
                        })
                        .collect();
                    if let Some(callees) = callees {
                        simple.insert(id, callees);
                    }
                }
                for name in &ops.names {
                    let name = name.split('#').next().unwrap_or(name);
                    let next = decl.cell_names.len() as u64 + 1;
                    decl.cell_names.entry(name.to_owned()).or_insert(next);
                }
                result.add_record(id, &record, &decl);
            } else if !decl.initializers.contains(&id) {
                // Missing declaration arity may fit any unknown invocation.
                result.flexible.push(id);
            }
        }
        // An escape in a closure changes the nearest declared captured cell,
        // even though that closure has its own procedural operand record.
        for (mut owner, name) in std::mem::take(&mut result.escaped_cells) {
            loop {
                if result.declared_cells.contains(&(owner, name)) {
                    result.mutated_cells.insert((owner, name));
                    break;
                }
                let Some(&parent) = result.parents.get(&owner) else {
                    break;
                };
                owner = parent;
            }
        }
        result
            .covered
            .extend(simple.into_iter().filter_map(|(id, targets)| {
                targets
                    .iter()
                    .all(|t| free_functions.contains(t))
                    .then_some(id)
            }));
        // A range invocation supplies the enclosing loop body as the iterator's
        // first (yield) argument. Opaque invocations share the continuation list.
        let mut yields = Vec::new();
        for (&owner, sites) in &result.sites {
            for site in sites.iter().filter(|s| s.range) {
                result.range_owners.push(owner);
                let mut iterators = Set::default();
                result.resolve(&site.origins, &mut iterators);
                yields.extend(iterators.into_iter().map(|iter| (iter, owner)));
            }
        }
        for (iterator, owner) in yields {
            result
                .supplies
                .entry(Origin::Formal(iterator, 0))
                .or_default()
                .insert(Origin::Body(owner));
        }
        Ok(result)
    }

    fn add_record(&mut self, id: Uuid, record: &CfgPdgRecord, decl: &Declarations<'_>) {
        let ops = &record.cfg.operands;
        if ops.receiver_convention == ReceiverConvention::Explicit {
            self.receiver_methods.insert(id);
        }
        if !(ops.package_function && decl.names[&id] == "init") && !decl.initializers.contains(&id)
        {
            let n = ops
                .formals
                .iter()
                .filter(|f| f.kind != FormalKind::Receiver)
                .count() as u32;
            if ops
                .formals
                .iter()
                .any(|f| f.kind == FormalKind::VariadicPositional)
            {
                self.flexible.push(id);
            } else {
                self.arities.entry(n).or_default().push(id);
                if ops.receiver_convention == ReceiverConvention::Explicit {
                    self.arities.entry(n + 1).or_default().push(id);
                }
            }
        }
        let flow = LocalValueFlow::build(&record.cfg, &record.pdg, Default::default());
        let mut inputs: Map<ExpressionId, Vec<ExpressionId>> = Map::default();
        for transfer in flow.transfers {
            inputs.entry(transfer.to).or_default().push(transfer.from);
        }
        let mut uncertain = Set::default();
        let mut partial = false;
        for diagnostic in flow.diagnostics {
            match diagnostic {
                LocalFlowDiagnostic::UnmodeledWrite(value)
                | LocalFlowDiagnostic::AmbiguousOccurrence(value)
                | LocalFlowDiagnostic::IntraStatementWrites(value) => {
                    uncertain.insert(value);
                }
                LocalFlowDiagnostic::InvalidReference
                | LocalFlowDiagnostic::IncompatiblePdg
                | LocalFlowDiagnostic::LimitReached => partial = true,
                // Ordinary references to declarations are not local definitions.
                LocalFlowDiagnostic::UnboundRead(_) | LocalFlowDiagnostic::PartialOperands => {}
            }
        }
        let mut locals = Set::default();
        for write in &ops.local_writes {
            let Some(name) = ops
                .local_slots
                .get(write.slot.0 as usize)
                .and_then(|&n| ops.operand_name(n))
            else {
                continue;
            };
            let name = cell_name(name, decl);
            locals.insert(name);
            if ops
                .declared_local_slots
                .binary_search_by_key(&write.slot.0, |slot| slot.0)
                .is_err()
            {
                self.escaped_cells.push((id, name));
                continue;
            }
            self.declared_cells.insert((id, name));
            if decl.with_children.contains(&id) {
                // Captured cells can change between creation and invocation.
                // Preserve parameter identity for iterator continuations; other
                // cells conservatively retain unknown values until a cell solver
                // can prove their complete lifetime value set.
                let origin = write
                    .value
                    .and_then(|v| ops.expressions.get(v.0 as usize))
                    .and_then(|v| match v.kind {
                        ExpressionKind::Formal(f) => ops.formals.get(f.0 as usize),
                        _ => None,
                    })
                    .and_then(|f| match f.kind {
                        FormalKind::Positional(n) => Some(Origin::Formal(id, n)),
                        _ => None,
                    })
                    .unwrap_or(Origin::Opaque);
                self.supplies
                    .entry(Origin::Captured(id, name))
                    .or_default()
                    .insert(origin);
            }
        }
        for &name in &ops.escaped_locals {
            if let Some(name) = ops.operand_name(name) {
                self.escaped_cells.push((id, cell_name(name, decl)));
            }
        }
        let proc = Procedure {
            id,
            ops,
            decl,
            inputs,
            locals,
            uncertain,
            partial,
        };
        for ret in &ops.returns {
            // A bare Go return reads its named result slots. Their final values
            // may differ from operands on other, explicit return paths.
            if ret.values.len == 0 || ops.deferred_result_writes {
                self.supplies
                    .entry(Origin::Returned(id))
                    .or_default()
                    .insert(Origin::Opaque);
            }
            for &value in ret.values.slice(&ops.inputs).unwrap_or_default() {
                self.supplies
                    .entry(Origin::Returned(id))
                    .or_default()
                    .extend(proc.origins(value));
            }
        }
        let mut selector_counts = Map::default();
        if decl.contract_callers.contains(&id) {
            for name in ops.calls.iter().filter_map(|call| proc.name(call.callee)) {
                *selector_counts.entry(name).or_insert(0usize) += 1;
            }
        }
        for call in &ops.calls {
            let args = call.arguments.slice(&ops.arguments).unwrap_or_default();
            let name = proc.name(call.callee);
            let member = matches!(
                ops.expressions[call.callee.0 as usize].kind,
                ExpressionKind::Member(_)
            );
            let static_targets = name
                .filter(|_| {
                    !member
                        && !decl.parents.contains_key(&id)
                        && !proc.inputs.contains_key(&call.callee)
                        && !proc
                            .locals
                            .contains(&cell_name(name.unwrap_or_default(), decl))
                })
                .and_then(|n| decl.direct.get(&(id, n)));
            // A local function value can supply arguments to the same formal
            // as a direct call. Keep both incoming value flows.
            let value_targets = if static_targets.is_none() {
                proc.origins(call.callee)
            } else {
                Vec::new()
            };
            let member_targets = member
                .then(|| name.and_then(|n| decl.direct.get(&(id, n))))
                .flatten();
            // Snapshot Calls edges are procedure-level. A single occurrence of
            // this selector and a single declaration let us bind the edge to
            // this operand without borrowing a sibling call's receiver.
            if let Some(name) = name
                && selector_counts.get(name) == Some(&1)
                && let Some([contract]) = member_targets.map(Vec::as_slice)
                && self.structural_implementations.contains_key(contract)
            {
                self.dispatch_sites
                    .entry(id)
                    .or_default()
                    .push((call.span.start, *contract));
            }
            let targets = static_targets
                .into_iter()
                .chain(member_targets)
                .flatten()
                .copied()
                .chain(value_targets.iter().filter_map(|origin| match origin {
                    Origin::Body(target) => Some(*target),
                    _ => None,
                }));
            let tuple = args.len() == 1
                && matches!(
                    ops.expressions[args[0].value.0 as usize].kind,
                    ExpressionKind::CallResult(_)
                );
            for target in targets {
                if tuple {
                    self.supplies
                        .entry(Origin::AllArguments(target))
                        .or_default()
                        .extend(proc.origins(args[0].value));
                }
                for (index, arg) in args.iter().enumerate() {
                    self.supplies
                        .entry(Origin::Formal(target, index as u32))
                        .or_default()
                        .extend(proc.origins(arg.value));
                }
            }
            for origin in &value_targets {
                if let Origin::MethodExpression(target) = origin {
                    if tuple {
                        self.supplies
                            .entry(Origin::AllArguments(*target))
                            .or_default()
                            .extend(proc.origins(args[0].value));
                    }
                    for (index, arg) in args.iter().skip(1).enumerate() {
                        self.supplies
                            .entry(Origin::Formal(*target, index as u32))
                            .or_default()
                            .extend(proc.origins(arg.value));
                    }
                }
            }
            let reflect = (member && matches!(name, Some("Call" | "CallSlice")))
                || value_targets.contains(&Origin::ReflectCall);
            if !reflect && let Some(direct) = static_targets {
                self.direct_sites
                    .entry(id)
                    .or_default()
                    .extend(direct.iter().map(|&target| (call.span.start, target)));
                continue;
            }
            // A returned or supplied callee can resolve after its caller's archive
            // record. Share actuals by position across such indirect calls.
            // Apply these shared supplies lazily: an opaque callable can select
            // an included body even when no References edge names that body.
            if value_targets.is_empty()
                || value_targets.iter().any(|o| !matches!(o, Origin::Body(_)))
            {
                if tuple {
                    self.indirect_arguments
                        .entry(u32::MAX)
                        .or_default()
                        .extend(proc.origins(args[0].value));
                }
                for (index, arg) in args.iter().enumerate() {
                    self.indirect_arguments
                        .entry(index as u32)
                        .or_default()
                        .extend(proc.origins(arg.value));
                }
            }
            let arity = (!reflect
                && !args
                    .iter()
                    .any(|a| a.kind == ArgumentKind::SpreadPositional)
                && !(args.len() == 1
                    && matches!(
                        ops.expressions[args[0].value.0 as usize].kind,
                        ExpressionKind::CallResult(_)
                    )))
            .then_some(call.arguments.len);
            self.sites.entry(id).or_default().push(Site {
                offset: call.span.start,
                origins: if reflect {
                    vec![Origin::Opaque]
                } else {
                    value_targets
                },
                arity,
                range: false,
            });
        }
        for &iter in &ops.iterator_sites {
            if let Some(span) = ops.expressions.get(iter.0 as usize).and_then(|e| e.span) {
                self.sites.entry(id).or_default().push(Site {
                    offset: span.start,
                    origins: proc.origins(iter),
                    arity: Some(1),
                    range: true,
                });
            }
        }
    }

    // Follow only value-supplying transfers. A cycle without a known origin
    // leaves the invocation open and therefore requires the fallback.
    fn resolve(&self, origins: &[Origin], out: &mut Set<Uuid>) -> Resolution {
        let mut pending = origins.to_vec();
        let mut seen = Set::default();
        let mut resolved = Resolution::default();
        let mut found = false;
        while let Some(origin) = pending.pop() {
            if !seen.insert(origin) {
                continue;
            }
            resolved.may_receive_yield |= matches!(origin, Origin::Formal(_, 0));
            match origin {
                Origin::Body(id) | Origin::MethodExpression(id) => {
                    out.insert(id);
                    found = true;
                }
                Origin::Opaque => resolved.opaque = true,
                Origin::NonCallable => found = true,
                Origin::ReflectCall => {
                    resolved.opaque = true;
                    resolved.reflect_call = true;
                }
                Origin::MakeFunc => {
                    resolved.opaque = true;
                }
                Origin::Cell(body, name) => {
                    resolved.opaque |= self.mutated_cells.contains(&(body, name))
                }
                Origin::Captured(body, name) => {
                    resolved.opaque |= self.mutated_cells.contains(&(body, name));
                    if let Some(values) = self.supplies.get(&origin) {
                        pending.extend(values);
                    } else if let Some(&parent) = self.parents.get(&body) {
                        pending.push(Origin::Captured(parent, name));
                    } else {
                        resolved.opaque = true;
                    }
                }
                Origin::AllArguments(_) => {
                    if let Some(actuals) = self.supplies.get(&origin) {
                        pending.extend(actuals);
                    }
                }
                Origin::IndirectArgument(index) => {
                    if let Some(actuals) = self.indirect_arguments.get(&u32::MAX) {
                        pending.extend(actuals);
                    }
                    if let Some(actuals) = self.indirect_arguments.get(&index) {
                        pending.extend(actuals);
                    }
                }
                Origin::Formal(body, position) | Origin::ContractArgument(body, position) => {
                    resolved.opaque |=
                        !self.complete_callers && matches!(origin, Origin::Formal(..));
                    if let Some(contracts) = self.implemented_contracts.get(&body) {
                        pending.extend(
                            contracts
                                .iter()
                                .map(|&id| Origin::ContractArgument(id, position)),
                        );
                    }
                    pending.extend(
                        self.contract_candidates
                            .contracts_for(body)
                            .iter()
                            .map(|&id| Origin::ContractArgument(id, position)),
                    );
                    pending.push(Origin::IndirectArgument(position));
                    if self.receiver_methods.contains(&body) {
                        // Unknown selections can be bound method values or
                        // method expressions carrying an explicit receiver.
                        if let Some(index) = position.checked_add(1) {
                            pending.push(Origin::IndirectArgument(index));
                        }
                    }
                    pending.push(Origin::AllArguments(body));
                    if let Some(actuals) = self.supplies.get(&Origin::Formal(body, position)) {
                        pending.extend(actuals);
                    } else if matches!(origin, Origin::Formal(..)) {
                        resolved.opaque = true;
                    }
                }
                Origin::Returned(_) => match self.supplies.get(&origin) {
                    Some(next) => pending.extend(next),
                    None => resolved.opaque = true,
                },
            }
        }
        resolved.opaque |= !found;
        resolved
    }

    fn expand_site(
        &self,
        site: &Site,
        out: &mut Set<Uuid>,
        groups: &mut Set<Option<u32>>,
        yields_expanded: &mut bool,
    ) -> bool {
        let resolved = self.resolve(&site.origins, out);
        // Bound Value.Call/CallSlice take one native argument and their method
        // expressions take two. Unknown values with either convention may enter
        // a body of any source arity. Storage and omitted suppliers need this
        // rule even when no source selector named Call remains visible.
        let arity = if resolved.reflect_call
            || (resolved.opaque && site.arity.is_some_and(|n| n == 1 || n == 2))
        {
            None
        } else {
            site.arity
        };
        if (resolved.may_receive_yield || resolved.opaque)
            && !*yields_expanded
            && arity.is_none_or(|n| n <= 2)
        {
            out.extend(&self.range_owners);
            *yields_expanded = true;
        }
        if !resolved.opaque || !groups.insert(arity) {
            return !resolved.opaque && !resolved.may_receive_yield && !site.range;
        }
        if let Some(n) = arity {
            out.extend(self.arities.get(&n).into_iter().flatten());
        } else {
            out.extend(self.arities.values().flatten());
        }
        out.extend(&self.flexible);
        // A MakeFunc wrapper can arrive through storage or omitted package
        // declarations in either caller mode. Its bridge has one native slice
        // parameter, independently of the wrapper's visible arity.
        out.extend(self.arities.get(&1).into_iter().flatten());
        false
    }
}

impl InvocationProvider for GoIndex {
    fn build(
        snapshot: &SnapshotNodeStore,
        archive: &CfgPdgArchiveMmap,
        graph: &mut ReachabilityIndex,
    ) -> Result<Self> {
        Self::build_index(snapshot, archive, graph)
    }

    /// Select a boundary that includes every supplier of callable arguments.
    /// Ordinary source inventories admit same-package callers outside the snapshot.
    fn with_complete_callers(mut self) -> Self {
        self.complete_callers = true;
        self
    }

    fn query(&self) -> impl ReachabilityLanguage + '_ {
        GoQuery {
            index: self,
            groups: Set::default(),
            contract_groups: Set::default(),
            yields_expanded: false,
            expanded_sites: Set::default(),
            next: Set::default(),
        }
    }

    /// Candidate bodies for a procedural invocation at its source byte offset.
    fn invocation_at(&self, caller: Uuid, offset: u32) -> Option<InvocationCandidates> {
        if let Some((_, contract)) = self
            .dispatch_sites
            .get(&caller)
            .into_iter()
            .flatten()
            .find(|(at, _)| *at == offset)
        {
            let mut targets = self.structural_implementations[contract].clone();
            targets.sort_unstable();
            targets.dedup();
            return Some(InvocationCandidates {
                targets,
                structural_dispatch: true,
                resolved_bindings: false,
            });
        }
        let mut targets: Set<Uuid> = self
            .direct_sites
            .get(&caller)
            .into_iter()
            .flatten()
            .filter_map(|&(at, target)| (at == offset).then_some(target))
            .collect();
        let mut available = !targets.is_empty();
        let mut has_binding_site = false;
        let mut resolved_bindings = true;
        let mut groups = Set::default();
        let mut yields_expanded = false;
        for site in self
            .sites
            .get(&caller)
            .into_iter()
            .flatten()
            .filter(|s| s.offset == offset)
        {
            available = true;
            has_binding_site = true;
            resolved_bindings &=
                self.expand_site(site, &mut targets, &mut groups, &mut yields_expanded);
        }
        if !available {
            return None;
        }
        let mut targets: Vec<_> = targets.into_iter().collect();
        targets.sort_unstable();
        Some(InvocationCandidates {
            resolved_bindings: has_binding_site && resolved_bindings && !targets.is_empty(),
            targets,
            structural_dispatch: false,
        })
    }
}

struct GoQuery<'index> {
    index: &'index GoIndex,
    groups: Set<Option<u32>>,
    contract_groups: Set<usize>,
    yields_expanded: bool,
    expanded_sites: Set<(&'index [Origin], Option<u32>)>,
    next: Set<Uuid>,
}

impl ReachabilityLanguage for GoQuery<'_> {
    fn can_exclude_target(&self, target: Uuid) -> bool {
        self.index.verified.contains(&target)
    }

    fn extend_candidates(&mut self, body: Uuid, pending: &mut Vec<Uuid>) -> bool {
        let index = self.index;
        if index
            .contract_candidates
            .group(body)
            .is_some_and(|group| self.contract_groups.insert(group))
        {
            pending.extend(index.contract_candidates.targets(body));
        }
        // Keep the cache across the walk so shared candidate families are
        // expanded once. The keys borrow the existing operand origins.
        for site in index.sites.get(&body).into_iter().flatten() {
            if self
                .expanded_sites
                .insert((site.origins.as_slice(), site.arity))
            {
                index.expand_site(
                    site,
                    &mut self.next,
                    &mut self.groups,
                    &mut self.yields_expanded,
                );
            }
        }
        pending.extend(self.next.drain());
        index.covered.contains(&body)
    }
}

struct Procedure<'a> {
    id: Uuid,
    ops: &'a FunctionOperands,
    decl: &'a Declarations<'a>,
    inputs: Map<ExpressionId, Vec<ExpressionId>>,
    locals: Set<u64>,
    uncertain: Set<ExpressionId>,
    partial: bool,
}

impl Procedure<'_> {
    fn name(&self, value: ExpressionId) -> Option<&str> {
        match self.ops.expressions.get(value.0 as usize)?.kind {
            ExpressionKind::Name(n) | ExpressionKind::Member(n) => self.ops.operand_name(n),
            _ => None,
        }
    }
    fn origins(&self, value: ExpressionId) -> Vec<Origin> {
        let mut out = Set::default();
        let mut pending = vec![value];
        let mut seen = Set::default();
        let file = self.decl.files[&self.id];
        while let Some(value) = pending.pop() {
            if !seen.insert(value) {
                continue;
            }
            if self.partial || self.uncertain.contains(&value) {
                out.insert(Origin::Opaque);
            }
            if let ExpressionKind::Name(name) = self.ops.expressions[value.0 as usize].kind
                && let Some(name) = self.ops.operand_name(name)
            {
                out.insert(Origin::Cell(self.id, cell_name(name, self.decl)));
            }
            if let Some(inputs) = self.inputs.get(&value) {
                pending.extend(inputs);
                continue;
            }
            let expr = &self.ops.expressions[value.0 as usize];
            if let Some(id) = expr
                .span
                .and_then(|s| self.decl.offsets.get(&(file, s.start)))
            {
                out.insert(Origin::Body(*id));
                continue;
            }
            match expr.kind {
                ExpressionKind::Formal(f) => {
                    if let Some(FormalKind::Positional(i)) =
                        self.ops.formals.get(f.0 as usize).map(|f| f.kind)
                    {
                        out.insert(Origin::Formal(self.id, i));
                        continue;
                    }
                }
                ExpressionKind::Member(member) => {
                    let member = self.ops.operand_name(member);
                    let receiver = expr
                        .inputs
                        .slice(&self.ops.inputs)
                        .and_then(|i| i.first())
                        .and_then(|r| self.name(*r));
                    if member == Some("MakeFunc")
                        && receiver.and_then(|r| self.decl.imports.get(&(file, r)))
                            == Some(&"reflect")
                    {
                        out.insert(Origin::MakeFunc);
                    }
                    if matches!(member, Some("Call" | "CallSlice")) {
                        out.insert(Origin::ReflectCall);
                    }
                    if let Some(methods) = receiver
                        .zip(member)
                        .and_then(|key| self.decl.methods.get(&key))
                    {
                        let bound = expr
                            .inputs
                            .slice(&self.ops.inputs)
                            .and_then(|i| i.first())
                            .is_some_and(|r| {
                                self.inputs.contains_key(r)
                                    || self.name(*r).is_some_and(|n| {
                                        self.locals.contains(&cell_name(n, self.decl))
                                    })
                            });
                        if bound {
                            out.extend(methods.iter().copied().map(Origin::Body));
                            // A value binding can have a field with the same name;
                            // spelling alone cannot establish its receiver type.
                            out.insert(Origin::Opaque);
                        } else {
                            out.extend(methods.iter().copied().map(Origin::MethodExpression));
                        }
                    }
                }
                ExpressionKind::Name(name) => {
                    if let Some(name) = self.ops.operand_name(name) {
                        if self.locals.contains(&cell_name(name, self.decl)) {
                            out.insert(Origin::Opaque);
                            continue;
                        }
                        if let Some(&parent) = self.decl.parents.get(&self.id) {
                            out.insert(Origin::Captured(parent, cell_name(name, self.decl)));
                            continue;
                        }
                    }
                    if self.ops.operand_name(name) == Some("MakeFunc")
                        && self.decl.dot_reflect.contains(file)
                    {
                        out.insert(Origin::MakeFunc);
                    }
                    if let Some(name) = self.ops.operand_name(name)
                        && let Some(ids) =
                            self.decl.references.get(&(self.id, name)).or_else(|| {
                                Path::new(file)
                                    .parent()
                                    .and_then(|p| self.decl.package_names.get(&(p, name)))
                            })
                    {
                        out.extend(ids.iter().copied().map(Origin::Body));
                        continue;
                    }
                }
                ExpressionKind::Literal => {
                    // A literal (in particular nil or a local's zero value) is
                    // not a source callable. Mutation uncertainty was retained
                    // separately above; a scalar return can coexist with a
                    // callable return without making their union opaque.
                    out.insert(Origin::NonCallable);
                    continue;
                }
                ExpressionKind::CallResult(site) => {
                    if let Some(call) = self.ops.calls.get(site.0 as usize)
                        && matches!(
                            self.ops.expressions[call.callee.0 as usize].kind,
                            ExpressionKind::Name(_)
                        )
                        && !self.inputs.contains_key(&call.callee)
                        && !self.decl.parents.contains_key(&self.id)
                        && let Some(name) = self.name(call.callee)
                        && !self.locals.contains(&cell_name(name, self.decl))
                        && let Some(ids) = self.decl.direct.get(&(self.id, name))
                    {
                        out.extend(ids.iter().copied().map(Origin::Returned));
                        continue;
                    }
                }
                _ => {}
            }
            out.insert(Origin::Opaque);
        }
        out.into_iter().collect()
    }
}

#[cfg(test)]
#[path = "tests/go_reachability_tests.rs"]
mod tests;
