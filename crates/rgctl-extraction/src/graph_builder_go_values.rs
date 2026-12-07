//! Go source identities used during structural dispatch resolution.
use super::{GraphBuilder, Uuid};
use rgctl_plugin_api::Relation;

impl GraphBuilder {
    pub(super) fn resolve_go_aliases(&mut self) {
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
