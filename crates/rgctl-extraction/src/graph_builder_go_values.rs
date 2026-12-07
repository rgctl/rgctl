//! Go source identities used during structural dispatch resolution.
use super::{GraphBuilder, Uuid};
use rgctl_plugin_api::{Relation, SignatureTypeParameter};
use rustc_hash::{FxHashMap, FxHashSet};

// Match whole unqualified type identifiers, including in pointers, slices and maps.
// Follow named alias chains iteratively. An ambiguous build-specific alias keeps its spelling.
pub(super) fn expand_signature_aliases(
    identity: &str,
    aliases: Option<&FxHashMap<&str, Vec<&str>>>,
    mut type_id: impl FnMut(&str) -> Option<String>,
    package: u32,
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
        let mut end = end;
        // A package qualifier and its selected type form one name.
        if identity[end..].starts_with('.') && !identity[end..].starts_with("...") {
            chunks.next();
            while chunks.peek().is_some_and(|(_, c)| ident(*c)) {
                chunks.next();
            }
            end = chunks.peek().map_or(identity.len(), |(i, _)| *i);
        }
        let token = &identity[start..end];
        if params.iter().any(|p| p.name.as_ref() == token) {
            continue;
        }
        let mut target = token;
        let mut seen = FxHashSet::default();
        while let Some(options) = aliases.and_then(|a| a.get(target)) {
            if !seen.insert(target) {
                break;
            }
            if options.len() != 1 {
                break;
            }
            target = options[0];
        }
        let replacement = if aliases
            .and_then(|a| a.get(target))
            .is_some_and(|v| v.len() > 1)
        {
            Some(format!("0goAlias_{package}_{target}"))
        } else {
            type_id(target).or_else(|| match target {
                "any" => Some("interface{}".into()),
                "byte" => Some("uint8".into()),
                "rune" => Some("int32".into()),
                _ if target != token => {
                    Some(target.chars().filter(|c| !c.is_whitespace()).collect())
                }
                _ => None,
            })
        };
        if let Some(replacement) = replacement {
            expanded.push_str(&identity[copied..start]);
            expanded.push_str(&replacement);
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
    ) -> FxHashMap<u32, FxHashMap<&'a str, Vec<&'a str>>> {
        let mut result = FxHashMap::<u32, FxHashMap<&str, Vec<&str>>>::default();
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
            if !entry.contains(&rhs.trim()) {
                entry.push(rhs.trim());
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
