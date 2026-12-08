//! Declaration-identity hierarchy lookup and authoritative override construction.
//!
//! This index accepts typed facts as files stream into extraction. It never
//! materializes a backend or resolves a type through a bare-name guess.
use crate::schema::Node;
use rgctl_plugin_api::{DispatchPolicy, DispatchTypeKind, HeritageKind, OverrideCapability};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use uuid::Uuid;

#[path = "go_structural.rs"]
mod go_structural;
pub use go_structural::GoMethodSets;

const MAX_HIERARCHY_DEPTH: usize = 2048;

/// Restriction supplied by the source declaration, such as a Rust trait impl.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverrideConstraint {
    /// Any legal ancestor contract may be implemented.
    Any,
    /// Only this source trait/interface can own the overridden declaration.
    Only(Uuid),
    /// This declaration cannot participate in override relationships.
    None,
}

/// Source method facts kept independent from callable node identity.
#[derive(Debug, Clone)]
pub struct OverrideMethod {
    /// Stable source callable identity.
    pub id: Uuid,
    /// Exact declaring type identity.
    pub owner: Uuid,
    /// Lookup name without any overload discriminator.
    pub name: Box<str>,
    /// Language-normalized override contract identity.
    pub identity: Option<Box<str>>,
    /// Source legality of class/interface override participation.
    pub capability: OverrideCapability,
    /// Exact trait owner restriction, when present.
    pub constraint: OverrideConstraint,
    /// Several source overload declarations may describe one implementation.
    pub signature_family: bool,
    /// True for a bodiless source declaration.
    pub declaration: bool,
}

#[derive(Debug, Clone)]
struct TypeFacts {
    kind: DispatchTypeKind,
    policy: DispatchPolicy,
    bases: Vec<(Uuid, HeritageKind)>,
    methods: HashMap<Box<str>, Vec<Uuid>>,
    chain: Vec<Uuid>,
}
impl TypeFacts {
    fn new(kind: DispatchTypeKind, policy: DispatchPolicy) -> Self {
        Self {
            kind,
            policy,
            bases: Vec::new(),
            methods: HashMap::default(),
            chain: Vec::new(),
        }
    }
}

/// Indexed hierarchy shared by extraction and compatibility analysis adapters.
#[derive(Debug, Clone, Default)]
pub struct OverrideResolver {
    types: HashMap<Uuid, TypeFacts>,
    methods: HashMap<Uuid, OverrideMethod>,
    // One Go method declaration can belong to several build-alternative receiver types.
    go_alternative_owners: Vec<(Uuid, Uuid)>,
    go_alias_contracts: HashMap<Uuid, Box<str>>,
    go_empty_embeddings: HashMap<Uuid, usize>,
    go_conditional_types: HashSet<Uuid>,
    go_build_aliases: HashMap<Box<str>, Vec<Box<str>>>,
    go_conditional_methods: HashMap<Uuid, usize>,
    go_conditions: HashMap<Box<str>, usize>,
    invalid: HashSet<Uuid>,
    prepared: bool,
}

impl OverrideResolver {
    /// Language policy selected for an exact source type.
    pub fn policy(&self, owner: Uuid) -> Option<DispatchPolicy> {
        self.types.get(&owner).map(|facts| facts.policy)
    }

    /// Register a source type; repeating registration retains its accumulated facts.
    pub fn add_type(&mut self, id: Uuid, kind: DispatchTypeKind, policy: DispatchPolicy) {
        let entry = self
            .types
            .entry(id)
            .or_insert_with(|| TypeFacts::new(kind, policy));
        entry.kind = kind;
        entry.policy = policy;
        self.prepared = false;
    }

    /// Preserve one actual direct relationship in source declaration order.
    pub fn add_base(&mut self, child: Uuid, parent: Uuid, kind: HeritageKind) {
        self.types
            .entry(parent)
            .or_insert_with(|| TypeFacts::new(DispatchTypeKind::Class, DispatchPolicy::default()));
        let entry = self
            .types
            .entry(child)
            .or_insert_with(|| TypeFacts::new(DispatchTypeKind::Class, DispatchPolicy::default()));
        if !entry.bases.contains(&(parent, kind)) {
            entry.bases.push((parent, kind));
            self.prepared = false;
        }
    }

    /// Index a callable on its exact source type, never a simple-name family.
    pub fn add_method(&mut self, method: OverrideMethod) {
        self.types
            .entry(method.owner)
            .or_insert_with(|| TypeFacts::new(DispatchTypeKind::Class, DispatchPolicy::default()));
        self.methods.insert(method.id, method);
        self.prepared = false;
    }

    /// Additional structural signature when the declaring package resolves a Go alias.
    pub fn add_go_alias_contract(&mut self, id: Uuid, identity: Box<str>) {
        self.go_alias_contracts.insert(id, identity);
    }

    /// Number of named interface embeddings to resolve before treating this basic interface as universal.
    pub fn add_go_empty_interface(&mut self, id: Uuid, embeddings: usize) {
        self.go_empty_embeddings.insert(id, embeddings);
    }

    /// This source declaration is one of several build alternatives for a package type.
    pub fn add_go_conditional_type(&mut self, id: Uuid) {
        self.go_conditional_types.insert(id);
    }

    /// Alternative underlying types for a package alias in a source union.
    pub fn add_go_build_alias(&mut self, alias: Box<str>, options: Vec<Box<str>>) {
        self.go_build_aliases.insert(alias, options);
    }

    /// Intern source conditions once across declarations in the same build.
    pub fn add_go_conditional_method(&mut self, method: Uuid, condition: &str) {
        let condition_id = self
            .go_conditions
            .get(condition)
            .copied()
            .unwrap_or_else(|| {
                let id = self.go_conditions.len();
                self.go_conditions.insert(condition.into(), id);
                id
            });
        self.go_conditional_methods.insert(method, condition_id);
    }

    /// Attach an existing source method to another declaration of its Go receiver.
    pub fn add_go_alternative_owner(&mut self, owner: Uuid, method: Uuid) {
        self.go_alternative_owners.push((owner, method));
        self.prepared = false;
    }

    /// Compute bounded iterative linearizations once after hierarchy construction.
    /// Cycles, inconsistent C3 merges and excessive depth remain unresolved.
    pub fn prepare(&mut self) {
        if self.prepared {
            return;
        }
        self.invalid.clear();
        for facts in self.types.values_mut() {
            facts.chain.clear();
            facts.methods.clear();
        }
        // Finalize callable families once per preparation. Paired prototypes
        // cannot hide their implementation; unrelated overloads remain present.
        for method in self.methods.values() {
            if let Some(owner) = self.types.get_mut(&method.owner) {
                owner
                    .methods
                    .entry(method.name.clone())
                    .or_default()
                    .push(method.id);
            }
        }
        for &(owner, id) in &self.go_alternative_owners {
            if let Some(facts) = self.types.get_mut(&owner)
                && let Some(method) = self.methods.get(&id)
            {
                facts
                    .methods
                    .entry(method.name.clone())
                    .or_default()
                    .push(id);
            }
        }
        for facts in self.types.values_mut() {
            for family in facts.methods.values_mut() {
                if family.len() <= 1 {
                    continue;
                }
                let has_decl = family
                    .iter()
                    .any(|id| self.methods.get(id).is_some_and(|m| m.declaration));
                if has_decl {
                    let implemented: HashSet<_> = family
                        .iter()
                        .filter_map(|id| self.methods.get(id))
                        .filter(|method| !method.declaration)
                        .map(|method| method.identity.as_deref())
                        .collect();
                    family.retain(|id| {
                        self.methods.get(id).is_some_and(|method| {
                            !method.declaration
                                || !implemented.contains(&method.identity.as_deref())
                        })
                    });
                }
                family.sort_unstable();
            }
        }
        let mut ids: Vec<_> = self.types.keys().copied().collect();
        ids.sort_unstable();
        let mut states: HashMap<Uuid, u8> = HashMap::default();
        for root in ids {
            if states.get(&root) == Some(&2) {
                continue;
            }
            let mut stack = vec![(root, 0usize)];
            states.insert(root, 1);
            while let Some((id, next)) = stack.last_mut() {
                let current = *id;
                let next_base = self
                    .types
                    .get(&current)
                    .and_then(|facts| facts.bases.get(*next))
                    .map(|&(base, _)| base);
                if let Some(base) = next_base {
                    *next += 1;
                    match states.get(&base).copied().unwrap_or(0) {
                        2 => {}
                        1 => {
                            if let Some(start) = stack.iter().position(|(id, _)| *id == base) {
                                self.invalid
                                    .extend(stack[start..].iter().map(|(id, _)| *id));
                            }
                        }
                        _ if stack.len() >= MAX_HIERARCHY_DEPTH => {
                            self.invalid.insert(current);
                        }
                        _ => {
                            states.insert(base, 1);
                            stack.push((base, 0));
                        }
                    }
                } else {
                    stack.pop();
                    let chain = self.linearize(current);
                    if let Some(facts) = self.types.get_mut(&current) {
                        facts.chain = chain;
                    }
                    states.insert(current, 2);
                }
            }
        }
        self.prepared = true;
    }

    fn ordered_bases(&self, id: Uuid) -> Vec<Uuid> {
        let Some(facts) = self.types.get(&id) else {
            return Vec::new();
        };
        match facts.policy {
            DispatchPolicy::PythonC3
            | DispatchPolicy::CppLeftmost
            | DispatchPolicy::GoPromotion => facts.bases.iter().map(|(id, _)| *id).collect(),
            DispatchPolicy::RubyModules | DispatchPolicy::RightmostMixins => {
                let mut mixins = Vec::new();
                let mut others = Vec::new();
                for &(base, kind) in &facts.bases {
                    if kind == HeritageKind::Mixin
                        || (facts.policy == DispatchPolicy::RubyModules
                            && kind == HeritageKind::Interface)
                    {
                        mixins.push(base);
                    } else {
                        others.push(base);
                    }
                }
                mixins.reverse();
                mixins.extend(others);
                mixins
            }
            _ => {
                let mut class = Vec::new();
                let mut interfaces = Vec::new();
                for &(base, kind) in &facts.bases {
                    if kind == HeritageKind::Interface
                        || self
                            .types
                            .get(&base)
                            .is_some_and(|facts| facts.kind == DispatchTypeKind::Interface)
                    {
                        interfaces.push(base);
                    } else {
                        class.push(base);
                    }
                }
                class.extend(interfaces);
                class
            }
        }
    }

    fn linearize(&mut self, id: Uuid) -> Vec<Uuid> {
        if self.invalid.contains(&id) {
            return vec![id];
        }
        if self.types.get(&id).is_none_or(|f| f.bases.is_empty()) {
            return vec![id];
        }
        let bases = self.ordered_bases(id);
        if bases.iter().any(|base| self.invalid.contains(base)) {
            self.invalid.insert(id);
            return vec![id];
        }
        let policy = self
            .types
            .get(&id)
            .map(|facts| facts.policy)
            .unwrap_or_default();
        let mut result = vec![id];
        if policy == DispatchPolicy::PythonC3 {
            let mut sequences: Vec<_> = bases
                .iter()
                .filter_map(|base| self.types.get(base).map(|facts| facts.chain.clone()))
                .collect();
            sequences.push(bases);
            let Some(merged) = c3_merge(&sequences) else {
                self.invalid.insert(id);
                return result;
            };
            result.extend(merged);
        } else if policy == DispatchPolicy::GoPromotion {
            let mut seen = HashSet::from_iter([id]);
            let mut frontier = bases;
            for _ in 0..MAX_HIERARCHY_DEPTH {
                if frontier.is_empty() {
                    break;
                }
                let mut next = Vec::new();
                for base in frontier {
                    if seen.insert(base) {
                        result.push(base);
                        if let Some(facts) = self.types.get(&base) {
                            next.extend(facts.bases.iter().map(|(base, _)| *base));
                        }
                    }
                }
                frontier = next;
            }
        } else {
            let mut seen = HashSet::from_iter([id]);
            for base in bases {
                if let Some(facts) = self.types.get(&base) {
                    for ancestor in &facts.chain {
                        if seen.insert(*ancestor) {
                            result.push(*ancestor);
                        }
                    }
                }
            }
        }
        result
    }

    /// The prepared source-order linearization, including its own type.
    pub fn chain(&self, owner: Uuid) -> &[Uuid] {
        self.types
            .get(&owner)
            .map(|facts| facts.chain.as_slice())
            .unwrap_or(&[])
    }

    /// Exact source facts for a previously indexed callable.
    pub fn method(&self, id: Uuid) -> Option<&OverrideMethod> {
        self.methods.get(&id)
    }

    /// Methods written directly on this exact owner.
    pub fn direct_methods(&self, owner: Uuid, name: &str) -> &[Uuid] {
        self.types
            .get(&owner)
            .and_then(|facts| facts.methods.get(name))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Visible source family; ambiguous Go promotion paths remain distinct.
    pub fn visible_methods(&self, owner: Uuid, name: &str, skip_self: bool) -> Vec<Uuid> {
        let Some(facts) = self.types.get(&owner) else {
            return Vec::new();
        };
        if self.invalid.contains(&owner) || !self.prepared {
            return Vec::new();
        }
        if facts.policy != DispatchPolicy::GoPromotion {
            for ancestor in self.chain(owner).iter().skip(usize::from(skip_self)) {
                let methods = self.direct_methods(*ancestor, name);
                if !methods.is_empty() {
                    return methods.to_vec();
                }
            }
            return Vec::new();
        }
        let mut frontier = HashMap::from_iter([(owner, 1u8)]);
        let mut depth_seen: HashMap<Uuid, usize> = HashMap::default();
        for depth in 0..MAX_HIERARCHY_DEPTH {
            if frontier.is_empty() {
                break;
            }
            let mut found = Vec::new();
            let mut next: HashMap<Uuid, u8> = HashMap::default();
            let mut layer: Vec<_> = frontier.into_iter().collect();
            layer.sort_unstable();
            for (id, count) in layer {
                if depth_seen
                    .get(&id)
                    .is_some_and(|previous| *previous < depth)
                {
                    continue;
                }
                depth_seen.insert(id, depth);
                if !(skip_self && depth == 0) {
                    for _ in 0..count {
                        found.extend_from_slice(self.direct_methods(id, name));
                    }
                }
                if let Some(facts) = self.types.get(&id) {
                    for (base, _) in &facts.bases {
                        let paths = next.entry(*base).or_default();
                        *paths = paths.saturating_add(count).min(2);
                    }
                }
            }
            if !found.is_empty() {
                return found;
            }
            frontier = next;
        }
        Vec::new()
    }

    /// Resolve only a unique visible declaration; never expand interface implementations.
    pub fn resolve_method(&self, owner: Uuid, name: &str, skip_self: bool) -> Option<Uuid> {
        let methods = self.visible_methods(owner, name, skip_self);
        match methods.as_slice() {
            [id] => Some(*id),
            _ => None,
        }
    }

    fn matching(&self, child: &OverrideMethod, owner: Uuid, own_len: usize) -> Vec<Uuid> {
        let family = self.direct_methods(owner, &child.name);
        family
            .iter()
            .copied()
            .filter(|id| {
                self.methods.get(id).is_some_and(|parent| {
                    parent.identity == child.identity
                        && (child.identity.is_some()
                            || (family.len() == 1 && own_len == 1)
                            || (child.signature_family && parent.signature_family))
                })
            })
            .collect()
    }

    /// Deterministic nearest override/implementation edges, with diamond deduplication.
    pub fn override_pairs(&self) -> Vec<(Uuid, Uuid)> {
        if !self.prepared {
            return Vec::new();
        }
        let mut out = Vec::new();
        for child in self.methods.values() {
            if self.invalid.contains(&child.owner)
                || child.constraint == OverrideConstraint::None
                || (!child.capability.class && !child.capability.interface)
            {
                continue;
            }
            let Some(owner) = self.types.get(&child.owner) else {
                continue;
            };
            if owner.bases.is_empty() {
                continue;
            }
            let preferred = self.direct_methods(child.owner, &child.name);
            if !preferred.contains(&child.id) {
                continue;
            }
            let own_len = preferred.len();
            let mut stack: Vec<_> = owner
                .bases
                .iter()
                .map(|&(id, kind)| (id, kind, 0usize))
                .collect();
            let mut seen = HashSet::default();
            let mut candidates = Vec::new();
            while let Some((ancestor, kind, depth)) = stack.pop() {
                if depth >= MAX_HIERARCHY_DEPTH || !seen.insert((ancestor, kind as u8)) {
                    continue;
                }
                if owner.policy == DispatchPolicy::GoPromotion && kind == HeritageKind::Embedding {
                    continue;
                }
                let matches = self.matching(child, ancestor, own_len);
                if !matches.is_empty() {
                    let valid_family = matches.len() == 1
                        || (child.signature_family
                            && matches.iter().all(|id| {
                                self.methods
                                    .get(id)
                                    .is_some_and(|method| method.signature_family)
                            }));
                    if valid_family
                        && (child.constraint == OverrideConstraint::Any
                            || child.constraint == OverrideConstraint::Only(ancestor))
                    {
                        let interface = kind == HeritageKind::Interface
                            || self
                                .types
                                .get(&ancestor)
                                .is_some_and(|facts| facts.kind == DispatchTypeKind::Interface);
                        for parent in matches {
                            if self
                                .methods
                                .get(&parent)
                                .is_some_and(|method| method.capability.inheritable)
                                && if interface {
                                    child.capability.interface
                                } else {
                                    child.capability.class
                                }
                            {
                                candidates.push((parent, ancestor, interface));
                            }
                        }
                    }
                    continue; // matching private/static/hiding contracts are barriers, never jump behind them
                }
                if let Some(facts) = self.types.get(&ancestor) {
                    for &(base, base_kind) in &facts.bases {
                        let next_kind = if kind == HeritageKind::Interface {
                            HeritageKind::Interface
                        } else {
                            base_kind
                        };
                        stack.push((base, next_kind, depth + 1));
                    }
                }
            }
            // Ordered implementation lookup chooses one class/mixin owner, while
            // independent interface branches remain separate contracts.
            let class_owner = self
                .chain(child.owner)
                .iter()
                .find(|id| {
                    candidates
                        .iter()
                        .any(|(_, owner, interface)| !interface && owner == *id)
                })
                .copied();
            candidates.retain(|(_, owner, interface)| *interface || Some(*owner) == class_owner);
            let mut nearest = Vec::new();
            for &(parent, ancestor, _) in &candidates {
                let dominated = candidates.iter().any(|&(other, other_owner, _)| {
                    other != parent
                        && other_owner != ancestor
                        && self.chain(other_owner).contains(&ancestor)
                });
                if !dominated && parent != child.id {
                    nearest.push((child.id, parent));
                }
            }
            out.extend(nearest);
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// Shared C3 merge for graph identities and compatibility dense-id adapters.
pub fn c3_merge<T: Copy + Eq>(lists: &[Vec<T>]) -> Option<Vec<T>> {
    let mut positions = vec![0usize; lists.len()];
    let mut result = Vec::new();
    loop {
        let mut remaining = false;
        let mut candidate = None;
        for (index, list) in lists.iter().enumerate() {
            let Some(&head) = list.get(positions[index]) else {
                continue;
            };
            remaining = true;
            if !lists.iter().enumerate().any(|(other_index, other)| {
                other
                    .iter()
                    .skip(positions[other_index] + 1)
                    .any(|item| *item == head)
            }) {
                candidate = Some(head);
                break;
            }
        }
        if !remaining {
            return Some(result);
        }
        let head = candidate?;
        result.push(head);
        for (index, list) in lists.iter().enumerate() {
            if list.get(positions[index]) == Some(&head) {
                positions[index] += 1;
            }
        }
    }
}

/// Decode the compatibility node's explicit source override capability.
pub fn capability_from_node(node: &Node) -> OverrideCapability {
    if node.get_property("override_identity") == Some("")
        || matches!(node.name.as_str(), "<clinit>" | "<instanceinit>" | "<init>")
    {
        return OverrideCapability::NONE;
    }
    node.get_property("override_capability")
        .and_then(|bits| bits.parse().ok())
        .map(OverrideCapability::from_bits)
        .unwrap_or_default()
}
