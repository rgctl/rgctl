//! Go structural implementation edges after all admitted files have contributed
//! their methods. Non-embedded Implements edges must never supply members of T.
use super::{
    DispatchPolicy, DispatchTypeKind, HashMap, HashSet, HeritageKind, OverrideResolver, Uuid,
};

#[derive(Clone, Eq, PartialEq, Hash)]
struct Selector {
    name: Box<str>,
    private_package: Option<u32>,
}

#[derive(Default)]
struct MethodSet {
    // Two source paths at the same depth make a concrete selector ambiguous.
    members: HashMap<Selector, Vec<Uuid>>,
}

impl OverrideResolver {
    fn go_method_set(
        &self,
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
            for (owner, paths) in frontier {
                let Some(facts) = self.types.get(&owner) else {
                    continue;
                };
                for (name, methods) in &facts.methods {
                    let selector = Selector {
                        name: name.clone(),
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
                    layer.entry(selector).or_default().push((paths, methods));
                }
                for &(base, kind) in &facts.bases {
                    if kind != HeritageKind::Embedding
                        && !(facts.kind == DispatchTypeKind::Interface
                            && kind == HeritageKind::Interface)
                    {
                        continue;
                    }
                    if !visited.contains(&base) {
                        let count = next.entry(base).or_default();
                        *count = count.saturating_add(paths).min(2);
                    }
                }
            }
            for (name, families) in layer {
                // A nearer selector shadows deeper declarations only in builds
                // which actually admit its declaration.
                if !interface {
                    if families.iter().all(|(_, methods)| {
                        methods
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
                        if interface || paths == 1 {
                            methods.extend(family);
                        }
                    }
                    continue;
                }
                // With competing paths, an unconditional method blocks the other
                // paths in every build. Equal file conditions are co-admitted.
                let mut unconditional = 0;
                let mut guards = HashMap::default();
                for (_, family) in &families {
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
                    let always_present = family
                        .iter()
                        .any(|m| !self.go_conditional_methods.contains_key(m));
                    if paths == 1 && unconditional == usize::from(always_present) {
                        methods.extend(family.iter().filter(|id| {
                            self.go_conditional_methods
                                .get(id)
                                .is_none_or(|g| guards.get(g) == Some(&1))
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
    pub fn go_method_sets(&self, package: impl Fn(Uuid) -> Option<u32>) -> GoMethodSets {
        let mut index = GoMethodSets::default();
        for (&id, facts) in &self.types {
            if facts.policy != DispatchPolicy::GoPromotion {
                continue;
            }
            let interface = facts.kind == DispatchTypeKind::Interface;
            let methods = self.go_method_set(id, interface, &package);
            if interface {
                index.interfaces.push(id);
            } else {
                for name in methods.members.keys() {
                    index.by_name.entry(name.clone()).or_default().push(id);
                }
            }
            index.sets.insert(id, methods);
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
}
impl GoMethodSets {
    /// Interface declarations in deterministic source-ID order.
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
        owner: Uuid,
        interface: Uuid,
        parameters: impl Fn(Uuid) -> &'a [rgctl_plugin_api::SignatureTypeParameter],
    ) -> Option<Vec<(Uuid, Uuid)>> {
        let mut witnesses = Vec::new();
        let mut substitutions = HashMap::default();
        let required = &self.sets.get(&interface)?.members;
        let actual = &self.sets.get(&owner)?.members;
        for (name, contracts) in required {
            let bodies = actual.get(name)?;
            for &id in contracts {
                let contract = resolver.methods.get(&id)?.identity.as_deref()?;
                let expected = resolver
                    .go_alias_contracts
                    .get(&id)
                    .map_or(contract, |s| s.as_ref());
                let mut matched = false;
                for &body in bodies {
                    let Some(method) = resolver.methods.get(&body) else {
                        continue;
                    };
                    let Some(original) = method.identity.as_deref() else {
                        continue;
                    };
                    let signature = resolver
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
                    if original == contract
                        || signature == expected
                        || build_alias_match(signature, expected, &resolver.go_build_aliases)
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

// Compare a union signature at the point of each alias use. Do not form
// the Cartesian product of alias choices for an entire method signature.
fn build_alias_match(left: &str, right: &str, choices: &HashMap<Box<str>, Vec<Box<str>>>) -> bool {
    if left == "0goUnknownContract" || right == "0goUnknownContract" {
        return true;
    }
    if !(left.contains("0goArrayLen")
        || right.contains("0goArrayLen")
        || (!choices.is_empty() && (left.contains("0goAlias_") || right.contains("0goAlias_"))))
    {
        return false;
    }
    fn token(s: &str) -> &str {
        let end = s
            .find(|c: char| c != '_' && !c.is_alphanumeric())
            .unwrap_or(s.len());
        &s[..end]
    }
    let mut pending = vec![(left, right)];
    let mut seen = HashSet::default();
    while let Some((mut a, mut b)) = pending.pop() {
        if !seen.insert((a.len(), b.len())) {
            continue;
        }
        loop {
            if a == b {
                return true;
            }
            let x = token(a);
            let y = token(b);
            let ax = choices.get(x);
            let by = choices.get(y);
            match (ax, by) {
                (Some(xs), Some(ys)) => {
                    if xs.iter().any(|v| ys.contains(v)) {
                        pending.push((&a[x.len()..], &b[y.len()..]));
                    }
                }
                (Some(xs), None) => {
                    pending.extend(xs.iter().filter_map(|v| {
                        b.strip_prefix(v.as_ref()).map(|rest| (&a[x.len()..], rest))
                    }));
                }
                (None, Some(ys)) => {
                    pending.extend(ys.iter().filter_map(|v| {
                        a.strip_prefix(v.as_ref()).map(|rest| (rest, &b[y.len()..]))
                    }));
                }
                (None, None)
                    if !x.is_empty()
                        && !y.is_empty()
                        && (x == y
                            || x == "0goArrayLen" && y.bytes().all(|b| b.is_ascii_digit())
                            || y == "0goArrayLen" && x.bytes().all(|b| b.is_ascii_digit())) =>
                {
                    a = &a[x.len()..];
                    b = &b[y.len()..];
                    continue;
                }
                (None, None) if x.is_empty() && y.is_empty() => {
                    if let (Some(c), Some(d)) = (a.chars().next(), b.chars().next())
                        && c == d
                    {
                        a = &a[c.len_utf8()..];
                        b = &b[d.len_utf8()..];
                        continue;
                    }
                }
                _ => {}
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
    let mut pattern = actual;
    while let Some(first) = pattern.chars().next() {
        let identifier = |c: char| c == '_' || c.is_alphanumeric();
        let end = if identifier(first) {
            pattern.find(|c| !identifier(c)).unwrap_or(pattern.len())
        } else {
            first.len_utf8()
        };
        let (token, rest) = pattern.split_at(end);
        pattern = rest;
        if let Some(position) = variables.iter().position(|p| p.name.as_ref() == token) {
            let end = type_argument_end(expected);
            let (ty, rest) = expected.split_at(end);
            if ty.is_empty() || *substitutions.entry((owner, position)).or_insert(ty) != ty {
                return false;
            }
            expected = rest;
        } else if let Some(rest) = expected.strip_prefix(token) {
            expected = rest;
        } else {
            return false;
        }
    }
    expected.is_empty()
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
