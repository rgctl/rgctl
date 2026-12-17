//! Go source identities used during structural dispatch resolution.
use super::{GraphBuilder, Uuid};
use rgctl_plugin_api::{Relation, SignatureTypeParameter};
use rustc_hash::{FxHashMap, FxHashSet};

// The RHS of an alias is interpreted in its declaring file, including imported
// names inside composite types. Use a work stack so alias chains do not consume
// the native stack. Build alternatives are shared by all contracts in a package.
type PackageAliases<'a> = FxHashMap<&'a str, Vec<(u32, &'a str)>>;

fn token_len(s: &str) -> usize {
    let ident = |c: char| c == '_' || c.is_alphanumeric();
    let c = s.chars().next().unwrap_or_default();
    if matches!(c, '"' | '`' | '\'') {
        let mut chars = s.char_indices().skip(1);
        while let Some((i, ch)) = chars.next() {
            if ch == c {
                return i + ch.len_utf8();
            }
            if ch == '\\' && c != '`' {
                chars.next();
            }
        }
        return s.len();
    }
    if !ident(c) {
        return c.len_utf8();
    }
    let end = s.find(|c| !ident(c)).unwrap_or(s.len());
    if let Some(rest) = s[end..].strip_prefix('.')
        && rest.starts_with(ident)
    {
        return end + 1 + rest.find(|c| !ident(c)).unwrap_or(rest.len());
    }
    end
}

// Split an instantiated alias's type arguments without splitting nested function,
// struct, array, or generic type syntax. Quoted field names/tags are atomic.
fn alias_arguments(input: &str) -> Option<(Vec<&str>, &str)> {
    let mut rest = input.strip_prefix('[')?;
    let mut start = rest;
    let mut depth = 0usize;
    let mut arguments = Vec::new();
    while !rest.is_empty() {
        let (token, tail) = rest.split_at(token_len(rest));
        match token {
            "]" | "," if depth == 0 => {
                arguments.push(&start[..start.len() - rest.len()]);
                if token == "]" {
                    return Some((arguments, tail));
                }
                start = tail;
            }
            "[" | "(" | "{" => depth += 1,
            "]" | ")" | "}" => depth = depth.checked_sub(1)?,
            _ => {}
        }
        rest = tail;
    }
    None
}

pub(super) enum TypeTarget<'a> {
    Alias(u32, &'a str),
    Alternatives(String),
    Defined(u32),
}

/// Reusable output scratch buffer for `expand_signature_aliases` to eliminate
/// per-method heap allocations across 100k+ Go methods without tying lifetimes.
#[derive(Default)]
pub(super) struct ExpandScratch {
    out: String,
}

pub(super) fn expand_signature_aliases<'a>(
    identity: &'a str,
    mut lookup: impl FnMut(u32, &str) -> Option<TypeTarget<'a>>,
    file: u32,
    params: &[SignatureTypeParameter],
    scratch: &mut ExpandScratch,
) -> Option<String> {
    use smallvec::SmallVec;
    use std::fmt::Write as _;

    scratch.out.clear();
    if scratch.out.capacity() < identity.len() {
        scratch.out.reserve(identity.len() - scratch.out.capacity());
    }
    type AliasScope<'s> = Vec<(&'s str, u32, &'s str, usize)>;
    type ExpandFrame<'s> = (u32, &'s str, Option<(u32, &'s str)>, usize);
    let mut active: FxHashSet<(u32, &'a str)> = FxHashSet::default();
    let mut scopes: SmallVec<[AliasScope<'a>; 2]> = smallvec::smallvec![Vec::new()];
    let mut pending: SmallVec<[ExpandFrame<'a>; 4]> =
        smallvec::smallvec![(file, identity, None, 0usize)];
    // A chain of composite aliases can denote exponentially large text. If
    // expansion exceeds this budget, keep the selector eligible for matching.
    let budget = identity.len().saturating_mul(4).max(64 * 1024);
    let mut work = 0usize;
    'frames: while let Some((file, mut rest, alias, scope)) = pending.pop() {
        while !rest.is_empty() {
            let (token, tail) = rest.split_at(token_len(rest));
            rest = tail;
            work += 1;
            if work > budget || scratch.out.len() > budget {
                return Some("0goUnknownContract".into());
            }
            if token.starts_with(char::is_whitespace) {
                continue;
            }
            if !token.starts_with(|c: char| c == '_' || c.is_alphabetic())
                || (alias.is_none() && params.iter().any(|p| p.name.as_ref() == token))
            {
                scratch.out.push_str(token);
            } else if let Some(&(_, use_file, value, use_scope)) =
                scopes[scope].iter().find(|(param, ..)| *param == token)
            {
                pending.push((file, rest, alias, scope));
                pending.push((use_file, value, None, use_scope));
                continue 'frames;
            } else if let Some(target) = lookup(file, token) {
                match target {
                    TypeTarget::Alternatives(marker) => scratch.out.push_str(&marker),
                    TypeTarget::Defined(id) => {
                        let _ = write!(scratch.out, "0goT{id:x}");
                    }
                    TypeTarget::Alias(decl_file, rhs) => {
                        let key = (decl_file, rhs);
                        if !active.insert(key) {
                            return Some("0goUnknownContract".into());
                        }
                        if let Some((parameters, body)) = rhs
                            .strip_prefix("0goGenericAlias(")
                            .and_then(|s| s.split_once(')'))
                        {
                            let Some((args, tail)) = alias_arguments(rest) else {
                                return Some("0goUnknownContract".into());
                            };
                            let binding: Vec<_> = parameters
                                .split(',')
                                .zip(args)
                                .map(|(p, a)| (p, file, a, scope))
                                .collect();
                            pending.push((file, tail, alias, scope));
                            pending.push((decl_file, body, Some(key), scopes.len()));
                            scopes.push(binding);
                        } else {
                            pending.push((file, rest, alias, scope));
                            pending.push((decl_file, rhs, Some(key), 0));
                        }
                        continue 'frames;
                    }
                }
            } else {
                scratch.out.push_str(match token {
                    "any" => "interface{}",
                    "byte" => "uint8",
                    "rune" => "int32",
                    _ => token,
                });
            }
        }
        if let Some(name) = alias {
            active.remove(&name);
        }
    }
    if scratch.out == identity {
        return None;
    }
    if scratch.out.contains("func(") {
        return Some(normalize_function_lists(&scratch.out));
    }
    Some(scratch.out.clone())
}

// Preserve compact multiplicities even when aliases make adjacent parameter
// types identical only after substitution. Each frame owns one nested list.
fn normalize_function_lists(s: &str) -> String {
    #[derive(Default)]
    struct List {
        text: String,
        runs: Vec<(String, usize)>,
        depth: usize,
    }
    impl List {
        fn parameter(&mut self) {
            let text = std::mem::take(&mut self.text);
            let (n, ty) = text
                .strip_prefix('#')
                .and_then(|s| s.split_once(':'))
                .and_then(|(n, ty)| n.parse::<usize>().ok().map(|n| (n, ty)))
                .unwrap_or((1, &text));
            if let Some((last, count)) = self.runs.last_mut()
                && last == ty
            {
                *count += n;
            } else {
                self.runs.push((ty.to_owned(), n));
            }
        }
        fn finish(mut self, out: &mut String) {
            if !self.text.is_empty() {
                self.parameter();
            }
            for (i, (ty, n)) in self.runs.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if n > 1 {
                    use std::fmt::Write as _;
                    let _ = write!(out, "#{n}:");
                }
                out.push_str(&ty);
            }
            out.push(')');
        }
    }
    let mut stack = Vec::new();
    let mut current = List::default();
    let mut rest = s;
    while !rest.is_empty() {
        let (token, tail) = rest.split_at(token_len(rest));
        rest = tail;
        if token == "func" && rest.starts_with('(') {
            current.text.push_str("func(");
            stack.push(std::mem::take(&mut current));
            rest = &rest[1..];
        } else if !stack.is_empty() && current.depth == 0 && token == ")" {
            let mut parent = stack.pop().unwrap_or_default();
            current.finish(&mut parent.text);
            current = parent;
            if let Some(tail) = rest.strip_prefix('(') {
                current.text.push('(');
                stack.push(std::mem::take(&mut current));
                rest = tail;
            }
        } else if !stack.is_empty() && current.depth == 0 && token == "," {
            current.parameter();
        } else {
            match token {
                "(" | "{" | "[" => current.depth += 1,
                ")" | "}" | "]" => current.depth = current.depth.saturating_sub(1),
                _ => {}
            }
            current.text.push_str(token);
        }
    }
    current.text
}

impl GraphBuilder {
    pub(super) fn go_signature_aliases<'a>(
        aliases: &'a [(Uuid, u32, Box<str>)],
        names: &'a FxHashMap<Uuid, Box<str>>,
        packages: &FxHashMap<u32, u32>,
    ) -> FxHashMap<u32, PackageAliases<'a>> {
        let mut result = FxHashMap::<u32, PackageAliases<'_>>::default();
        for (id, file, rhs) in aliases {
            let Some(package) = packages.get(file) else {
                continue;
            };
            let Some(name) = names.get(id) else {
                continue;
            };
            let entry = result
                .entry(*package)
                .or_default()
                .entry(name.rsplit('.').next().unwrap_or(name))
                .or_default();
            if !entry.contains(&(*file, rhs.trim())) {
                entry.push((*file, rhs.trim()));
            }
        }
        result
    }

    pub(super) fn resolve_go_aliases(&mut self) {
        if !self.go_aliases.is_empty() {
            self.index_dispatch_members();
        }
        for (id, file, target) in std::mem::take(&mut self.go_aliases) {
            if let Some(base) = self.go_alias_target(file, &target) {
                self.override_resolver.add_base(
                    id,
                    base,
                    rgctl_plugin_api::HeritageKind::Embedding,
                );
                self.dispatch_ready = false;
            }
        }
    }

    pub(super) fn go_body_at_offset(
        &self,
        relation: &Relation,
        offset: u32,
        name: &str,
    ) -> Option<Uuid> {
        let file = self.lookup_file_id(&relation.location.file)?;
        let leaf = name.rsplit('.').next().unwrap_or(name);
        self.go_body_offsets
            .get(&(file, offset))?
            .iter()
            .find_map(|(name, id)| (name.as_ref() == leaf).then_some(*id))
    }

    /// Package-private selectors use the declaration's package, including when promoted.
    pub(super) fn go_package_ids(&self) -> rustc_hash::FxHashMap<u32, u32> {
        let mut ids = rustc_hash::FxHashMap::default();
        let mut files = rustc_hash::FxHashMap::default();
        let mut go_files: Vec<_> = self
            .import_file_languages
            .iter()
            .filter_map(|(&file, lang)| (lang.as_ref() == "go").then_some(file))
            .collect();
        go_files.sort_unstable();
        for file in go_files {
            if let Some(dir) = self
                .file_str(file)
                .and_then(|path| std::path::Path::new(path).parent())
            {
                let package = *ids
                    .entry((dir, self.import_file_modules.get(&file)))
                    .or_insert(file);
                files.insert(file, package);
            }
        }
        files
    }
}
