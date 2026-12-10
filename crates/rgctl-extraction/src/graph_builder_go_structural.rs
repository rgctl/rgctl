//! Go structural implementation edges after all admitted files have contributed
//! their methods. Non-embedded Implements edges must never supply members of T.
use rgctl_graph::override_resolution::OverrideResolver;
use rgctl_plugin_api::{DispatchPolicy, DispatchTypeKind, HeritageKind};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct GoStructural {
    go_alias_contracts: HashMap<Uuid, Box<str>>,
    go_empty_embeddings: HashMap<Uuid, usize>,
    go_conditional_types: HashSet<Uuid>,
    go_build_aliases: HashMap<Box<str>, Vec<Box<str>>>,
    go_conditional_methods: HashMap<Uuid, usize>,
    go_conditions: HashMap<Box<str>, usize>,
}

#[derive(Clone, Eq, PartialEq, Hash, Ord, PartialOrd)]
struct Selector {
    name: Box<str>,
    private_package: Option<u32>,
}

#[derive(Default)]
struct MethodSet {
    // Two source paths at the same depth make a concrete selector ambiguous.
    members: HashMap<Selector, Vec<Uuid>>,
}

impl GoStructural {
    /// Additional structural signature when the declaring package resolves a Go alias.
    pub(super) fn add_alias_contract(&mut self, id: Uuid, identity: Box<str>) {
        self.go_alias_contracts.insert(id, identity);
    }

    /// Number of named interface embeddings to resolve before treating this basic interface as universal.
    pub(super) fn add_empty_interface(&mut self, id: Uuid, embeddings: usize) {
        self.go_empty_embeddings.insert(id, embeddings);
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

    fn go_method_set(
        &self,
        resolver: &OverrideResolver,
        root: Uuid,
        interface: bool,
        package: &impl Fn(Uuid) -> Option<u32>,
    ) -> MethodSet {
        let mut result = MethodSet::default();
        let mut frontier = HashMap::from_iter([(root, 1u8)]);
        let mut visited = HashSet::default();
        let mut conditional_selectors = HashSet::default();
        while !frontier.is_empty() {
            let mut layer = HashMap::<Selector, Vec<(u8, &[Uuid])>>::default();
            let mut next = HashMap::<Uuid, u8>::default();
            visited.extend(frontier.keys().copied());
            for (owner, guaranteed) in frontier {
                let guaranteed = if self.go_conditional_types.contains(&owner) {
                    0
                } else {
                    guaranteed
                };
                let Some(kind) = resolver.type_kind(owner) else {
                    continue;
                };
                for (name, methods) in resolver.method_families(owner) {
                    let selector = Selector {
                        name: name.into(),
                        private_package: if name.starts_with(char::is_uppercase) {
                            None
                        } else {
                            package(owner)
                        },
                    };
                    if !interface
                        && result.members.contains_key(&selector)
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
                        && !(kind == DispatchTypeKind::Interface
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
            for (name, families) in layer {
                // A nearer selector shadows deeper declarations only in builds
                // which actually admit its declaration.
                if !interface {
                    if families.iter().all(|(paths, methods)| {
                        *paths == 0
                            || methods
                                .iter()
                                .all(|id| self.go_conditional_methods.contains_key(id))
                    }) {
                        conditional_selectors.insert(name.clone());
                    } else {
                        conditional_selectors.remove(&name);
                    }
                }
                let methods = result.members.entry(name).or_default();
                if interface || families.len() == 1 {
                    for (paths, family) in families {
                        if interface || paths < 2 {
                            methods.extend(family);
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
                        methods.extend(family.iter().filter(|id| {
                            self.go_conditional_methods.get(id).is_none_or(|g| {
                                guards.get(g).copied().unwrap_or_default() <= usize::from(paths > 0)
                            })
                        }));
                    }
                }
            }
            frontier = next;
        }
        if interface {
            for family in result.members.values_mut() {
                family.sort_unstable();
                family.dedup();
            }
        }
        result
    }

    /// Only the smallest selector posting list for each contract is probed.
    pub(super) fn method_sets(
        &self,
        resolver: &OverrideResolver,
        package: impl Fn(Uuid) -> Option<u32>,
    ) -> GoMethodSets {
        let mut index = GoMethodSets::default();
        for (id, kind, policy) in resolver.types() {
            if policy != DispatchPolicy::EmbeddingPromotion {
                continue;
            }
            let interface = kind == DispatchTypeKind::Interface;
            let methods = self.go_method_set(resolver, id, interface, &package);
            if interface {
                index.interfaces.push(id);
            } else {
                index.owners.push(id);
                for name in methods.members.keys() {
                    index.by_name.entry(name.clone()).or_default().push(id);
                }
            }
            index.sets.insert(id, methods);
        }
        index.owners.sort_unstable();
        let mut children = HashMap::<Uuid, Vec<Uuid>>::default();
        let mut remaining = HashMap::default();
        let mut ready = Vec::new();
        for (&id, &expected) in &self.go_empty_embeddings {
            if expected == 0 {
                ready.push(id);
            } else {
                let bases: Vec<_> = resolver
                    .bases(id)
                    .iter()
                    .filter(|(_, k)| matches!(k, HeritageKind::Interface | HeritageKind::Embedding))
                    .collect();
                if bases.len() == expected {
                    remaining.insert(id, expected);
                    for &(base, _) in bases {
                        children.entry(base).or_default().push(id);
                    }
                }
            }
        }
        while let Some(id) = ready.pop() {
            if !index.universal.insert(id) {
                continue;
            }
            for child in children.get(&id).into_iter().flatten() {
                if let Some(count) = remaining.get_mut(child) {
                    *count -= 1;
                    if *count == 0 {
                        ready.push(*child);
                    }
                }
            }
        }
        index.interfaces.sort_unstable();
        for owners in index.by_name.values_mut() {
            owners.sort_unstable();
        }
        index
    }
}

/// Shared by spill and memory builders. Edges can be committed as each pair
/// is checked, without collecting the repository's output edges here.
#[derive(Default)]
pub struct GoMethodSets {
    sets: HashMap<Uuid, MethodSet>,
    by_name: HashMap<Selector, Vec<Uuid>>,
    interfaces: Vec<Uuid>,
    owners: Vec<Uuid>,
    universal: HashSet<Uuid>,
}
impl GoMethodSets {
    /// Interface declarations in deterministic source-ID order.
    pub fn interfaces(&self) -> &[Uuid] {
        &self.interfaces
    }
    /// Concrete owners providing at least the rarest required selector.
    pub fn candidates(&self, interface: Uuid) -> &[Uuid] {
        if self.universal.contains(&interface) {
            return &self.owners;
        }
        let Some(required) = self.sets.get(&interface) else {
            return &[];
        };
        required
            .members
            .keys()
            .map(|name| {
                self.by_name
                    .get(name)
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
    ) -> Option<Vec<(Uuid, Uuid)>> {
        let mut witnesses = Vec::new();
        let mut substitutions = HashMap::default();
        let required = &self.sets.get(&interface)?.members;
        let actual = &self.sets.get(&owner)?.members;
        let mut requirements: Vec<_> = required.iter().collect();
        requirements.sort_unstable_by_key(|(selector, _)| *selector);
        for (name, contracts) in requirements {
            let bodies = actual.get(name)?;
            for &id in contracts {
                let contract = resolver.method(id)?.identity.as_deref()?;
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
                            resolver.method(id)?.owner,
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
                    return None;
                }
            }
        }
        witnesses.sort_unstable();
        witnesses.dedup();
        Some(witnesses)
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
        [
            "0goAlias_",
            "0goUnknownType",
            "0goEmbeddedInterface",
            "0goArrayLen",
        ]
        .iter()
        .any(|marker| s.contains(marker))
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
    let mut inferred = Vec::new();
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
