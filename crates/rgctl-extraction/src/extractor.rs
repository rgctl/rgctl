//! Symbol and relationship extraction

use crate::discovery::{DiscoveryConfig, FileDiscoverer};
use crate::facts_cache::{FactsCache, facts_key_for_path_hash};
use crate::graph_builder::{
    GraphBuilder, build_node_from_symbol, is_inheritance_relation, overload_disc_for_symbol,
};
use crate::usage_detector::{ConfigUsage, ConfigUsageDetector};
use rgctl_error::{Error, Result};
use rgctl_graph::code_index::hash_code;
use rgctl_graph::structural_sketch::{TokenBloom, build_token_bloom};
use rgctl_plugin_api::{ConfigKey, Relation, Symbol, SymbolType};
use rgctl_registry::LanguageRegistry;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Extracts symbols and relationships from a single file.
#[derive(Clone)]
pub struct Extractor {
    registry: Arc<LanguageRegistry>,
    /// Optional content-addressed FileFacts cache (warm discover / update).
    facts: Option<Arc<FactsCache>>,
    /// When true, workers compress source frames + Green-CST for lossless write-back.
    lossless: bool,
    /// Session / repo root used to store repo-relative paths in lossless sidecars.
    repo_root: Option<PathBuf>,
    go_module: Option<Arc<str>>,
    go_path: Option<Arc<GoPath>>,
}

type GoPathPackageCache = rustc_hash::FxHashMap<Box<str>, Option<(PathBuf, Arc<str>)>>;

/// Explicit GOPATH source roots in Go search order. Cache a directory lookup
/// (including a miss) once per imported package for concurrent file workers.
#[derive(Default)]
struct GoPath {
    roots: Vec<PathBuf>,
    packages: std::sync::RwLock<GoPathPackageCache>,
}

impl GoPath {
    fn configured() -> Option<Arc<Self>> {
        let paths = std::env::var_os("GOPATH")?;
        let roots: Vec<_> = std::env::split_paths(&paths)
            .filter(|path| path.is_absolute())
            .map(|path| path.join("src"))
            .map(|source| source.canonicalize().unwrap_or(source))
            .collect();
        (!roots.is_empty()).then(|| {
            Arc::new(Self {
                roots,
                ..Default::default()
            })
        })
    }

    fn lookup_entry(&self, import: &str) -> Option<(PathBuf, Arc<str>)> {
        if let Some(target) = self
            .packages
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(import)
        {
            return target.clone();
        }
        let path = Path::new(import);
        let entry: Option<(PathBuf, Arc<str>)> = (!import.is_empty()
            && path
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))))
        .then(|| {
            self.roots
                .iter()
                .map(|root| root.join(path))
                .find(|p| p.is_dir())
        })
        .flatten()
        .map(|dir| {
            let raw = dir.to_string_lossy().replace('\\', "/");
            let trimmed = raw.trim_start_matches("./").trim_end_matches('/');
            let normalized = Arc::<str>::from(format!("{trimmed}/"));
            (dir, normalized)
        });
        self.packages
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(import.into(), entry.clone());
        entry
    }

    fn directory(&self, import: &str) -> Option<PathBuf> {
        self.lookup_entry(import).map(|(dir, _)| dir)
    }

    fn normalized_dir_prefix(&self, import: &str) -> Option<Arc<str>> {
        self.lookup_entry(import).map(|(_, prefix)| prefix)
    }

    fn import_path(&self, dir: &Path) -> Option<String> {
        let relative = self
            .roots
            .iter()
            .find_map(|root| dir.strip_prefix(root).ok())?;
        (!relative.as_os_str().is_empty()).then(|| relative.to_string_lossy().replace('\\', "/"))
    }
}

fn go_resolution_context(root: &Path) -> (Option<Arc<str>>, Option<Arc<GoPath>>) {
    let mut module = std::fs::read_to_string(root.join("go.mod"))
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let mut fields = line.split_whitespace();
                (fields.next() == Some("module"))
                    .then(|| {
                        fields.next().map(|name| {
                            Arc::<str>::from(name.trim_matches([char::from(34), char::from(96)]))
                        })
                    })
                    .flatten()
            })
        });
    let mode = std::env::var_os("GO111MODULE");
    if mode.as_deref() == Some(std::ffi::OsStr::new("off")) {
        module = None;
    }
    let go_path = if module.is_none() && mode.as_deref() != Some(std::ffi::OsStr::new("on")) {
        GoPath::configured()
    } else {
        None
    };
    (module, go_path)
}

fn go_context_key(module: Option<&str>, search: Option<&GoPath>) -> String {
    let mut digest = blake3::Hasher::new();
    if let Some(name) = module {
        digest.update(b"module\0");
        digest.update(name.as_bytes());
    } else if let Some(path) = search {
        digest.update(b"gopath\0");
        for root in &path.roots {
            digest.update(root.as_os_str().as_encoded_bytes());
            digest.update(&[0]);
        }
    }
    digest.finalize().to_hex().to_string()
}

pub(crate) fn go_context_changed(
    root: &Path,
    key: &str,
    selected: &BTreeMap<String, Option<PathBuf>>,
) -> bool {
    let (module, search) = go_resolution_context(root);
    key != go_context_key(module.as_deref(), search.as_deref())
        || search.is_some_and(|path| {
            selected
                .iter()
                .any(|(name, expected)| path.directory(name).as_ref() != expected.as_ref())
        })
}

/// Precomputed pass-1 work for one symbol (filled on extract workers).
#[derive(Debug, Clone, Default)]
pub struct SymbolPass1Prep {
    /// BLAKE3 hex digest of the symbol body when present.
    pub code_hash: Option<String>,
    /// Token bloom for functions (when sketched).
    pub token_bloom: Option<TokenBloom>,
    /// Declaration start byte (copied from [`Symbol`] on the worker — no merge-thread work).
    pub start_byte: Option<u32>,
    /// Declaration exclusive end byte.
    pub end_byte: Option<u32>,
    /// Identifier offset relative to `start_byte`.
    pub name_rel_offset: Option<u16>,
    /// Raw identifier token length when it differs from the symbol name.
    pub name_token_len: Option<u16>,
    /// Overflow `(rel_start, len)` when `name_rel_offset` cannot fit in `u16`.
    pub name_span_overflow: Option<(u32, u32)>,
    /// Worker-precomputed deterministic node UUID (used on non-colliding spill fast path).
    pub node_id: Option<Uuid>,
    /// Worker-precomputed overload discriminator (for non-discriminated callables).
    pub overload_disc: Option<u64>,
    /// Worker-extracted `(cyclomatic, cognitive, loc)` for `HotFunctionSummary`.
    pub hot_metrics: Option<(u32, u32, u32)>,
    /// An explicit GOPATH selected the physical directory for this import.
    pub go_gopath_import: bool,
    /// Whether the built node carries the `"field"` label.
    pub is_field_label: bool,
    /// Byte range `(offset, len)` inside [`FileExtraction::encoded_nodes_arena`].
    pub encoded_node_range: Option<(u32, u32)>,
}

/// Result of extracting a single file.
#[derive(Debug, Default, Clone)]
pub struct FileExtraction {
    /// Path to the source file
    pub path: PathBuf,
    /// BLAKE3 hex of `source` (computed once on the extract worker).
    pub file_hash: Option<String>,
    /// Extracted code symbols
    pub symbols: Vec<Symbol>,
    /// Parallel to [`Self::symbols`]: hash/bloom/spill-bytes precomputed on the worker.
    pub symbol_preps: Vec<SymbolPass1Prep>,
    /// Contiguous arena of worker-pre-serialized bincode `Node` blobs (indexed by `symbol_preps`).
    pub encoded_nodes_arena: Vec<u8>,
    /// Extracted symbol relations
    pub relations: Vec<Relation>,
    /// Extracted configuration keys
    pub config_keys: Vec<ConfigKey>,
    /// Detected configuration usages in source
    pub config_usages: Vec<ConfigUsage>,
    /// Cached source bytes (avoids re-reading file during graph population)
    pub source: Vec<u8>,
    /// Out-of-line content blobs keyed by Blake3 hex (`body_ref`).
    pub content_blobs: HashMap<String, String>,
    /// Worker-compressed RGCS frame when `discover --lossless` is active.
    pub lossless_frame: Option<rgctl_graph::LosslessFrame>,
    /// Worker-built Green-CST columns when lossless is active.
    pub green_cst: Option<rgctl_graph::CstFileColumns>,
    /// Language dispatch policy captured on the extract worker (avoids merge-thread plugin lookup).
    pub dispatch_policy: Option<rgctl_plugin_api::DispatchPolicy>,
    /// Language signature matcher captured on the extract worker.
    pub signature_matcher: Option<rgctl_plugin_api::SignatureMatcher>,
    /// Binding policy captured on the extract worker for source-free merges.
    pub deferred_binding_policy: Option<rgctl_plugin_api::DeferredBindingPolicy>,
    /// File-level module namespace for relative import targets (avoids symbol smuggling).
    pub file_namespace: Option<Box<str>>,
}

/// Lightweight remainder after pass-1 graph population (symbols committed; source dropped).
#[derive(Debug, Default)]
pub struct ExtractionTail {
    /// Source file path (used to sort pass-2 application order).
    pub path: PathBuf,
    /// Relations resolved in pass 2
    pub relations: Vec<Relation>,
    /// Config usages linked in pass 2
    pub config_usages: Vec<ConfigUsage>,
}

#[derive(Debug, Default, Clone, Copy)]
struct Pass1Profile {
    symbol_processing: Duration,
    config_key_processing: Duration,
}

#[derive(Debug, Default, Clone, Copy)]
struct Pass2Profile {
    relation_resolution: Duration,
    config_usage_resolution: Duration,
}

impl Extractor {
    /// Create a new extractor backed by the given registry.
    pub fn new(registry: Arc<LanguageRegistry>) -> Self {
        Self {
            registry,
            facts: None,
            lossless: false,
            repo_root: None,
            go_module: None,
            go_path: None,
        }
    }

    /// Attach a shared FileFacts cache used to skip Tree-Sitter on cache hits.
    pub fn with_facts_cache(mut self, facts: Arc<FactsCache>) -> Self {
        self.facts = Some(facts);
        self
    }

    /// Enable worker-side Zstd frames + Green-CST for `discover --lossless`.
    pub fn with_lossless(mut self, enabled: bool) -> Self {
        self.lossless = enabled;
        self
    }

    /// Set the repo root so lossless frames / CST entries use repo-relative paths.
    pub fn with_repo_root(mut self, root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        (self.go_module, self.go_path) = go_resolution_context(&root);
        self.repo_root = Some(root);
        self
    }

    /// Search context captured for this extraction, independent of cached parser facts.
    pub fn go_context_key(&self) -> String {
        go_context_key(self.go_module.as_deref(), self.go_path.as_deref())
    }

    /// Distinct package lookups used by this extraction in explicit GOPATH mode.
    /// An unresolved import may gain an admitted directory on a later update.
    pub fn observed_go_imports(&self) -> BTreeMap<String, Option<PathBuf>> {
        self.go_path.as_ref().map_or_else(BTreeMap::new, |path| {
            path.packages
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(name, entry)| (name.to_string(), entry.as_ref().map(|(dir, _)| dir.clone())))
                .collect()
        })
    }

    /// Whether lossless sidecars are requested.
    pub fn lossless(&self) -> bool {
        self.lossless
    }

    /// Shared facts cache, if configured.
    pub fn facts_cache(&self) -> Option<&Arc<FactsCache>> {
        self.facts.as_ref()
    }

    /// Discover and extract all processable files under `root`.
    pub fn extract_repository(
        &self,
        root: &Path,
        discovery: &DiscoveryConfig,
    ) -> Result<Vec<FileExtraction>> {
        let discoverer = FileDiscoverer::with_config(Arc::clone(&self.registry), discovery.clone());
        let files = discoverer.discover(root)?;
        Ok(files
            .iter()
            .filter_map(|path| match self.extract_file(path) {
                Ok(extraction) => Some(extraction),
                Err(err) => {
                    tracing::warn!("Failed to extract {}: {}", path.display(), err);
                    None
                }
            })
            .collect())
    }

    /// Extract symbols, relations, and config references from one file.
    pub fn extract_file(&self, path: &Path) -> Result<FileExtraction> {
        self.extract_file_with_source(path, std::fs::read(path)?)
    }

    /// Same as [`Extractor::extract_file`], with the bytes supplied by the
    /// caller. `path` is still used for language detection and for the paths
    /// recorded on the returned symbols and relations, but it does not have to
    /// exist on disk.
    pub fn extract_file_with_source(&self, path: &Path, source: Vec<u8>) -> Result<FileExtraction> {
        // Single BLAKE3: hex for FileTracker, raw bytes for FactsKey.
        let digest = blake3::hash(&source);
        let file_hash = Some(digest.to_hex().to_string());
        if let Ok(plugin) = self.registry.get_plugin_for_file_with_source(path, &source) {
            let path_str = path.to_string_lossy();
            if self.lossless {
                rgctl_plugin_api::set_capture_last_tree(true);
            }
            let logical_path = self
                .repo_root
                .as_ref()
                .and_then(|root| path.strip_prefix(root).ok());
            let mut extracted = if let Some(facts) = &self.facts {
                let key = facts_key_for_path_hash(plugin.as_ref(), *digest.as_bytes(), path);
                let cached = facts.get(&key).and_then(|mut hit| {
                    let old_file = hit
                        .symbols
                        .first()
                        .map(|s| s.location.file.as_str())
                        .or_else(|| hit.relations.first().map(|r| r.location.file.as_str()));
                    if let Some(old) = old_file
                        && old != path_str.as_ref()
                    {
                        if Path::new(old).file_stem() != path.file_stem() {
                            return None;
                        }
                        let old_file = old.to_owned();
                        let new_file = path_str.to_string();
                        for sym in &mut hit.symbols {
                            if let Some(binding) = &mut sym.import_binding
                                && binding.target_file.as_deref()
                                    == Some(sym.location.file.as_str())
                            {
                                binding.target_file = Some(new_file.as_str().into());
                            }
                            sym.location.file = new_file.clone();
                        }
                        for rel in &mut hit.relations {
                            if rel.from == old_file {
                                rel.from.clone_from(&new_file);
                            }
                            if rel.to == old_file {
                                rel.to.clone_from(&new_file);
                            }
                            rel.location.file = new_file.clone();
                        }
                    }
                    Some(hit)
                });
                if let Some(cached) = cached {
                    cached
                } else {
                    let cache_module = if plugin
                        .semantics()
                        .is_some_and(|rules| rules.path_sensitive_facts)
                    {
                        logical_path
                    } else {
                        Some(Path::new("__rgctl_cache__"))
                    };
                    let fresh = plugin.extract_all_in_repo(path, cache_module, &source)?;
                    // Encode once into Arc<[u8]> — do not retain decoded trees in the cache.
                    facts.put(key, &fresh);
                    fresh
                }
            } else {
                plugin.extract_all_in_repo(path, logical_path, &source)?
            };
            if plugin.language_id() == "go" {
                for symbol in &mut extracted.symbols {
                    let Some(binding) = symbol.import_binding.as_mut() else {
                        continue;
                    };
                    let Some(import) = binding.module.as_deref() else {
                        continue;
                    };
                    let target = self
                        .go_module
                        .as_deref()
                        .zip(self.repo_root.as_ref())
                        .and_then(|(module, root)| {
                            let relative = import.strip_prefix(module)?;
                            (relative.is_empty() || relative.starts_with('/')).then(|| {
                                let dir = root.join(relative.trim_start_matches('/'));
                                let raw = dir.to_string_lossy().replace('\\', "/");
                                let trimmed = raw.trim_start_matches("./").trim_end_matches('/');
                                format!("{trimmed}/").into_boxed_str()
                            })
                        })
                        .or_else(|| {
                            self.go_path
                                .as_ref()?
                                .normalized_dir_prefix(import)
                                .map(|s| s.as_ref().into())
                        });
                    if let Some(dir) = target {
                        binding.target_file = Some(dir);
                    }
                }
            }
            rgctl_plugin_helpers::qualified_names::qualify_in_repo(
                plugin.language_id(),
                logical_path.unwrap_or(path),
                &mut extracted,
            );
            let file_namespace: Option<Box<str>> = matches!(
                plugin.language_id(),
                "javascript" | "typescript" | "python" | "dart" | "go"
            )
            .then(|| extracted.file_namespace.as_deref().map(Box::<str>::from))
            .flatten();
            if let Some(namespace) = file_namespace.as_deref()
                && let Some(symbol) = extracted
                    .symbols
                    .iter_mut()
                    .find(|symbol| symbol.import_binding.is_none())
            {
                if plugin.language_id() == "go" {
                    symbol.language = Some("go".into());
                }
                // Carry the existing per-file qualification context once, not
                // one duplicate namespace allocation for every declaration.
                symbol
                    .resolution_namespace
                    .get_or_insert_with(|| namespace.into());
            }
            let rules = plugin.semantics();
            let dispatch_policy = rules.map(|r| r.dispatch_policy);
            let signature_matcher = rules.and_then(|r| r.signature_matcher);
            let config_usages = ConfigUsageDetector::detect(plugin.language_id(), &source, path);
            let (symbol_preps, encoded_nodes_arena) = prepare_symbol_pass1(
                &source,
                &extracted.symbols,
                self.go_path.is_some() && plugin.language_id() == "go",
            );
            let (lossless_frame, green_cst) =
                self.maybe_lossless_sidecars(path, &source, *digest.as_bytes(), plugin.as_ref())?;
            return Ok(FileExtraction {
                path: path.to_path_buf(),
                file_hash,
                symbols: extracted.symbols,
                symbol_preps,
                encoded_nodes_arena,
                relations: extracted.relations,
                config_keys: Vec::new(),
                config_usages,
                source,
                content_blobs: extracted.content_blobs,
                lossless_frame,
                green_cst,
                dispatch_policy,
                signature_matcher,
                deferred_binding_policy: plugin.deferred_binding_policy(),
                file_namespace,
            });
        }

        // Manifests: Dependency extractors (section 3).
        if self.registry.is_manifest_file(path) {
            let (symbols, relations) = crate::manifests::extract_manifest(path, &source);
            let (symbol_preps, encoded_nodes_arena) =
                prepare_symbol_pass1(&source, &symbols, false);
            return Ok(FileExtraction {
                path: path.to_path_buf(),
                file_hash,
                symbols,
                symbol_preps,
                encoded_nodes_arena,
                relations,
                config_keys: Vec::new(),
                config_usages: Vec::new(),
                source,
                content_blobs: HashMap::new(),
                lossless_frame: None,
                green_cst: None,
                dispatch_policy: None,
                signature_matcher: None,
                deferred_binding_policy: None,
                file_namespace: None,
            });
        }

        if let Ok(config_plugin) = self.registry.get_config_plugin_for_file(path) {
            let config_keys = config_plugin.extract_config_keys(path, &source)?;
            return Ok(FileExtraction {
                path: path.to_path_buf(),
                file_hash,
                symbols: Vec::new(),
                symbol_preps: Vec::new(),
                encoded_nodes_arena: Vec::new(),
                relations: Vec::new(),
                config_keys,
                config_usages: Vec::new(),
                source,
                content_blobs: HashMap::new(),
                lossless_frame: None,
                green_cst: None,
                dispatch_policy: None,
                signature_matcher: None,
                deferred_binding_policy: None,
                file_namespace: None,
            });
        }

        Err(Error::UnsupportedLanguage(
            path.to_string_lossy().to_string(),
        ))
    }

    fn maybe_lossless_sidecars(
        &self,
        path: &Path,
        source: &[u8],
        blake3_hash: [u8; 32],
        plugin: &dyn rgctl_plugin_api::LanguagePlugin,
    ) -> Result<(
        Option<rgctl_graph::LosslessFrame>,
        Option<rgctl_graph::CstFileColumns>,
    )> {
        if !self.lossless {
            return Ok((None, None));
        }
        let rel = repo_relative_path(self.repo_root.as_deref(), path);
        let frame =
            rgctl_graph::LosslessFrame::from_source_with_hash(rel.clone(), source, blake3_hash)
                .map_err(|e| Error::Other(e.to_string()))?;
        let captured_tree = rgctl_plugin_api::take_last_parsed_tree(source);
        let green_cst = if let Some(grammar) = plugin.grammar() {
            let tree_opt = match captured_tree {
                Some(tree) => Some(tree),
                None => rgctl_plugin_helpers::parse_source(source, path, grammar).ok(),
            };
            if let Some(tree) = tree_opt {
                let mut builder = rgctl_plugin_helpers::GreenCstFileBuilder::with_capacity(256);
                let mut has_error = false;
                builder.walk_tree(tree.root_node(), |_, _, node| {
                    if node.is_error() || node.is_missing() {
                        has_error = true;
                    }
                });
                Some(rgctl_graph::CstFileColumns {
                    file_path: rel,
                    lang_id: 0,
                    flags: u8::from(has_error),
                    bp_bits: builder.bp_bits,
                    bp_bit_len: builder.bp_bit_len,
                    kind_ids: builder.kind_ids,
                    rel_delta_and_width: builder.rel_delta_and_width,
                    graph_anchors: builder.graph_anchors,
                })
            } else {
                None
            }
        } else {
            None
        };
        Ok((Some(frame), green_cst))
    }

    /// Pass 1 for one file: add symbols/config keys, then drop source from memory.
    pub fn populate_pass1(
        &self,
        extraction: &mut FileExtraction,
        builder: &mut GraphBuilder,
    ) -> Result<ExtractionTail> {
        let (tail, _profile) = self.populate_pass1_profiled(extraction, builder)?;
        Ok(tail)
    }

    fn populate_pass1_profiled(
        &self,
        extraction: &mut FileExtraction,
        builder: &mut GraphBuilder,
    ) -> Result<(ExtractionTail, Pass1Profile)> {
        use std::time::Instant;

        let mut profile = Pass1Profile::default();
        builder.begin_file_batch(&extraction.path);
        let path_lossy = extraction.path.to_string_lossy();
        if let Some(policy) = extraction.dispatch_policy {
            builder.register_dispatch_policy(&path_lossy, policy);
        }
        if let Some(matcher) = extraction.signature_matcher {
            builder.register_signature_matcher(&path_lossy, matcher);
        }
        if let Some(policy) = extraction.deferred_binding_policy {
            builder.register_deferred_binding_policy(&path_lossy, policy);
        }
        if let Some(namespace) = extraction.file_namespace.take() {
            builder.register_file_namespace(&path_lossy, namespace);
        }
        if extraction.dispatch_policy.is_none()
            && extraction.signature_matcher.is_none()
            && let Ok(plugin) = self
                .registry
                .get_plugin_for_file_with_source(Path::new(&extraction.path), &extraction.source)
            && let Some(rules) = plugin.semantics()
        {
            builder.register_dispatch_policy(&path_lossy, rules.dispatch_policy);
            if let Some(matcher) = rules.signature_matcher {
                builder.register_signature_matcher(&path_lossy, matcher);
            }
        }
        drop(path_lossy);

        let go_import_path = (extraction.path.extension().is_some_and(|ext| ext == "go"))
            .then(|| {
                let dir = extraction.path.parent()?;
                if let Some((module, root)) = self.go_module.as_deref().zip(self.repo_root.as_ref())
                {
                    let relative = dir
                        .strip_prefix(root)
                        .ok()?
                        .to_string_lossy()
                        .replace('\\', "/");
                    return Some(if relative.is_empty() {
                        module.to_owned()
                    } else {
                        format!("{module}/{relative}")
                    });
                }
                self.go_path.as_ref()?.import_path(dir)
            })
            .flatten();
        let file_id = builder.ensure_source_file(
            &extraction.path,
            (!extraction.source.is_empty()).then_some(extraction.source.as_slice()),
            go_import_path,
            self.go_path.is_some(),
        );
        builder.merge_content_blobs(&extraction.content_blobs);

        if !extraction.symbols.is_empty() {
            let symbol_start = Instant::now();
            let use_preps = extraction.symbol_preps.len() == extraction.symbols.len();
            if use_preps {
                let encoded_arena = (!extraction.encoded_nodes_arena.is_empty())
                    .then_some(extraction.encoded_nodes_arena.as_slice());
                for (symbol, prep) in extraction
                    .symbols
                    .iter_mut()
                    .zip(extraction.symbol_preps.iter())
                {
                    let sig = symbol.callable_signature.take();
                    builder.add_symbol_with_prep_encoded(
                        symbol,
                        file_id,
                        None,
                        Some(prep),
                        encoded_arena,
                        sig,
                    );
                }
            } else {
                let source =
                    (!extraction.source.is_empty()).then_some(extraction.source.as_slice());
                let line_offsets = source.map(line_start_offsets);
                for symbol in &mut extraction.symbols {
                    let body = source.and_then(|bytes| {
                        let offsets = line_offsets.as_ref()?;
                        symbol_body_from_source(bytes, offsets, symbol)
                    });
                    let sig = symbol.callable_signature.take();
                    builder.add_symbol_with_prep_encoded(symbol, file_id, body, None, None, sig);
                }
            }
            profile.symbol_processing += symbol_start.elapsed();
        }

        if !extraction.config_keys.is_empty() {
            let config_key_start = Instant::now();
            for key in &extraction.config_keys {
                builder.add_config_key(key, file_id);
            }
            profile.config_key_processing += config_key_start.elapsed();
        }

        extraction.content_blobs.clear();
        extraction.source.clear();
        extraction.symbols.clear();
        extraction.symbol_preps.clear();
        extraction.encoded_nodes_arena.clear();
        extraction.config_keys.clear();
        builder.end_file_batch();

        Ok((
            ExtractionTail {
                path: extraction.path.clone(),
                relations: std::mem::take(&mut extraction.relations),
                config_usages: std::mem::take(&mut extraction.config_usages),
            },
            profile,
        ))
    }

    /// Pass 2: resolve relations and config usages (requires [`GraphBuilder::build_resolution_indexes`]).
    ///
    /// Tails are applied in stable path order so parallel extract completion order
    /// cannot change which relations see mid-pass stubs first (#125).
    pub fn populate_pass2(
        &self,
        tails: &[ExtractionTail],
        builder: &mut GraphBuilder,
    ) -> Result<()> {
        let _ = self.populate_pass2_profiled(tails, builder)?;
        Ok(())
    }

    fn populate_pass2_profiled(
        &self,
        tails: &[ExtractionTail],
        builder: &mut GraphBuilder,
    ) -> Result<Pass2Profile> {
        use crate::graph_builder::{NonInheritancePlan, Pass2WorkerScratch};
        use rayon::prelude::*;
        use std::time::Instant;

        let mut ordered: Vec<&ExtractionTail> = tails.iter().collect();
        ordered.sort_by(|a, b| a.path.cmp(&b.path));

        let mut profile = Pass2Profile::default();
        // Inheritance first so MRO resolve can see Extends/Implements before Calls.
        for tail in &ordered {
            if tail.relations.is_empty() {
                continue;
            }
            let relation_start = Instant::now();
            for relation in &tail.relations {
                if is_inheritance_relation(relation.relation_type) {
                    builder.add_relation(relation)?;
                }
            }
            profile.relation_resolution += relation_start.elapsed();
        }
        builder.warm_mro_cache();

        let non_inh_total: usize = ordered
            .iter()
            .map(|t| {
                t.relations
                    .iter()
                    .filter(|r| !is_inheritance_relation(r.relation_type))
                    .count()
            })
            .sum();

        let mut runtime_stub_qns = rustc_hash::FxHashSet::default();
        let num_threads = rayon::current_num_threads();
        if num_threads > 1 && non_inh_total >= 1024 {
            let relation_start = Instant::now();
            let target_chunks = (num_threads * 4).max(4);
            let per_chunk = (non_inh_total / target_chunks).max(256);
            let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(target_chunks + 1);
            let mut chunk_start = 0usize;
            let mut acc = 0usize;
            for (idx, tail) in ordered.iter().enumerate() {
                acc += tail.relations.len();
                if acc >= per_chunk {
                    ranges.push((chunk_start, idx + 1));
                    chunk_start = idx + 1;
                    acc = 0;
                }
            }
            if chunk_start < ordered.len() {
                ranges.push((chunk_start, ordered.len()));
            }

            let builder_ref: &GraphBuilder = &*builder;
            let chunk_plans: Vec<Vec<NonInheritancePlan>> = ranges
                .par_iter()
                .map(|&(start, end)| {
                    let mut scratch = Pass2WorkerScratch::default();
                    let cap: usize = ordered[start..end].iter().map(|t| t.relations.len()).sum();
                    let mut plans = Vec::with_capacity(cap);
                    for tail in &ordered[start..end] {
                        for relation in &tail.relations {
                            if !is_inheritance_relation(relation.relation_type) {
                                plans.push(
                                    builder_ref
                                        .resolve_non_inheritance_relation(relation, &mut scratch),
                                );
                            }
                        }
                    }
                    plans
                })
                .collect();

            for ((start, end), plans) in ranges.into_iter().zip(chunk_plans) {
                let mut plan_iter = plans.into_iter();
                for tail in &ordered[start..end] {
                    for relation in &tail.relations {
                        if !is_inheritance_relation(relation.relation_type)
                            && let Some(plan) = plan_iter.next()
                        {
                            builder.apply_non_inheritance_plan(
                                relation,
                                plan,
                                &mut runtime_stub_qns,
                            )?;
                        }
                    }
                }
            }
            profile.relation_resolution += relation_start.elapsed();

            for tail in &ordered {
                if !tail.config_usages.is_empty() {
                    let config_usage_start = Instant::now();
                    for usage in &tail.config_usages {
                        builder.link_config_usage(
                            &usage.file,
                            usage.line,
                            &usage.key,
                            usage.usage_type,
                        );
                    }
                    profile.config_usage_resolution += config_usage_start.elapsed();
                }
            }
        } else {
            let mut scratch = Pass2WorkerScratch::default();
            for tail in &ordered {
                if !tail.relations.is_empty() {
                    let relation_start = Instant::now();
                    for relation in &tail.relations {
                        if !is_inheritance_relation(relation.relation_type) {
                            let plan =
                                builder.resolve_non_inheritance_relation(relation, &mut scratch);
                            builder.apply_non_inheritance_plan(
                                relation,
                                plan,
                                &mut runtime_stub_qns,
                            )?;
                        }
                    }
                    profile.relation_resolution += relation_start.elapsed();
                }

                if !tail.config_usages.is_empty() {
                    let config_usage_start = Instant::now();
                    for usage in &tail.config_usages {
                        builder.link_config_usage(
                            &usage.file,
                            usage.line,
                            &usage.key,
                            usage.usage_type,
                        );
                    }
                    profile.config_usage_resolution += config_usage_start.elapsed();
                }
            }
        }

        builder.emit_mro_overrides();
        Ok(profile)
    }

    /// Merge extracted files into a graph builder.
    pub fn populate_graph(
        &self,
        extractions: &[FileExtraction],
        builder: &mut GraphBuilder,
    ) -> Result<()> {
        use std::time::Instant;
        use tracing::info;

        let total_start = Instant::now();
        let file_count = extractions.len();
        let total_symbols: usize = extractions.iter().map(|e| e.symbols.len()).sum();
        let total_relations: usize = extractions.iter().map(|e| e.relations.len()).sum();
        let total_config_keys: usize = extractions.iter().map(|e| e.config_keys.len()).sum();
        let total_config_usages: usize = extractions.iter().map(|e| e.config_usages.len()).sum();

        info!(
            file_count,
            total_symbols,
            total_relations,
            total_config_keys,
            total_config_usages,
            "populate_graph starting"
        );

        let file_io_time = std::time::Duration::ZERO;
        let mut symbol_time = std::time::Duration::ZERO;
        let mut relation_time = std::time::Duration::ZERO;
        let mut config_key_time = std::time::Duration::ZERO;
        let mut config_usage_time = std::time::Duration::ZERO;

        let mut tails = Vec::with_capacity(file_count);
        for extraction in extractions {
            let mut owned = extraction.clone();
            let (tail, pass1_profile) = self.populate_pass1_profiled(&mut owned, builder)?;
            symbol_time += pass1_profile.symbol_processing;
            config_key_time += pass1_profile.config_key_processing;
            tails.push(tail);
        }

        builder.build_resolution_indexes();

        let pass2_profile = self.populate_pass2_profiled(&tails, builder)?;
        relation_time += pass2_profile.relation_resolution;
        config_usage_time += pass2_profile.config_usage_resolution;

        let total_elapsed = total_start.elapsed();
        info!(
            elapsed_total_secs = total_elapsed.as_secs_f64(),
            file_io_secs = file_io_time.as_secs_f64(),
            symbol_processing_secs = symbol_time.as_secs_f64(),
            relation_resolution_secs = relation_time.as_secs_f64(),
            config_key_secs = config_key_time.as_secs_f64(),
            config_usage_secs = config_usage_time.as_secs_f64(),
            "populate_graph complete"
        );

        builder.log_resolution_stats();

        Ok(())
    }
}

fn line_start_offsets(source: &[u8]) -> Vec<usize> {
    let mut offsets = Vec::with_capacity(source.len() / 32 + 1);
    offsets.push(0);
    for (i, &b) in source.iter().enumerate() {
        if b == b'\n' {
            offsets.push(i + 1);
        }
    }
    offsets
}

fn symbol_body_from_source<'a>(
    source: &'a [u8],
    line_offsets: &[usize],
    symbol: &Symbol,
) -> Option<&'a str> {
    // Shared callable extraction opts into exact-byte hashing. Other plugins'
    // scalar writeback ranges must not change their existing line-based hashes.
    let exact_body = symbol.package_initializer
        || symbol.callable_role_str().is_some()
        || symbol.identity_discriminator_str().is_some();
    if exact_body && let (Some(start), Some(end)) = (symbol.start_byte, symbol.end_byte) {
        return std::str::from_utf8(source.get(start as usize..end as usize)?)
            .ok()
            .filter(|body| !body.is_empty());
    }
    let start = symbol.location.start_line.saturating_sub(1);
    let end_line = symbol.location.end_line.max(symbol.location.start_line);
    if start >= line_offsets.len() {
        return None;
    }
    let start_byte = line_offsets[start];
    let end_byte = if end_line < line_offsets.len() {
        line_offsets[end_line]
    } else {
        source.len()
    };
    let slice = source.get(start_byte..end_byte)?;
    let text = std::str::from_utf8(slice).ok()?.trim_end_matches('\n');
    if text.is_empty() { None } else { Some(text) }
}

/// Repo-relative POSIX path for lossless sidecar keys (falls back to the input path).
fn repo_relative_path(repo_root: Option<&Path>, path: &Path) -> String {
    let rel = match repo_root {
        Some(root) => path.strip_prefix(root).unwrap_or(path).to_path_buf(),
        None => path.to_path_buf(),
    };
    rgctl_graph::normalize_path_str(&rel.to_string_lossy()).into_owned()
}

fn prepare_symbol_pass1(
    source: &[u8],
    symbols: &[Symbol],
    go_gopath: bool,
) -> (Vec<SymbolPass1Prep>, Vec<u8>) {
    if symbols.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let offsets = line_start_offsets(source);
    let mut preps = Vec::with_capacity(symbols.len());
    let mut arena = Vec::with_capacity(symbols.len().saturating_mul(192));
    for symbol in symbols {
        let semantic_tags = symbol
            .metadata
            .get("semantic_tags")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let is_callable = matches!(
            symbol.symbol_type,
            SymbolType::Function | SymbolType::Method
        );
        let is_tagged_type = matches!(
            symbol.symbol_type,
            SymbolType::Class | SymbolType::Struct | SymbolType::Interface
        ) && semantic_tags.is_some();
        // Hash + bloom for callables; also bloom tagged Class/Struct/Interface so
        // framework vocab participates in keyword sketches (no body hash for types).
        let (code_hash, token_bloom) = if is_callable || is_tagged_type {
            let body = if is_callable {
                symbol_body_from_source(source, &offsets, symbol)
            } else {
                None
            };
            let code_hash = body.map(hash_code);
            let token_bloom = Some(build_token_bloom(
                &symbol.name,
                symbol.qualified_name.as_deref(),
                symbol.signature.as_deref(),
                body,
                semantic_tags,
            ));
            (code_hash, token_bloom)
        } else if symbol.package_initializer {
            (
                symbol_body_from_source(source, &offsets, symbol).map(hash_code),
                None,
            )
        } else {
            (None, None)
        };

        let metrics = rgctl_plugin_api::complexity_from_metadata(symbol);
        let hot_metrics = is_callable.then(|| {
            let cyclomatic = metrics.as_ref().map_or(1, |m| m.cyclomatic) as u32;
            let cognitive = metrics
                .as_ref()
                .map_or(cyclomatic as usize, |m| m.cognitive) as u32;
            let loc = metrics.as_ref().map_or(0, |m| m.loc) as u32;
            (cyclomatic, cognitive, loc)
        });
        let has_disc = symbol
            .identity_discriminator_str()
            .is_some_and(|v| !v.is_empty());
        let overload_disc = (is_callable && !has_disc).then(|| overload_disc_for_symbol(symbol));

        let mut prep = SymbolPass1Prep {
            go_gopath_import: go_gopath && symbol.import_binding.is_some(),
            code_hash: code_hash.clone(),
            token_bloom,
            start_byte: symbol.start_byte,
            end_byte: symbol.end_byte,
            name_rel_offset: symbol.name_rel_offset,
            name_token_len: symbol.name_token_len,
            name_span_overflow: symbol.name_span_overflow,
            node_id: None,
            overload_disc,
            hot_metrics,
            is_field_label: false,
            encoded_node_range: None,
        };
        let node =
            build_node_from_symbol(symbol, None, None, code_hash, Some(&prep), metrics.as_ref());
        prep.node_id = Some(node.id);
        prep.is_field_label = node.has_label("field");
        let start = arena.len();
        if bincode::serialize_into(&mut arena, &node).is_ok() {
            let len = arena.len() - start;
            if let (Ok(off), Ok(l)) = (u32::try_from(start), u32::try_from(len)) {
                prep.encoded_node_range = Some((off, l));
            } else {
                arena.truncate(start);
            }
        } else {
            arena.truncate(start);
        }
        preps.push(prep);
    }
    (preps, arena)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;
    use tempfile::TempDir;

    #[test]
    fn callable_body_selection_uses_scalar_spans_and_legacy_line_fallback() {
        let source = b"fn first() {} fn second() {}\nfn legacy() {}\n";
        let mut symbol = Symbol {
            name: "second".into(),
            symbol_type: SymbolType::Function,
            start_byte: Some(14),
            end_byte: Some(28),
            // Stale duplicate metadata must never override the typed source span.
            metadata: serde_json::json!({"callable_role":"implementation","source_start_byte":0,"source_end_byte":13}),
            ..Default::default()
        };
        let offsets = line_start_offsets(source);
        assert_eq!(
            symbol_body_from_source(source, &offsets, &symbol),
            Some("fn second() {}")
        );
        symbol.start_byte = None;
        symbol.end_byte = None;
        symbol.location.start_line = 2;
        symbol.location.end_line = 2;
        assert_eq!(
            symbol_body_from_source(source, &offsets, &symbol),
            Some("fn legacy() {}")
        );
        // Writeback spans alone do not opt older extraction paths into exact hashing.
        symbol.start_byte = Some(14);
        symbol.end_byte = Some(28);
        symbol.metadata = serde_json::json!({});
        assert_eq!(
            symbol_body_from_source(source, &offsets, &symbol),
            Some("fn legacy() {}")
        );
    }

    #[test]
    fn test_extract_rust_file() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("main.rs");
        fs::write(&path, "fn hello() {}\nfn world() {}\n").unwrap();

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let result = extractor.extract_file(&path).unwrap();

        assert_eq!(result.symbols.len(), 2);
        assert!(result.symbols.iter().any(|s| s.name == "hello"));
    }

    #[test]
    fn test_extract_yaml_config() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.yaml");
        fs::write(&path, "server:\n  port: 8080\n").unwrap();

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let result = extractor.extract_file(&path).unwrap();

        assert!(
            result
                .config_keys
                .iter()
                .any(|k| k.key_path == "server.port")
        );
    }

    #[test]
    fn ruby_include_extends_populates_graph() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../rgctl-tests/ecommerce-ruby/lib/order_dto.rb");
        if !path.is_file() {
            return;
        }
        let registry = std::sync::Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let extraction = extractor.extract_file(&path).expect("extract");
        assert!(
            extraction
                .relations
                .iter()
                .any(|r| r.relation_type == rgctl_plugin_api::RelationType::Extends)
        );
        let mut builder = GraphBuilder::new();
        extractor
            .populate_graph(&[extraction], &mut builder)
            .expect("populate");
        let (_, edges) = builder.into_graph();
        assert!(
            edges
                .iter()
                .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::Extends),
            "expected Extends edge for include Trackable"
        );
    }

    #[test]
    fn test_populate_graph_ruby_ecommerce_calls() {
        use crate::discovery::DiscoveryConfig;
        use std::path::Path;

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../rgctl-tests/ecommerce-ruby");
        if !root.is_dir() {
            return;
        }
        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let mut discovery = DiscoveryConfig::default();
        discovery.languages = Some(vec!["ruby".to_string()]);
        let extractions = extractor
            .extract_repository(&root, &discovery)
            .expect("extract");
        let call_rels = extractions
            .iter()
            .flat_map(|e| e.relations.iter())
            .filter(|r| r.relation_type == rgctl_plugin_api::RelationType::Calls)
            .count();
        assert!(call_rels > 0, "plugin should emit Calls relations");
        let extend_rels = extractions
            .iter()
            .flat_map(|e| e.relations.iter())
            .filter(|r| r.relation_type == rgctl_plugin_api::RelationType::Extends)
            .count();
        assert!(extend_rels > 0, "plugin should emit Extends relations");
        let mut builder = GraphBuilder::new();
        extractor
            .populate_graph(&extractions, &mut builder)
            .expect("populate");
        assert!(
            builder.edge_count() > call_rels,
            "expected graph edges including resolved Calls (edges={}, call_rels={})",
            builder.edge_count(),
            call_rels
        );

        let spill_dir = tempfile::TempDir::new().unwrap();
        let mut spill_builder = GraphBuilder::with_spill(spill_dir.path()).expect("spill");
        let extractions2 = extractor
            .extract_repository(&root, &discovery)
            .expect("extract2");
        let mut tails = Vec::new();
        for mut ex in extractions2 {
            tails.push(
                extractor
                    .populate_pass1(&mut ex, &mut spill_builder)
                    .expect("pass1"),
            );
        }
        spill_builder.build_resolution_indexes();
        extractor
            .populate_pass2(&tails, &mut spill_builder)
            .expect("pass2");
        assert!(
            spill_builder.edge_count() > call_rels + extend_rels,
            "spill path should retain Calls/Extends (edges={})",
            spill_builder.edge_count()
        );
    }

    #[test]
    fn test_populate_graph() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("lib.rs");
        fs::write(&path, "pub fn add(a: i32, b: i32) -> i32 { a + b }\n").unwrap();

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let extraction = extractor.extract_file(&path).unwrap();

        let mut builder = GraphBuilder::new();
        extractor
            .populate_graph(&[extraction], &mut builder)
            .unwrap();

        assert!(builder.node_count() >= 2);
        assert!(builder.edge_count() >= 2);
    }

    #[test]
    fn test_extract_markdown_headings_and_relations() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("docs/guide.md");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, "# Checkout Flow\n\n## Cart\n\n[ADR](./adr.md)\n").unwrap();
        let adr = temp.path().join("docs/adr.md");
        fs::write(&adr, "# Payments\n").unwrap();

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let extraction = extractor.extract_file(&path).unwrap();

        let expected_qn = format!("{}#checkout-flow", path.to_string_lossy());
        assert!(
            extraction.symbols.iter().any(|s| s.name == "Checkout Flow"
                && s.qualified_name.as_deref() == Some(expected_qn.as_str())),
            "heading symbol"
        );
        assert!(
            extraction
                .relations
                .iter()
                .any(|r| { r.relation_type == rgctl_plugin_api::RelationType::Defines }),
            "Defines relation"
        );
        assert!(
            extraction
                .relations
                .iter()
                .any(|r| { r.relation_type == rgctl_plugin_api::RelationType::References }),
            "References relation"
        );
    }

    #[test]
    fn extract_file_with_source_needs_no_file_on_disk() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("absent/lib.rs");
        assert!(!path.exists(), "path must not exist on disk");

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let extraction = extractor
            .extract_file_with_source(
                &path,
                b"pub fn add(a: i32, b: i32) -> i32 { a + b }\n".to_vec(),
            )
            .unwrap();

        assert!(
            extraction.symbols.iter().any(|s| s.name == "add"),
            "symbol from caller-supplied bytes"
        );
        assert_eq!(extraction.path, path);
    }

    #[test]
    fn profiling_keeps_empty_buckets_zero() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("lib.rs");
        fs::write(&path, "pub fn add(a: i32, b: i32) -> i32 { a + b }\n").unwrap();

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let mut extraction = extractor.extract_file(&path).unwrap();
        let mut builder = GraphBuilder::new();

        let (tail, pass1) = extractor
            .populate_pass1_profiled(&mut extraction, &mut builder)
            .unwrap();
        assert_eq!(pass1.config_key_processing, Duration::ZERO);

        builder.build_resolution_indexes();
        let pass2 = extractor
            .populate_pass2_profiled(&[tail], &mut builder)
            .unwrap();
        assert_eq!(pass2.config_usage_resolution, Duration::ZERO);
    }

    #[test]
    fn maven_pom_emits_dependency_and_depends_on() {
        let temp = TempDir::new().unwrap();
        let pom = temp.path().join("pom.xml");
        fs::write(
            &pom,
            r#"<project>
  <dependencies>
    <dependency>
      <groupId>io.quarkus</groupId>
      <artifactId>quarkus-core</artifactId>
      <version>2.16.12.Final</version>
    </dependency>
  </dependencies>
</project>"#,
        )
        .unwrap();

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let mut extraction = extractor.extract_file(&pom).unwrap();
        assert!(
            extraction
                .symbols
                .iter()
                .any(|s| s.name == "io.quarkus:quarkus-core"
                    && s.symbol_type == rgctl_plugin_api::SymbolType::Dependency)
        );

        let mut builder = GraphBuilder::new();
        let tail = extractor
            .populate_pass1(&mut extraction, &mut builder)
            .unwrap();
        builder.build_resolution_indexes();
        extractor.populate_pass2(&[tail], &mut builder).unwrap();

        let (nodes, edges) = builder.into_graph();
        assert!(
            nodes
                .iter()
                .any(|n| n.node_type == rgctl_graph::schema::NodeType::Dependency
                    && n.name == "io.quarkus:quarkus-core")
        );
        assert!(
            edges
                .iter()
                .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::DependsOn)
        );
    }

    #[test]
    fn java_value_links_uses_config_to_properties() {
        let temp = TempDir::new().unwrap();
        let props = temp.path().join("application.properties");
        let java = temp.path().join("App.java");
        fs::write(&props, "app.jwt.secret=change-me\n").unwrap();
        fs::write(
            &java,
            "class App {\n  @Value(\"${app.jwt.secret}\")\n  String secret;\n}\n",
        )
        .unwrap();

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let mut props_ex = extractor.extract_file(&props).unwrap();
        let mut java_ex = extractor.extract_file(&java).unwrap();
        assert!(
            java_ex
                .config_usages
                .iter()
                .any(|u| u.key == "app.jwt.secret")
        );

        let mut builder = GraphBuilder::new();
        let t1 = extractor
            .populate_pass1(&mut props_ex, &mut builder)
            .unwrap();
        let t2 = extractor
            .populate_pass1(&mut java_ex, &mut builder)
            .unwrap();
        builder.build_resolution_indexes();
        extractor.populate_pass2(&[t1, t2], &mut builder).unwrap();

        let (_nodes, edges) = builder.into_graph();
        assert!(
            edges
                .iter()
                .any(|e| e.edge_type == rgctl_graph::schema::EdgeType::UsesConfig),
            "expected UsesConfig from Java @Value to properties key"
        );
    }
}
