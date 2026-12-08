//! Candidate invocations over one Go source snapshot and its procedural archive.
//! Operand transfers select targets only when the receiving value is invoked.
//! Build this index on demand. Arity groups stay shared throughout a traversal.
use crate::cfg_pdg_archive::{CfgPdgArchiveMmap, CfgPdgRecord};
use crate::local_value_flow::LocalValueFlow;
use crate::operands::*;
use rgctl_error::{Error, Result};
use rgctl_graph::{
    SnapshotNodeStore,
    schema::{EdgeType, NodeType},
};
use rustc_hash::{FxHashMap as Map, FxHashSet as Set};
use std::path::Path;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
enum Origin {
    Body(Uuid),
    Formal(Uuid, u32),
    // Look up supplies through an interface without assuming it has a caller.
    ContractArgument(Uuid, u32),
    Returned(Uuid),
    IndirectArgument(u32),
    ReflectCall,
    MakeFunc,
    MethodExpression(Uuid),
    Opaque,
}

#[derive(Default)]
struct Resolution {
    opaque: bool,
    may_receive_yield: bool,
    reflect_call: bool,
    make_func: bool,
}

#[derive(Debug)]
struct Site {
    offset: u32,
    origins: Vec<Origin>,
    arity: Option<u32>,
    range: bool,
}

/// Positive evidence in the combined projection. Go-wide certification of S1–S5
/// is still open. Exclusion requires complete coverage for the selected roots.
#[derive(Debug, PartialEq, Eq)]
pub enum GoReachabilityResult {
    /// A candidate invocation path exists.
    Candidate,
    /// Every visited body satisfies the simple, fully inventoried invocation rule.
    Excluded,
    /// Missing endpoint or incomplete procedural coverage.
    Unknown,
}

/// Query-local projection. Building it decodes one Go record at a time.
/// It never stores the cross product of invocation sites and compatible bodies.
#[derive(Default)]
pub struct GoReachability {
    bodies: Set<Uuid>,
    verified: Set<Uuid>,
    complete_callers: bool,
    covered: Set<Uuid>,
    steps: Map<Uuid, Vec<Uuid>>,
    implemented_contracts: Map<Uuid, Vec<Uuid>>,
    supplies: Map<Origin, Set<Origin>>,
    indirect_arguments: Map<u32, Set<Origin>>,
    function_values: Set<Uuid>,
    sites: Map<Uuid, Vec<Site>>,
    arities: Map<u32, Vec<Uuid>>,
    flexible: Vec<Uuid>,
    adapters: Vec<Origin>,
    // Second arguments of indirect calls, indexed by their potential callee.
    adapter_actuals: Map<Origin, Set<Origin>>,
    opaque_ranges: Vec<Uuid>,
}

#[derive(Default)]
struct Declarations<'a> {
    names: Map<Uuid, &'a str>,
    files: Map<Uuid, &'a str>,
    package_names: Map<(&'a Path, &'a str), Vec<Uuid>>,
    offsets: Map<(&'a str, u32), Uuid>,
    imports: Map<(&'a str, &'a str), &'a str>,
    dot_reflect: Set<&'a str>,
    package_variables: Set<&'a str>,
    methods: Map<(&'a str, &'a str), Vec<Uuid>>,
    initializers: Set<Uuid>,
    references: Map<(Uuid, &'a str), Vec<Uuid>>,
    direct: Map<(Uuid, &'a str), Vec<Uuid>>,
}

impl GoReachability {
    /// Open the current discover artifacts. A missing or stale procedural
    /// archive leaves combined reachability unavailable until it is rebuilt.
    pub fn open(repo: &Path) -> Result<Option<Self>> {
        let base = SnapshotNodeStore::open_from_repo(repo)?;
        let Some(archive) = CfgPdgArchiveMmap::open_if_exists(repo)? else {
            return Ok(None);
        };
        if archive.graph_digest() != Some(base.content_digest()?) {
            return Ok(None);
        }
        Self::from_snapshot(&base, &archive).map(Some)
    }

    /// Bind an archive to its exact base snapshot. An unavailable or stale
    /// archive cannot answer combined reachability questions.
    pub fn from_snapshot(base: &SnapshotNodeStore, archive: &CfgPdgArchiveMmap) -> Result<Self> {
        if archive.graph_digest() != Some(base.content_digest()?) {
            return Err(Error::GraphError(
                "Go reachability requires CFG/PDG for this graph revision".into(),
            ));
        }
        let col = base.columnar().ok_or_else(|| {
            Error::GraphError("Go reachability requires a columnar snapshot".into())
        })?;
        let mut result = Self::default();
        let mut decl = Declarations::default();
        for row in 0..col.node_count() {
            let kind = col.node_type_at(row)?;
            if kind == NodeType::CallableSet {
                return Err(Error::GraphError(
                    "legacy Go callable sets require fresh discovery".into(),
                ));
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
            let id = col.node_id_at(row)?;
            result.bodies.insert(id);
            if kind == NodeType::Variable {
                decl.package_variables.insert(name);
            }
            if kind == NodeType::Variable && archive.contains(id) {
                decl.initializers.insert(id);
                decl.names.insert(id, name);
                decl.files.insert(id, file);
            }
            if kind == NodeType::Function {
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
                    && let Some(start) = col.materialize_node_hot_at(row)?.start_byte
                {
                    decl.offsets.insert((file, start), id);
                }
            }
        }
        base.for_each_edge(|src, dst, ty| {
            if result.bodies.contains(&src) && result.bodies.contains(&dst) {
                match ty {
                    EdgeType::Calls => {
                        result.steps.entry(src).or_default().push(dst);
                        if let Some(&name) = decl.names.get(&dst)
                            && !decl.initializers.contains(&dst)
                        {
                            decl.direct.entry((src, name)).or_default().push(dst);
                        }
                    }
                    EdgeType::References => {
                        if let Some(&name) = decl.names.get(&dst)
                            && !decl.initializers.contains(&dst)
                        {
                            result.function_values.insert(dst);
                            decl.references.entry((src, name)).or_default().push(dst);
                        }
                    }
                    EdgeType::Overrides => {
                        result.steps.entry(dst).or_default().push(src);
                        result
                            .implemented_contracts
                            .entry(src)
                            .or_default()
                            .push(dst);
                    }
                    _ => {}
                }
            }
            Ok(())
        })?;
        let mut free_functions = Set::default();
        let mut simple = Map::default();
        for (&id, &file) in &decl.files {
            let Some(row) = col.find_node_index(id) else {
                continue;
            };
            let hash = col.node_code_hash_str(row)?;
            let span = col.node_byte_span(id)?.0;
            if let Some(record) = archive.load_record(id)?
                && record.function_id == id
                && record.file_path.as_deref() == Some(file)
                && record.function_name == decl.names[&id]
                && hash == Some(record.code_hash.as_str())
                && span.is_some()
                && span == record.cfg.operands.span.map(|s| (s.start, s.end))
                && record.cfg.operands.status == OperandStatus::Captured
                && record.cfg.operands.language == OperandLanguage::Go
            {
                if !decl.initializers.contains(&id) {
                    result.verified.insert(id);
                }
                let ops = &record.cfg.operands;
                if ops.go_package_function {
                    free_functions.insert(id);
                }
                if ops
                    .go_simple_calls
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
                result.add_record(id, &record, &decl);
            } else if decl.names[&id] != "init" && !decl.initializers.contains(&id) {
                // Missing declaration arity may fit any unknown invocation.
                result.flexible.push(id);
            }
        }
        let mut supplied_make_func = false;
        for value in result
            .supplies
            .values()
            .flatten()
            .chain(result.indirect_arguments.values().flatten())
        {
            supplied_make_func |= *value == Origin::MakeFunc;
            if let Origin::Body(id) = value {
                result.function_values.insert(*id);
            }
        }
        for (callee, actuals) in std::mem::take(&mut result.adapter_actuals) {
            if supplied_make_func && result.resolve(&[callee], &mut Set::default()).make_func {
                result.adapters.extend(actuals);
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
        // first (yield) argument. Unknown iterators share one continuation list.
        let mut yields = Vec::new();
        for (&owner, sites) in &result.sites {
            for site in sites.iter().filter(|s| s.range) {
                let mut iterators = Set::default();
                if result.resolve(&site.origins, &mut iterators).opaque {
                    result.opaque_ranges.push(owner);
                }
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
        if decl.names[&id] != "init" && !decl.initializers.contains(&id) {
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
        let mut inputs: Map<ExpressionId, Vec<ExpressionId>> = Map::default();
        for transfer in
            LocalValueFlow::build(&record.cfg, &record.pdg, Default::default()).transfers
        {
            inputs.entry(transfer.to).or_default().push(transfer.from);
        }
        let proc = Procedure {
            id,
            ops,
            decl,
            inputs,
            address_taken: ops.go_address_taken.iter().copied().collect(),
        };
        for ret in &ops.returns {
            // A bare Go return reads its named result slots. Their final values
            // may differ from operands on other, explicit return paths.
            if ret.values.len == 0 || ops.go_deferred_results {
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
        for call in &ops.calls {
            let args = call.arguments.slice(&ops.arguments).unwrap_or_default();
            let name = proc.name(call.callee);
            let static_targets = name
                .filter(|_| !proc.inputs.contains_key(&call.callee))
                .and_then(|n| decl.direct.get(&(id, n)));
            // A local function value can supply arguments to the same formal
            // as a direct call. Keep both incoming value flows.
            let value_targets = if static_targets.is_none() {
                proc.origins(call.callee)
            } else {
                Vec::new()
            };
            let targets = static_targets.into_iter().flatten().copied().chain(
                value_targets.iter().filter_map(|origin| match origin {
                    Origin::Body(target) => Some(*target),
                    _ => None,
                }),
            );
            for target in targets {
                for (index, arg) in args.iter().enumerate() {
                    self.supplies
                        .entry(Origin::Formal(target, index as u32))
                        .or_default()
                        .extend(proc.origins(arg.value));
                }
            }
            for origin in &value_targets {
                if let Origin::MethodExpression(target) = origin {
                    for (index, arg) in args.iter().skip(1).enumerate() {
                        self.supplies
                            .entry(Origin::Formal(*target, index as u32))
                            .or_default()
                            .extend(proc.origins(arg.value));
                    }
                }
            }
            let member = matches!(
                ops.expressions[call.callee.0 as usize].kind,
                ExpressionKind::Member(_)
            );
            let package = call
                .receiver
                .filter(|_| !proc.local_receiver(call))
                .and_then(|r| {
                    proc.name(r)
                        .and_then(|alias| decl.imports.get(&(decl.files[&id], alias)).copied())
                });
            let dot_reflect = call.receiver.is_none()
                && decl.dot_reflect.contains(decl.files[&id])
                && !proc.inputs.contains_key(&call.callee);
            if ((package == Some("reflect") || dot_reflect) && name == Some("MakeFunc")
                || value_targets.contains(&Origin::MakeFunc))
                && let Some(arg) = args.get(1)
            {
                self.adapters.extend(proc.origins(arg.value));
            } else if let Some(arg) = args.get(1) {
                for &origin in &value_targets {
                    if matches!(origin, Origin::Formal(..) | Origin::Returned(_)) {
                        self.adapter_actuals
                            .entry(origin)
                            .or_default()
                            .extend(proc.origins(arg.value));
                    }
                }
            }
            let reflect = (member && matches!(name, Some("Call" | "CallSlice")))
                || value_targets.contains(&Origin::ReflectCall);
            let package_variable =
                package.is_some() && name.is_some_and(|n| decl.package_variables.contains(n));
            if !reflect && !package_variable && static_targets.is_some() {
                continue;
            }
            // A returned or supplied callee can resolve after its caller's archive
            // record. Share actuals by position across such indirect calls.
            // Only procedures observed as function values consult these supplies.
            if value_targets.is_empty()
                || value_targets.iter().any(|o| !matches!(o, Origin::Body(_)))
            {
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
        for &iter in &ops.go_ranges {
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
                Origin::ReflectCall => {
                    resolved.opaque = true;
                    resolved.reflect_call = true;
                }
                Origin::MakeFunc => {
                    resolved.opaque = true;
                    resolved.make_func = true;
                }
                Origin::IndirectArgument(index) => {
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
                    if self.function_values.contains(&body) {
                        pending.push(Origin::IndirectArgument(position));
                    }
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
    ) {
        let resolved = self.resolve(&site.origins, out);
        let arity = if resolved.reflect_call {
            None
        } else {
            site.arity
        };
        if resolved.may_receive_yield && !*yields_expanded && arity.is_none_or(|n| n <= 2) {
            out.extend(&self.opaque_ranges);
            *yields_expanded = true;
        }
        if !resolved.opaque || !groups.insert(arity) {
            return;
        }
        if let Some(n) = arity {
            out.extend(self.arities.get(&n).into_iter().flatten());
        } else {
            out.extend(self.arities.values().flatten());
        }
        out.extend(&self.flexible);
        if !self.adapters.is_empty() && self.resolve(&self.adapters, out).opaque {
            out.extend(self.arities.get(&1).into_iter().flatten());
        }
    }

    /// Select a boundary that includes every supplier of callable arguments.
    /// Ordinary source inventories admit same-package callers outside the snapshot.
    pub fn with_complete_callers(mut self) -> Self {
        self.complete_callers = true;
        self
    }

    /// Candidate bodies for a procedural invocation at its source byte offset.
    pub fn invocation_candidates(&self, caller: Uuid, offset: u32) -> Vec<Uuid> {
        let mut targets = Set::default();
        for site in self
            .sites
            .get(&caller)
            .into_iter()
            .flatten()
            .filter(|s| s.offset == offset)
        {
            self.expand_site(site, &mut targets, &mut Set::default(), &mut false);
        }
        let mut targets: Vec<_> = targets.into_iter().collect();
        targets.sort_unstable();
        targets
    }

    /// Traverse actual calls, contract implementations and possible invocations.
    pub fn assess(&self, roots: &[Uuid], target: Uuid) -> GoReachabilityResult {
        if !self.bodies.contains(&target) {
            return GoReachabilityResult::Unknown;
        }
        let mut complete = !roots.is_empty() && self.verified.contains(&target);
        let mut pending = roots.to_vec();
        let mut visited = Set::default();
        let mut groups = Set::default();
        let mut yields_expanded = false;
        // Repeated invocations with identical value sources and arity make the
        // same contribution to the transitive candidate set.
        let mut expanded_sites = Set::default();
        while let Some(id) = pending.pop() {
            if id == target {
                return GoReachabilityResult::Candidate;
            }
            if !visited.insert(id) {
                continue;
            }
            complete &= self.covered.contains(&id);
            pending.extend(self.steps.get(&id).into_iter().flatten());
            let mut next = Set::default();
            for site in self.sites.get(&id).into_iter().flatten() {
                if expanded_sites.insert((site.origins.as_slice(), site.arity)) {
                    self.expand_site(site, &mut next, &mut groups, &mut yields_expanded);
                }
            }
            pending.extend(next);
        }
        if complete {
            GoReachabilityResult::Excluded
        } else {
            GoReachabilityResult::Unknown
        }
    }
}

struct Procedure<'a> {
    id: Uuid,
    ops: &'a FunctionOperands,
    decl: &'a Declarations<'a>,
    inputs: Map<ExpressionId, Vec<ExpressionId>>,
    address_taken: Set<OperandNameId>,
}

impl Procedure<'_> {
    fn name(&self, value: ExpressionId) -> Option<&str> {
        match self.ops.expressions.get(value.0 as usize)?.kind {
            ExpressionKind::Name(n) | ExpressionKind::Member(n) => self.ops.operand_name(n),
            _ => None,
        }
    }
    fn local_receiver(&self, call: &CallSiteFact) -> bool {
        call.receiver.is_some_and(|r| {
            self.inputs.contains_key(&r)
                || self.name(r).is_none()
                || self
                    .ops
                    .formals
                    .iter()
                    .any(|f| self.ops.operand_name(f.name) == self.name(r))
        })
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
            if let ExpressionKind::Name(name) = self.ops.expressions[value.0 as usize].kind
                && self.address_taken.contains(&name)
            {
                out.insert(Origin::Opaque);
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
                        out.extend(methods.iter().copied().map(Origin::MethodExpression));
                    }
                }
                ExpressionKind::Name(name) => {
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
                ExpressionKind::CallResult(site) => {
                    if let Some(call) = self.ops.calls.get(site.0 as usize)
                        && let Some(name) = self.name(call.callee)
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
mod tests {
    use super::*;

    #[test]
    fn interface_supplies_follow_the_parameter_position_across_contracts() {
        let [method, first, second, unused, direct, inherited, wrong_slot] =
            [1, 2, 3, 4, 5, 6, 7].map(Uuid::from_u128);
        let mut index = GoReachability::default().with_complete_callers();
        index
            .implemented_contracts
            .insert(method, vec![first, unused]);
        index.implemented_contracts.insert(first, vec![second]);
        for (body, slot, callback) in [
            (method, 1, direct),
            (second, 1, inherited),
            (second, 0, wrong_slot),
        ] {
            index.supplies.insert(
                Origin::Formal(body, slot),
                [Origin::Body(callback)].into_iter().collect(),
            );
        }

        let mut targets = Set::default();
        let opaque = index
            .resolve(&[Origin::Formal(method, 1)], &mut targets)
            .opaque;
        assert!(!opaque, "an unused contract introduces no unknown argument");
        assert_eq!(targets, [direct, inherited].into_iter().collect());

        index
            .supplies
            .get_mut(&Origin::Formal(second, 1))
            .unwrap()
            .insert(Origin::Opaque);
        assert!(
            index
                .resolve(&[Origin::Formal(method, 1)], &mut targets)
                .opaque
        );
    }
}
