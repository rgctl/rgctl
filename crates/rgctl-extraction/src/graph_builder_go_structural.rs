//! Go structural implementation edges after all admitted files have contributed
//! their methods. Non-embedded Implements edges must never supply members of T.
use rgctl_graph::override_resolution::OverrideResolver;
use rgctl_plugin_api::{DispatchPolicy, DispatchTypeKind, HeritageKind};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use smallvec::SmallVec;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct GoStructural {
    go_alias_contracts: HashMap<Uuid, Box<str>>,
    go_conditional_types: HashSet<Uuid>,
    go_build_aliases: HashMap<Box<str>, Vec<Box<str>>>,
    go_conditional_methods: HashMap<Uuid, usize>,
    go_conditions: HashMap<Box<str>, usize>,
    type_ids: HashMap<Uuid, u32>,
}

type SelectorId = u32;

#[derive(Default)]
struct SelectorInterner<'a> {
    ids: HashMap<(&'a str, Option<u32>), SelectorId>,
}

impl<'a> SelectorInterner<'a> {
    fn intern(&mut self, name: &'a str, private_package: Option<u32>) -> SelectorId {
        let key = (name, private_package);
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        let id = self.ids.len() as SelectorId;
        self.ids.insert(key, id);
        id
    }
}

#[derive(Default)]
struct MethodSet {
    // Sorted by SelectorId. Two source paths at the same depth make a concrete selector ambiguous.
    members: Vec<(SelectorId, SmallVec<[Uuid; 1]>)>,
}

impl GoStructural {
    /// Additional structural signature when the declaring package resolves a Go alias.
    pub(super) fn add_alias_contract(&mut self, id: Uuid, identity: Box<str>) {
        self.go_alias_contracts.insert(id, identity);
    }

    /// Temporarily extract the dense type-ID interner so callers can intern IDs
    /// while holding an immutable borrow on `GraphBuilder`.
    pub(super) fn take_type_ids(&mut self) -> HashMap<Uuid, u32> {
        std::mem::take(&mut self.type_ids)
    }

    pub(super) fn restore_type_ids(&mut self, type_ids: HashMap<Uuid, u32>) {
        self.type_ids = type_ids;
    }

    /// This source declaration is one of several build alternatives for a package type.
    pub(super) fn add_conditional_type(&mut self, id: Uuid) {
        self.go_conditional_types.insert(id);
    }

    /// Alternative underlying types for a package alias in a source union.
    pub(super) fn add_build_alias(&mut self, alias: Box<str>, options: Vec<Box<str>>) {
        self.go_build_aliases.insert(alias, options);
    }

    /// Intern source conditions once across declarations in the same build.
    pub(super) fn add_conditional_method(&mut self, method: Uuid, condition: &str) {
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

    fn go_method_set<'a>(
        &self,
        resolver: &'a OverrideResolver,
        interner: &mut SelectorInterner<'a>,
        root: Uuid,
        kind: DispatchTypeKind,
        interface: bool,
        package: &impl Fn(Uuid) -> Option<u32>,
    ) -> MethodSet {
        let has_relevant_bases = resolver.bases(root).iter().any(|&(_, heritage)| {
            heritage == HeritageKind::Embedding
                || (kind == DispatchTypeKind::Interface && heritage == HeritageKind::Interface)
        });
        if !has_relevant_bases {
            let mut members = Vec::new();
            for (name, methods) in resolver.method_families(root) {
                if methods.is_empty() {
                    continue;
                }
                let private_package = if name.starts_with(char::is_uppercase) {
                    None
                } else {
                    package(root)
                };
                let sel = interner.intern(name, private_package);
                members.push((sel, SmallVec::from_slice(methods)));
            }
            if members.len() > 1 {
                members.sort_unstable_by_key(|(sel, _)| *sel);
            }
            return MethodSet { members };
        }
        let mut result_members: HashMap<SelectorId, SmallVec<[Uuid; 1]>> = HashMap::default();
        let mut frontier = HashMap::from_iter([(root, 1u8)]);
        let mut visited = HashSet::default();
        let mut conditional_selectors: HashSet<SelectorId> = HashSet::default();
        while !frontier.is_empty() {
            let mut layer = HashMap::<SelectorId, SmallVec<[(u8, &[Uuid]); 2]>>::default();
            let mut next = HashMap::<Uuid, u8>::default();
            visited.extend(frontier.keys().copied());
            for (owner, guaranteed) in frontier {
                let guaranteed = if self.go_conditional_types.contains(&owner) {
                    0
                } else {
                    guaranteed
                };
                let Some(owner_kind) = resolver.type_kind(owner) else {
                    continue;
                };
                for (name, methods) in resolver.method_families(owner) {
                    let private_package = if name.starts_with(char::is_uppercase) {
                        None
                    } else {
                        package(owner)
                    };
                    let selector = interner.intern(name, private_package);
                    if !interface
                        && result_members.contains_key(&selector)
                        && !conditional_selectors.contains(&selector)
                    {
                        continue;
                    }
                    layer
                        .entry(selector)
                        .or_default()
                        .push((guaranteed, methods));
                }
                for &(base, heritage) in resolver.bases(owner) {
                    if heritage != HeritageKind::Embedding
                        && !(owner_kind == DispatchTypeKind::Interface
                            && heritage == HeritageKind::Interface)
                    {
                        continue;
                    }
                    if !visited.contains(&base) {
                        let count = next.entry(base).or_default();
                        *count = count.saturating_add(guaranteed).min(2);
                    }
                }
            }
            for (selector, families) in layer {
                // A nearer selector shadows deeper declarations only in builds
                // which actually admit its declaration.
                if !interface {
                    if families.iter().all(|(paths, methods)| {
                        *paths == 0
                            || methods
                                .iter()
                                .all(|id| self.go_conditional_methods.contains_key(id))
                    }) {
                        conditional_selectors.insert(selector);
                    } else {
                        conditional_selectors.remove(&selector);
                    }
                }
                let methods = result_members.entry(selector).or_default();
                if interface || families.len() == 1 {
                    for (paths, family) in families {
                        if interface || paths < 2 {
                            methods.extend(family.iter().copied());
                        }
                    }
                    continue;
                }
                // With competing paths, an unconditional method blocks the other
                // paths in every build. Equal file conditions are co-admitted.
                let mut unconditional = 0;
                let mut guards = HashMap::default();
                for (paths, family) in &families {
                    if *paths == 0 {
                        continue;
                    }
                    let mut conditions = HashSet::default();
                    for id in *family {
                        conditions.insert(self.go_conditional_methods.get(id).copied());
                    }
                    for condition in conditions {
                        if let Some(condition) = condition {
                            *guards.entry(condition).or_insert(0) += 1;
                        } else {
                            unconditional += 1;
                        }
                    }
                }
                for (paths, family) in families {
                    let always_present = paths > 0
                        && family
                            .iter()
                            .any(|m| !self.go_conditional_methods.contains_key(m));
                    if paths < 2 && unconditional == usize::from(always_present) {
                        methods.extend(
                            family
                                .iter()
                                .filter(|id| {
                                    self.go_conditional_methods.get(id).is_none_or(|g| {
                                        guards.get(g).copied().unwrap_or_default()
                                            <= usize::from(paths > 0)
                                    })
                                })
                                .copied(),
                        );
                    }
                }
            }
            frontier = next;
        }
        let mut members: Vec<(SelectorId, SmallVec<[Uuid; 1]>)> = result_members
            .into_iter()
            .filter_map(|(sel, mut family)| {
                if family.is_empty() {
                    return None;
                }
                if family.len() > 1 {
                    family.sort_unstable();
                    family.dedup();
                }
                Some((sel, family))
            })
            .collect();
        if members.len() > 1 {
            members.sort_unstable_by_key(|(sel, _)| *sel);
        }
        MethodSet { members }
    }

    /// Only the smallest selector posting list for each contract is probed.
    ///
    /// Empty interfaces (`interface{}` / `any` / marker interfaces with zero required
    /// methods) are intentionally NOT materialized as `O(|empty_interfaces| × |concrete_types|)`
    /// `Implements` edges — they have zero dispatchable methods (`Overrides = 0`) and their
    /// `0goBasicEmbeds_*` marker remains on the `Interface` node for lazy query checks.
    pub(super) fn method_sets(
        &self,
        resolver: &OverrideResolver,
        package: impl Fn(Uuid) -> Option<u32>,
    ) -> GoMethodSets {
        let mut types: Vec<(Uuid, DispatchTypeKind)> = resolver
            .types()
            .filter_map(|(id, kind, policy)| {
                (policy == DispatchPolicy::EmbeddingPromotion).then_some((id, kind))
            })
            .collect();
        types.sort_unstable_by_key(|(id, _)| *id);

        let mut interner = SelectorInterner::default();
        let mut index = GoMethodSets::default();
        index.sets.reserve(types.len() / 2);
        for (id, kind) in types {
            let interface = kind == DispatchTypeKind::Interface;
            let methods =
                self.go_method_set(resolver, &mut interner, id, kind, interface, &package);
            if methods.members.is_empty() {
                continue;
            }
            if interface {
                index.interfaces.push(id);
            } else {
                let needed = interner.ids.len();
                if index.by_selector.len() < needed {
                    index.by_selector.resize_with(needed, Vec::new);
                }
                for &(sel, _) in &methods.members {
                    index.by_selector[sel as usize].push(id);
                }
            }
            index.sets.insert(id, methods);
        }
        // `types` was pre-sorted by `id`, so `interfaces` and every posting list
        // in `by_selector` are already in deterministic ascending UUID order.
        index
    }
}

/// Shared by spill and memory builders. Edges can be committed as each pair
/// is checked, without collecting the repository's output edges here.
#[derive(Default)]
pub struct GoMethodSets {
    sets: HashMap<Uuid, MethodSet>,
    by_selector: Vec<Vec<Uuid>>,
    interfaces: Vec<Uuid>,
}
impl GoMethodSets {
    /// Non-empty interface declarations in deterministic source-ID order.
    pub fn interfaces(&self) -> &[Uuid] {
        &self.interfaces
    }
    /// Concrete owners providing at least the rarest required selector.
    pub fn candidates(&self, interface: Uuid) -> &[Uuid] {
        let Some(required) = self.sets.get(&interface) else {
            return &[];
        };
        required
            .members
            .iter()
            .map(|&(sel, _)| {
                self.by_selector
                    .get(sel as usize)
                    .map(Vec::as_slice)
                    .unwrap_or_default()
            })
            .min_by_key(|owners| owners.len())
            .unwrap_or_default()
    }

    /// Each witness selects the source body or the next embedded-interface
    /// contract. A diamond through concrete embedded fields is ambiguous.
    pub fn witnesses<'a>(
        &self,
        resolver: &OverrideResolver,
        policy: &GoStructural,
        owner: Uuid,
        interface: Uuid,
        parameters: impl Fn(Uuid) -> &'a [rgctl_plugin_api::SignatureTypeParameter],
        witnesses: &mut Vec<(Uuid, Uuid)>,
    ) -> bool {
        witnesses.clear();
        let Some(required) = self.sets.get(&interface).map(|s| s.members.as_slice()) else {
            return false;
        };
        let Some(actual) = self.sets.get(&owner).map(|s| s.members.as_slice()) else {
            return false;
        };
        if actual.len() < required.len() {
            return false;
        }
        // Fast membership pre-check over sorted SelectorId slices before touching
        // OverrideResolver or comparing signatures.
        let mut pos = 0usize;
        for &(req_sel, _) in required {
            if actual.len() - pos > 8 {
                match actual[pos..].binary_search_by_key(&req_sel, |(s, _)| *s) {
                    Ok(rel) => pos += rel + 1,
                    Err(_) => return false,
                }
            } else {
                while pos < actual.len() && actual[pos].0 < req_sel {
                    pos += 1;
                }
                if pos == actual.len() || actual[pos].0 != req_sel {
                    return false;
                }
                pos += 1;
            }
        }
        let mut substitutions = HashMap::default();
        let mut actual_pos = 0usize;
        for (req_sel, contracts) in required {
            let bodies = if actual.len() - actual_pos > 8 {
                let rel = actual[actual_pos..]
                    .binary_search_by_key(req_sel, |(s, _)| *s)
                    .ok();
                let Some(rel) = rel else {
                    return false;
                };
                actual_pos += rel + 1;
                actual[actual_pos - 1].1.as_slice()
            } else {
                while actual_pos < actual.len() && actual[actual_pos].0 < *req_sel {
                    actual_pos += 1;
                }
                if actual_pos == actual.len() || actual[actual_pos].0 != *req_sel {
                    return false;
                }
                actual_pos += 1;
                actual[actual_pos - 1].1.as_slice()
            };
            for &id in contracts {
                let Some(contract_method) = resolver.method(id) else {
                    return false;
                };
                let Some(contract) = contract_method.identity.as_deref() else {
                    return false;
                };
                let expected = policy
                    .go_alias_contracts
                    .get(&id)
                    .map_or(contract, |s| s.as_ref());
                let mut matched = false;
                for &body in bodies {
                    let Some(method) = resolver.method(body) else {
                        continue;
                    };
                    let Some(original) = method.identity.as_deref() else {
                        continue;
                    };
                    let signature = policy
                        .go_alias_contracts
                        .get(&body)
                        .map_or(original, |s| s.as_ref());
                    // Alternative declarations may belong to different builds.
                    // Share generic bindings only for an unambiguous source body.
                    let mut alternative = HashMap::default();
                    let bindings = if bodies.len() == 1 {
                        &mut substitutions
                    } else {
                        &mut alternative
                    };
                    if signature == expected
                        || build_alias_match(signature, expected, &policy.go_build_aliases)
                        || instantiated_contract(
                            contract_method.owner,
                            expected,
                            signature,
                            parameters(id),
                            bindings,
                        )
                        || instantiated_contract(
                            method.owner,
                            signature,
                            expected,
                            parameters(body),
                            bindings,
                        )
                    {
                        matched = true;
                        if body != id {
                            witnesses.push((body, id));
                        }
                    }
                }
                if !matched {
                    return false;
                }
            }
        }
        witnesses.sort_unstable();
        witnesses.dedup();
        true
    }
}

// Quoted field names and struct tags are data, even if their spelling
// coincides with a generic parameter or a package type.
fn signature_token(s: &str) -> (&str, &str) {
    let ident = |c: char| c == '_' || c.is_alphanumeric();
    let Some(first) = s.chars().next() else {
        return ("", "");
    };
    let end = if matches!(first, '\'' | '"' | '`') {
        let mut chars = s.char_indices().skip(1);
        let mut end = s.len();
        while let Some((i, ch)) = chars.next() {
            if ch == first {
                end = i + ch.len_utf8();
                break;
            }
            if ch == '\\' && first != '`' {
                chars.next();
            }
        }
        end
    } else if ident(first) {
        s.find(|c| !ident(c)).unwrap_or(s.len())
    } else {
        first.len_utf8()
    };
    s.split_at(end)
}

// Compare a union signature at the point of each alias use. Do not form
// the Cartesian product of alias choices for an entire method signature.
fn build_alias_match(left: &str, right: &str, choices: &HashMap<Box<str>, Vec<Box<str>>>) -> bool {
    if left == "0goUnknownContract" || right == "0goUnknownContract" {
        return true;
    }
    let has_choice = |s: &str| {
        (!choices.is_empty() && s.contains("0goAlias_"))
            || s.contains("0goUnknownType")
            || s.contains("0goEmbeddedInterface")
            || s.contains("0goArrayLen")
    };
    if !has_choice(left) && !has_choice(right) {
        return false;
    }
    // Each stack is a cursor into borrowed signature/alias fragments, with
    // its continuation beneath it. Alternatives can themselves contain aliases.
    // Substitute arguments from the use site in each admitted declaration.
    // Keep borrowed fragments and a continuation instead of copying composite types.
    fn option_frames<'a>(
        option: &'a str,
        rest: &'a str,
        stack: &[&'a str],
    ) -> Option<Vec<&'a str>> {
        let mut next = stack.to_vec();
        let Some(template) = option.strip_prefix("0goGenericAlias(") else {
            next.extend([rest, option]);
            return Some(next);
        };
        let (params, body) = template.split_once(')')?;
        let mut args = rest.strip_prefix('[')?;
        let mut bindings = Vec::new();
        for param in params.split(',') {
            let end = type_argument_end(args);
            let (arg, tail) = args.split_at(end);
            let sep = tail.chars().next()?;
            if !matches!(sep, ',' | ']') || arg.is_empty() {
                return None;
            }
            bindings.push((param, arg));
            args = &tail[1..];
        }
        next.push(args);
        let mut part = body;
        let mut cursor = body;
        let mut frames = Vec::new();
        while !cursor.is_empty() {
            let (word, tail) = signature_token(cursor);
            if let Some((_, arg)) = bindings.iter().find(|(p, _)| *p == word) {
                let prefix = &part[..part.len() - cursor.len()];
                if !prefix.is_empty() {
                    frames.push(prefix);
                }
                frames.push(*arg);
                part = tail;
            }
            cursor = tail;
        }
        if !part.is_empty() {
            frames.push(part);
        }
        next.extend(frames.into_iter().rev());
        Some(next)
    }
    let mut pending = vec![(vec![left], vec![right])];
    let mut seen = HashSet::default();
    while let Some((mut a, mut b)) = pending.pop() {
        // Distinct build combinations are allowed to overapproximate a match.
        // Preserve that guarantee when a cyclic/very large build family is seen.
        if seen.len() + pending.len() >= 4096 || a.len() + b.len() > 256 {
            return true;
        }
        if !seen.insert((a.clone(), b.clone())) {
            continue;
        }
        loop {
            while a.last() == Some(&"") {
                a.pop();
            }
            while b.last() == Some(&"") {
                b.pop();
            }
            if a.is_empty() && b.is_empty() {
                return true;
            }
            let (Some(x), Some(y)) = (a.pop(), b.pop()) else {
                break;
            };
            if a == b && x == y {
                return true;
            }
            let (xt, xr) = signature_token(x);
            let (yt, yr) = signature_token(y);
            if let Some(options) = choices.get(xt) {
                b.push(y);
                for option in options {
                    let Some(alternative) = option_frames(option, xr, &a) else {
                        return true;
                    };
                    pending.push((alternative, b.clone()));
                }
                break;
            }
            if let Some(options) = choices.get(yt) {
                a.push(x);
                for option in options {
                    let Some(alternative) = option_frames(option, yr, &b) else {
                        return true;
                    };
                    pending.push((a.clone(), alternative));
                }
                break;
            }
            if xt == "0goUnknownType"
                || (xt == "0goEmbeddedInterface" && y.starts_with("interface{"))
            {
                a.push(xr);
                b.push(&y[type_argument_end(y)..]);
                continue;
            }
            if yt == "0goUnknownType"
                || (yt == "0goEmbeddedInterface" && x.starts_with("interface{"))
            {
                b.push(yr);
                a.push(&x[type_argument_end(x)..]);
                continue;
            }
            if xt == yt
                || xt == "0goArrayLen" && yt.bytes().all(|c| c.is_ascii_digit())
                || yt == "0goArrayLen" && xt.bytes().all(|c| c.is_ascii_digit())
            {
                a.push(xr);
                b.push(yr);
                continue;
            }
            break;
        }
    }
    false
}

// Receiver parameter names can differ across declarations. The declaring
// receiver and parameter position identify a substitution across its methods.
fn instantiated_contract<'a>(
    owner: Uuid,
    actual: &str,
    mut expected: &'a str,
    variables: &[rgctl_plugin_api::SignatureTypeParameter],
    substitutions: &mut HashMap<(Uuid, usize), &'a str>,
) -> bool {
    if variables.is_empty() {
        return false;
    }
    if actual.contains("func(") && (actual.contains('#') || expected.contains('#')) {
        // A run of identical parameters can form after substituting a type argument.
        // Expand runs only for comparison, keeping stored signatures compact.
        fn expand(s: &str) -> Option<String> {
            let mut result = String::new();
            let mut rest = s;
            while let Some((prefix, tail)) = rest.split_once('#') {
                result.push_str(prefix);
                let (count, ty) = tail.split_once(':')?;
                let count = count.parse::<usize>().ok()?;
                let end = type_argument_end(ty);
                let item = &ty[..end];
                if result
                    .len()
                    .saturating_add(count.saturating_mul(item.len() + 1))
                    > 65536
                {
                    return None;
                }
                for i in 0..count {
                    if i > 0 {
                        result.push(',');
                    }
                    result.push_str(item);
                }
                rest = &ty[end..];
            }
            result.push_str(rest);
            Some(result)
        }
        // Bindings inferred only for this comparison are local to the expanded
        // form. A successful comparison is a conservative candidate.
        if let (Some(a), Some(b)) = (expand(actual), expand(expected)) {
            if !a.contains('#') && !b.contains('#') {
                return instantiated_contract(owner, &a, &b, variables, &mut HashMap::default());
            }
        }
        return true;
    }
    let mut inferred: SmallVec<[((Uuid, usize), &str); 4]> = SmallVec::new();
    let mut pattern = actual;
    while !pattern.is_empty() {
        let (token, rest) = signature_token(pattern);
        pattern = rest;
        if let Some(position) = variables.iter().position(|p| p.name.as_ref() == token) {
            let end = type_argument_end(expected);
            let (ty, rest) = expected.split_at(end);
            let key = (owner, position);
            if ty.is_empty() {
                return false;
            }
            if let Some(bound) = substitutions.get(&key).or_else(|| {
                inferred
                    .iter()
                    .find_map(|(parameter, ty)| (*parameter == key).then_some(ty))
            }) {
                if *bound != ty {
                    return false;
                }
            } else {
                inferred.push((key, ty));
            }
            expected = rest;
        } else if let Some(rest) = expected.strip_prefix(token) {
            expected = rest;
        } else {
            return false;
        }
    }
    if !expected.is_empty() {
        return false;
    }
    substitutions.extend(inferred);
    true
}

// A substituted argument can itself be a map, function or instantiated type.
// Delimiters in a struct tag do not terminate its enclosing type.
fn type_argument_end(s: &str) -> usize {
    let mut depth = 0usize;
    let mut quote = None;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' && q != '`' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        if depth == 0 && matches!(c, ')' | ']' | '}' | ',' | ';' | '"' | '`') {
            return i;
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '"' | '`' => quote = Some(c),
            _ => {}
        }
    }
    s.len()
}
