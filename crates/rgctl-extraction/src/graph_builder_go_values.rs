//! Go source identities used during structural dispatch resolution.
use super::{GraphBuilder, Uuid};
use rgctl_plugin_api::{Relation, SignatureTypeParameter};
use rustc_hash::{FxHashMap, FxHashSet};

// Match whole unqualified type identifiers, including in pointers, slices and maps.
// Follow named alias chains iteratively. An ambiguous build-specific alias keeps its spelling.
pub(super) fn expand_signature_aliases(
    identity: &str,
    aliases: &FxHashMap<&str, Option<&str>>,
    params: &[SignatureTypeParameter],
) -> Option<String> {
    let ident = |c: char| c == '_' || c.is_alphanumeric();
    let mut expanded = String::new();
    let mut copied = 0;
    let mut chunks = identity.char_indices().peekable();
    while let Some((start, c)) = chunks.next() {
        if matches!(c, '"' | '`' | '\'') {
            while let Some((_, next)) = chunks.next() {
                if next == c {
                    break;
                }
                if next == '\\' && c != '`' {
                    chunks.next();
                }
            }
            continue;
        }
        if !ident(c) {
            continue;
        }
        while chunks.peek().is_some_and(|(_, c)| ident(*c)) {
            chunks.next();
        }
        let end = chunks.peek().map_or(identity.len(), |(i, _)| *i);
        let token = &identity[start..end];
        if identity[..start].ends_with('.') && !identity[..start].ends_with("...")
            || identity[end..].starts_with('.')
            || params.iter().any(|p| p.name.as_ref() == token)
        {
            continue;
        }
        let Some(Some(mut target)) = aliases.get(token).copied() else {
            continue;
        };
        let mut seen = FxHashSet::default();
        while let Some(Some(next)) = aliases.get(target) {
            if !seen.insert(target) {
                target = token;
                break;
            }
            target = next;
        }
        if target != token {
            expanded.push_str(&identity[copied..start]);
            expanded.extend(target.chars().filter(|c| !c.is_whitespace()));
            copied = end;
        }
    }
    if copied == 0 {
        return None;
    }
    expanded.push_str(&identity[copied..]);
    Some(expanded)
}

impl GraphBuilder {
    pub(super) fn go_signature_aliases<'a>(
        aliases: &'a [(Uuid, u32, Box<str>)],
        names: &'a FxHashMap<Uuid, Box<str>>,
        packages: &FxHashMap<u32, u32>,
    ) -> FxHashMap<u32, FxHashMap<&'a str, Option<&'a str>>> {
        let mut result = FxHashMap::<u32, FxHashMap<&str, Option<&str>>>::default();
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
                .or_insert(Some(rhs.trim()));
            if *entry != Some(rhs.trim()) {
                *entry = None;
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
        for (&file, lang) in &self.import_file_languages {
            if lang.as_ref() != "go" {
                continue;
            }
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
