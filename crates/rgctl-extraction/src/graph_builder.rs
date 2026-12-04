//! Maps extracted symbols and relations into graph nodes and edges.

use crate::extractor::SymbolPass1Prep;
use crate::parked_relations::ParkedRelationRecord;
use rgctl_error::{Error, Result};
use rgctl_graph::code_index::{CodeIndex, hash_code};
use rgctl_graph::content_store::{ContentStore, INLINE_BODY_MAX_BYTES, hash_bytes};
use rgctl_graph::migration::graph_parameter_from_plugin;
use rgctl_graph::normalize_path_str;
use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
use rgctl_graph::segmented_spill::{FinishedSpill, SegmentedSpill};
use rgctl_graph::structural_sketch::build_token_bloom;
use rgctl_plugin_api::{ComplexityMetrics, ConfigKey, Relation, RelationType, Symbol, SymbolType};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use std::borrow::{Borrow, Cow};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

#[path = "graph_builder_imports.rs"]
mod imports;
use imports::RegisteredImport;
#[path = "graph_builder_calls.rs"]
mod calls;
#[path = "graph_builder_dispatch.rs"]
mod dispatch;
#[path = "graph_builder_import_identity.rs"]
mod import_identity;
#[path = "graph_builder_includes.rs"]
mod includes;

fn is_puppet_class_relation(relation: &Relation) -> bool {
    matches!(
        relation.relation_type,
        RelationType::IncludesClass | RelationType::InheritsClass
    ) && (relation.language_str() == Some("puppet")
        || relation
            .to_type_hint
            .as_deref()
            .is_some_and(|hint| hint.eq_ignore_ascii_case("puppetclass")))
}

trait SymbolIndexLookup {
    fn key_parts(&self) -> (u32, &str, NodeType);
}

impl SymbolIndexLookup for (u32, Box<str>, NodeType) {
    #[inline]
    fn key_parts(&self) -> (u32, &str, NodeType) {
        (self.0, &self.1, self.2)
    }
}

impl SymbolIndexLookup for (u32, &str, NodeType) {
    #[inline]
    fn key_parts(&self) -> (u32, &str, NodeType) {
        (self.0, self.1, self.2)
    }
}

impl PartialEq for dyn SymbolIndexLookup + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.key_parts() == other.key_parts()
    }
}

impl Eq for dyn SymbolIndexLookup + '_ {}

impl Hash for dyn SymbolIndexLookup + '_ {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key_parts().hash(state);
    }
}

impl<'a> Borrow<dyn SymbolIndexLookup + 'a> for (u32, Box<str>, NodeType) {
    #[inline]
    fn borrow(&self) -> &(dyn SymbolIndexLookup + 'a) {
        self
    }
}

/// Borrowed canonical identity columns, also available without decoding worker spill bytes.
#[derive(Clone, Copy)]
struct SymbolNodeParts<'a> {
    id: Uuid,
    node_type: NodeType,
    name: &'a str,
    qualified_name: Option<&'a str>,
    visibility: rgctl_plugin_api::SymbolVisibility,
}

impl<'a> SymbolNodeParts<'a> {
    fn from_symbol(symbol: &'a Symbol, id: Uuid) -> Self {
        Self {
            id,
            node_type: symbol_type_to_node_type(symbol.symbol_type),
            name: canonical_symbol_name(symbol),
            qualified_name: canonical_symbol_qualified_name(symbol, None),
            visibility: derive_symbol_visibility(symbol),
        }
    }

    fn from_node(node: &'a Node) -> Self {
        Self {
            id: node.id,
            node_type: node.node_type,
            name: &node.name,
            qualified_name: node.qualified_name.as_deref(),
            visibility: node.visibility,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SourceOwnerSpan {
    file: u32,
    start: (usize, usize),
    end: (usize, usize),
}

#[derive(Debug, Clone, Copy)]
struct LineSpan {
    start: usize,
    end: usize,
    id: Uuid,
}

#[derive(Debug, Clone)]
struct OverloadedCallableSpan {
    base_qn: String,
    bare_name: String,
    span: LineSpan,
}

/// Lightweight hot summary emitted per unique `NodeType::Function` during Pass 1/2 so
/// post-index analytics (`complexity`, `structural_sketch`, `blast_query`) avoid deserializing
/// cold `NodeExtension` blobs on default `discover`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotFunctionSummary {
    pub id: Uuid,
    pub cyclomatic: u32,
    pub cognitive: u32,
    pub loc: u32,
    pub token_bloom: Option<[u64; 4]>,
}

/// Thread-local / per-chunk read-only memoization caches for parallel Pass-2 endpoint resolution.
#[derive(Default)]
pub(crate) struct Pass2WorkerScratch {
    /// Bare `Function` suffix lookup cache (`Some(id)` or `None`).
    bare_fn_cache: FxHashMap<String, Option<Uuid>>,
    /// `resolve_scoped_callable` cache when `identity == None && arguments == None && !free_only`.
    scoped_none_cache: FxHashMap<String, Option<Option<Uuid>>>,
    /// Cross-file zero-alloc cache for bare C calls with no same-file definition.
    bare_c_call_cache: FxHashMap<String, Option<Uuid>>,
    /// Per-file zero-alloc cache for bare Named calls, cleared on file change.
    file_named_cache_file: Option<u32>,
    file_named_cache_lang: Option<&'static str>,
    file_named_cache: FxHashMap<String, Option<Uuid>>,
}

/// Deterministic Pass-2 resolution plan computed read-only against `&GraphBuilder`.
pub(crate) enum NonInheritancePlan {
    Skip,
    Imported {
        from_id: Option<Uuid>,
        binding_id: Option<Uuid>,
        to_id: Option<Uuid>,
    },
    Standard {
        from_id: Option<Uuid>,
        to_id: Option<Uuid>,
        to_type_hint: Option<String>,
        to_qualified_hint: Option<String>,
        signature_call: bool,
    },
}

/// Builds graph nodes and edges from extracted data.
#[derive(Default)]
pub struct GraphBuilder {
    symbol_index: FxHashMap<(u32, Box<str>, NodeType), Uuid>,
    /// First callable `(signature_hash, line_span)` keyed by first node `Uuid`
    /// for non-discriminated `symbol_index` keys (zero duplicate key `String` clones).
    callable_disc: FxHashMap<Uuid, (u64, LineSpan)>,
    /// Canonical declaration identities are distinct from override identities.
    callable_identities: FxHashMap<Uuid, Box<str>>,
    /// Declaration receiver evidence for extension applicability, keyed by source node.
    extension_receivers: FxHashMap<Uuid, Box<str>>,
    extension_scopes: FxHashMap<Uuid, (u32, u32)>,
    /// Ruby's instance and singleton methods share owners but not lookup sides.
    ruby_method_sides: FxHashMap<Uuid, bool>,
    /// Per-file line spans for non-discriminated overloaded callables.
    /// Empty when callables carry `identity_discriminator` or have no same-file overloads.
    overloaded_callables: FxHashMap<String, Vec<OverloadedCallableSpan>>,
    file_nodes: FxHashMap<String, Uuid>,
    /// Normalized path + component-boundary suffixes → file node id (O(1) lookup).
    file_path_lookup: FxHashMap<String, Uuid>,
    config_key_nodes: FxHashMap<String, Uuid>,
    env_nodes: FxHashMap<String, Uuid>,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    /// Lazily populated `Uuid -> self.nodes index` map when `append_target_vocab` runs.
    node_index_by_id: FxHashMap<Uuid, usize>,
    /// Optional disk spill — when set, nodes/edges are not kept in `Vec`s.
    spill: Option<SegmentedSpill>,
    spill_error: Option<String>,
    spilled_nodes: usize,
    spilled_edges: usize,
    /// Line ranges for config-usage resolution when nodes are spilled.
    file_line_spans: FxHashMap<String, Vec<LineSpan>>,
    code_index: Option<CodeIndex>,
    content_store: Option<ContentStore>,
    // Resolution performance tracking
    resolution_stats: ResolutionStats,
    // Fast resolution indexes (built on demand)
    /// Qualified name → candidate UUIDs (may be ambiguous when FQNs collide).
    symbols_by_qualified: FxHashMap<String, SmallVec<[Uuid; 1]>>,
    symbols_by_suffix: FxHashMap<String, SmallVec<[Uuid; 1]>>,
    indexes_built: bool,
    /// `OwnerType.field` → simple field type (for late Go selector resolution; spill-safe).
    field_type_index: FxHashMap<String, String>,
    /// Interned defining file paths (`u32 -> Box<str>`).
    interned_files: Vec<Box<str>>,
    /// Parallel flag table (`interned_files[idx].ends_with(".c")`).
    interned_file_is_dot_c: Vec<bool>,
    /// Path string → interned file index.
    file_intern_map: FxHashMap<String, u32>,
    /// Symbol node id → interned defining file index (for C header/.c disambiguation).
    symbol_files: FxHashMap<Uuid, u32>,
    /// Node id → kind (spill-safe; used to reject non-callable `Calls` targets).
    node_types: FxHashMap<Uuid, NodeType>,
    /// Precomputed bare-name → `.c` implementation when header/translation-unit pairs collide.
    c_preferred_impl: FxHashMap<String, Uuid>,
    /// Lazy cache for bare suffix lookups during single-call `add_relation` (positive hits only).
    suffix_resolve_cache: FxHashMap<String, Uuid>,
    /// When false (default discover), `Symbol.fields` stay on symbols only — no Variable nodes.
    materialize_fields: bool,
    /// Path → node ids accumulated during commit (feeds FileTracker without a full mmap scan).
    tracker_mapping: HashMap<String, Vec<Uuid>>,
    /// Normalized path for the current pass-1 file (avoids re-normalize + re-hash per symbol).
    active_tracker_key: Option<String>,
    /// Raw file path + interned index for the active pass-1 file batch.
    active_file_raw: Option<(String, u32)>,
    /// Buffered line spans for the active pass-1 file batch (flushed once in `end_file_batch`).
    active_line_spans: Vec<LineSpan>,
    /// Node ids for the active file batch — flushed once in [`Self::end_file_batch`].
    active_tracker_ids: Vec<Uuid>,
    /// Hot function complexity + bloom summaries collected at node creation.
    hot_functions: Vec<HotFunctionSummary>,
    /// AnnotatedWith argument text keyed for sidecar (columnar edges drop properties).
    annotation_args: Vec<AnnotationArgEntry>,
    /// Unresolved / external-stub relations parked for cross-repo merge.
    parked_relations: Vec<ParkedRelationRecord>,
    declaration_ids: FxHashSet<Uuid>,
    callable_parameters: FxHashMap<Uuid, String>,
    override_resolver: rgctl_graph::override_resolution::OverrideResolver,
    dispatch_policies: FxHashMap<u32, rgctl_plugin_api::DispatchPolicy>,
    dispatch_type_names: FxHashMap<Uuid, Box<str>>,
    dispatch_type_kinds: FxHashMap<Uuid, rgctl_plugin_api::DispatchTypeKind>,
    /// Source C# types whose declared base could not resolve to source facts.
    /// Keep this evidence even when the relation materializes an external stub.
    csharp_incomplete_bases: FxHashSet<Uuid>,
    pending_override_methods: Vec<dispatch::PendingMethod>,
    dispatch_ready: bool,
    callable_signatures: FxHashMap<Uuid, Box<rgctl_plugin_api::CallableSignature>>,
    signature_matchers: FxHashMap<u32, rgctl_plugin_api::SignatureMatcher>,
    /// Shared dispatch contracts, available even when graph nodes spill to disk.
    method_identities: FxHashMap<Uuid, String>,
    /// Type members cannot be selected as free functions by lexical fallback.
    member_method_ids: FxHashSet<Uuid>,
    unresolved_calls: usize,
    callable_resolution_samples: Vec<Relation>,
    /// `file_path → (imported_symbol_or_alias → module_source_path)` from Import symbols.
    file_imports_index: FxHashMap<String, FxHashMap<String, String>>,
    source_imports: FxHashMap<u32, FxHashMap<u32, RegisteredImport>>,
    rust_modules: imports::RustModuleIndex,
    export_imports: FxHashMap<u32, FxHashMap<Box<str>, Vec<u32>>>,
    ecmascript_local_imports: FxHashMap<u32, FxHashMap<Box<str>, Vec<u32>>>,
    import_paths: FxHashMap<String, SmallVec<[u32; 1]>>,
    import_callable_names: FxHashMap<u32, FxHashMap<String, Vec<Uuid>>>,
    import_file_languages: FxHashMap<u32, Box<str>>,
    import_file_modules: FxHashMap<u32, Box<str>>,
    import_binding_nodes: FxHashSet<Uuid>,
    import_lexical_ids: FxHashSet<Uuid>,
    import_superseded_ids: FxHashSet<Uuid>,
    import_callable_arities: FxHashMap<Uuid, (u16, u16)>,
    import_private_cpp_ids: FxHashSet<Uuid>,
    cpp_include_paths: FxHashMap<u32, FxHashSet<String>>,
    cpp_visible_headers: FxHashMap<u32, FxHashSet<u32>>,
    puppet_class_spans: FxHashMap<Uuid, SourceOwnerSpan>,
    import_declaration_links: FxHashSet<(Uuid, Uuid)>,
    /// External stub node UUIDs (`O(1)` membership test in `park_relation_if_needed`).
    external_stub_ids: FxHashSet<Uuid>,
}

/// One annotation usage with argument text (written to `.rgctl/annotation_args.json`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct AnnotationArgEntry {
    pub source_id: String,
    pub annotation: String,
    pub arguments: String,
}

#[derive(Debug, Default)]
struct ResolutionStats {
    total_calls: usize,
    hashmap_hits: usize,
    qualified_hint_scans: usize,
    qualified_hint_hits: usize, // O(1) index hits
    type_hint_scans: usize,
    type_hint_hits: usize, // O(1) index hits
    fuzzy_scans: usize,
    fuzzy_hits: usize, // O(1) index hits
    total_time: std::time::Duration,
    line_lookups: usize,
    line_lookup_time: std::time::Duration,
}

impl GraphBuilder {
    /// Create an empty graph builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a builder that spills nodes/edges to `spill_dir` instead of retaining Vecs.
    pub fn with_spill(spill_dir: impl AsRef<Path>) -> Result<Self> {
        let mut builder = Self::new();
        builder.spill = Some(SegmentedSpill::create(spill_dir)?);
        Ok(builder)
    }

    /// Pre-size Pass-1 hash tables from discovered file count to reduce merge-thread rehashes.
    ///
    /// Bounded safely when `--with-limits` constrained memory mode is active.
    pub fn reserve_for_files(&mut self, file_count: usize) {
        if file_count < 128 {
            return;
        }
        let constrained = rgctl_graph::segmented_spill::has_sort_run_bytes_override();
        let cap_symbols = if constrained { 131_072 } else { 1_500_000 };
        let est_symbols = file_count.saturating_mul(16).min(cap_symbols);
        let est_files = file_count.min(if constrained { 16_384 } else { 131_072 });
        self.symbol_index.reserve(est_symbols);
        self.node_types.reserve(est_symbols);
        self.symbol_files.reserve(est_symbols);
        self.symbols_by_qualified.reserve(est_symbols / 2);
        self.symbols_by_suffix.reserve(est_symbols / 2);
        self.hot_functions.reserve(est_symbols / 2);
        self.file_nodes.reserve(est_files);
        self.file_intern_map.reserve(est_files);
        self.tracker_mapping.reserve(est_files);
        self.file_line_spans.reserve(est_files);
        self.dispatch_policies.reserve(est_files);
        self.dispatch_type_names.reserve(est_symbols / 8);
        self.dispatch_type_kinds.reserve(est_symbols / 8);
        self.callable_identities.reserve(est_symbols / 4);
    }

    pub(crate) fn register_file_namespace(&mut self, file: &str, namespace: Box<str>) {
        let file_id = self.intern_file(file);
        self.import_file_modules.entry(file_id).or_insert(namespace);
    }

    /// When true, materialize `Symbol.fields` as `Variable` graph nodes (CPG / `--with-cfg`).
    pub fn set_materialize_fields(&mut self, materialize: bool) {
        self.materialize_fields = materialize;
    }

    /// Whether field members are emitted as graph nodes.
    pub fn materialize_fields(&self) -> bool {
        self.materialize_fields
    }

    /// Whether this builder is spilling to disk.
    pub fn is_spilling(&self) -> bool {
        self.spill.is_some()
    }

    /// Number of nodes built so far.
    pub fn node_count(&self) -> usize {
        if self.spill.is_some() {
            self.spilled_nodes
        } else {
            self.nodes.len()
        }
    }

    /// Number of edges built so far.
    pub fn edge_count(&self) -> usize {
        if self.spill.is_some() {
            self.spilled_edges
        } else {
            self.edges.len()
        }
    }

    /// Take hot function summaries collected during node materialization.
    pub fn take_hot_functions(&mut self) -> Vec<HotFunctionSummary> {
        std::mem::take(&mut self.hot_functions)
    }

    #[inline]
    fn intern_file(&mut self, file: &str) -> u32 {
        if let Some((ref active_path, idx)) = self.active_file_raw
            && active_path == file
        {
            return idx;
        }
        if let Some(&idx) = self.file_intern_map.get(file) {
            return idx;
        }
        let idx = self.interned_files.len() as u32;
        self.interned_file_is_dot_c.push(file.ends_with(".c"));
        self.interned_files.push(Box::from(file));
        self.file_intern_map.insert(file.to_owned(), idx);
        idx
    }

    #[inline]
    fn lookup_file_id(&self, file: &str) -> Option<u32> {
        if let Some((ref active_path, idx)) = self.active_file_raw
            && active_path == file
        {
            return Some(idx);
        }
        self.file_intern_map.get(file).copied()
    }

    #[inline]
    fn get_symbol_id(&self, file_id: u32, name: &str, node_type: NodeType) -> Option<Uuid> {
        let q = (file_id, name, node_type);
        self.symbol_index.get(&q as &dyn SymbolIndexLookup).copied()
    }

    #[inline]
    fn file_str(&self, idx: u32) -> Option<&str> {
        self.interned_files.get(idx as usize).map(Box::as_ref)
    }

    /// Pin tracker mapping key for the duration of one file's pass-1 insert.
    pub fn begin_file_batch(&mut self, path: &Path) {
        if self.active_tracker_key.is_some() {
            self.end_file_batch();
        }
        let raw = path.to_string_lossy().into_owned();
        let key = normalize_path_str(&raw).into_owned();
        let idx = self.intern_file(&raw);
        self.active_file_raw = Some((raw, idx));
        self.active_tracker_key = Some(key);
        self.active_tracker_ids.clear();
        self.active_line_spans.clear();
    }

    /// Flush active file node ids into `tracker_mapping` (once per file, not per symbol).
    pub fn end_file_batch(&mut self) {
        if let Some((raw, _)) = self.active_file_raw.take() {
            if !self.active_line_spans.is_empty() {
                let spans = std::mem::take(&mut self.active_line_spans);
                if let Some(existing) = self.file_line_spans.get_mut(&raw) {
                    existing.extend(spans);
                } else {
                    self.file_line_spans.insert(raw, spans);
                }
            }
        } else {
            self.active_line_spans.clear();
        }
        if let Some(key) = self.active_tracker_key.take() {
            if !self.active_tracker_ids.is_empty() {
                let ids = std::mem::take(&mut self.active_tracker_ids);
                self.tracker_mapping.entry(key).or_default().extend(ids);
            }
        } else {
            self.active_tracker_ids.clear();
        }
    }

    fn record_line_span(&mut self, node: &Node) {
        let Some(file) = node.file_path.as_deref() else {
            return;
        };
        let Some(start) = node.start_line else {
            return;
        };
        let end = node.end_line.unwrap_or(start);
        self.record_line_span_parts(file, start, end, node.id);
    }

    #[inline]
    fn record_line_span_parts(&mut self, file: &str, start: usize, end: usize, id: Uuid) {
        let span = LineSpan { start, end, id };
        if let Some((ref active_raw, _)) = self.active_file_raw
            && active_raw == file
        {
            self.active_line_spans.push(span);
            return;
        }
        if let Some(spans) = self.file_line_spans.get_mut(file) {
            spans.push(span);
        } else {
            self.file_line_spans.insert(file.to_string(), vec![span]);
        }
    }

    #[inline]
    fn push_qualified(&mut self, key: &str, id: Uuid) {
        if let Some(bucket) = self.symbols_by_qualified.get_mut(key) {
            bucket.push(id);
        } else {
            self.symbols_by_qualified
                .insert(key.to_owned(), smallvec::smallvec![id]);
        }
    }

    #[inline]
    fn push_suffix(&mut self, key: &str, id: Uuid) {
        if let Some(bucket) = self.symbols_by_suffix.get_mut(key) {
            bucket.push(id);
        } else {
            self.symbols_by_suffix
                .insert(key.to_owned(), smallvec::smallvec![id]);
        }
    }

    fn index_symbol_resolution(&mut self, name_part: &str, node: &Node, generated_qualified: bool) {
        self.index_symbol_resolution_parts(
            name_part,
            &node.name,
            node.qualified_name.as_deref(),
            node.id,
            node.has_label("field"),
            node.identity_discriminator().is_some(),
            generated_qualified,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn index_symbol_resolution_parts(
        &mut self,
        name_part: &str,
        node_name: &str,
        qualified_name: Option<&str>,
        node_id: Uuid,
        is_field_member: bool,
        has_identity_discriminator: bool,
        generated_qualified: bool,
    ) {
        if rgctl_plugin_helpers::qualified_names::is_anonymous_callable(node_name) {
            return;
        }
        if let Some(qualified) = qualified_name {
            self.push_qualified(qualified, node_id);
            // File path components are not package or receiver aliases. Keep
            // the full qualified identity and bare lookup without expanding
            // every suffix of every path for generated file or lexical names.
            if !is_field_member && !generated_qualified {
                let mut dot_iter = qualified.match_indices('.');
                if let (Some((first_dot, _)), Some((second_dot, _))) =
                    (dot_iter.next(), dot_iter.next())
                {
                    self.push_suffix(qualified, node_id);
                    self.push_suffix(&qualified[first_dot + 1..], node_id);
                    self.push_suffix(&qualified[second_dot + 1..], node_id);
                    for (dot_pos, _) in dot_iter {
                        self.push_suffix(&qualified[dot_pos + 1..], node_id);
                    }
                }
            }
            // PHP namespace suffixes: `App\Service\AuthService` → `Service\AuthService`, `AuthService`.
            if !is_field_member && qualified.contains('\\') {
                let trimmed = qualified.trim_start_matches('\\');
                for (pos, _) in trimmed.match_indices('\\') {
                    let suffix = &trimmed[pos + 1..];
                    if !suffix.is_empty() {
                        self.push_suffix(suffix, node_id);
                    }
                }
            }
            // Namespace-qualified callables also need bare suffixes without
            // the discriminator appended to symbol_index's logical key.
            // Without a discriminator, the key suffix loop below already adds them.
            if !is_field_member && has_identity_discriminator {
                for (offset, _) in qualified.match_indices("::") {
                    let suffix = &qualified[offset + 2..];
                    if !suffix.is_empty() {
                        self.push_suffix(suffix, node_id);
                    }
                }
            }
            // Ruby method QN uses `#` / `.` (e.g. `OrderDTO#mark_processed`, `OrderService.build`).
            if !is_field_member {
                if let Some((_, method)) = qualified.rsplit_once('#')
                    && !method.is_empty()
                {
                    self.push_suffix(method, node_id);
                } else if let Some((_, method)) = qualified.rsplit_once('.')
                    && !method.is_empty()
                {
                    self.push_suffix(method, node_id);
                } else if qualified.ends_with("::<entry>") && !node_name.is_empty() {
                    self.push_suffix(node_name, node_id);
                }
            }
        } else {
            self.push_suffix(node_name, node_id);
        }
        if generated_qualified {
            return;
        }
        // Strip internal `#field` partition tag before populating suffix lookup keys.
        let clean_name = name_part.strip_suffix("#field").unwrap_or(name_part);
        if clean_name.contains("::") {
            self.push_suffix(clean_name, node_id);
            for (pos, _) in clean_name.match_indices("::") {
                self.push_suffix(&clean_name[pos + 2..], node_id);
            }
        } else {
            // For unqualified bare names the insert above already covers resolution —
            // skip to avoid a duplicate push + alloc per C-like symbol.
            let duplicate_bare = qualified_name.is_none() && clean_name == node_name;
            if !duplicate_bare {
                self.push_suffix(clean_name, node_id);
            }
        }
    }

    fn commit_preencoded_node(
        &mut self,
        id: Uuid,
        node_type: NodeType,
        file_path: &str,
        start_line: usize,
        end_line: usize,
        encoded_node: &[u8],
    ) {
        self.node_types.insert(id, node_type);
        self.record_line_span_parts(file_path, start_line, end_line, id);
        if self.active_tracker_key.is_some() {
            self.active_tracker_ids.push(id);
        } else {
            let key = normalize_path_str(file_path).into_owned();
            self.tracker_mapping.entry(key).or_default().push(id);
        }
        if let Some(spill) = self.spill.as_mut() {
            if let Err(e) = spill.append_node_preencoded(id, encoded_node) {
                self.spill_error = Some(e.to_string());
            } else {
                self.spilled_nodes += 1;
            }
        }
    }

    fn commit_node(&mut self, node: Node) {
        self.node_types.insert(node.id, node.node_type);
        self.record_line_span(&node);
        self.record_tracker_mapping(&node);
        if let Some(spill) = self.spill.as_mut() {
            if let Err(e) = spill.append_node(&node) {
                self.spill_error = Some(e.to_string());
            } else {
                self.spilled_nodes += 1;
            }
        } else {
            if !self.node_index_by_id.is_empty() {
                self.node_index_by_id.insert(node.id, self.nodes.len());
            }
            self.nodes.push(node);
        }
    }

    fn record_tracker_mapping(&mut self, node: &Node) {
        if self.active_tracker_key.is_some() {
            self.active_tracker_ids.push(node.id);
            return;
        }
        let path = node.file_path.as_deref().or_else(|| {
            if matches!(node.node_type, NodeType::File) {
                Some(node.name.as_str())
            } else {
                None
            }
        });
        let Some(path) = path else {
            return;
        };
        let key = normalize_path_str(path).into_owned();
        self.tracker_mapping.entry(key).or_default().push(node.id);
    }

    fn commit_edge(&mut self, edge: Edge) {
        self.commit_edge_with_spill_pad(edge, [0u8; 7]);
    }

    /// Commit an edge; when spilling, `spill_pad` carries its columnar metadata.
    ///
    /// Spilled edges should not get `Edge::properties` (P3), so metadata the
    /// snapshot has a column for (`call_site_line`) is passed as a precomputed 7-byte
    /// pad instead; any properties the edge does carry are merged in field by field,
    /// never dropped. Ignored in memory mode, where the edge's properties carry it.
    fn commit_edge_with_spill_pad(&mut self, edge: Edge, spill_pad: [u8; 7]) {
        if let Some(spill) = self.spill.as_mut() {
            let res = if spill_pad == [0u8; 7] {
                spill.append_edge(&edge)
            } else {
                let pad = if edge.properties.is_empty() {
                    spill_pad
                } else {
                    rgctl_graph::segmented_spill::merge_edge_pads(
                        spill_pad,
                        rgctl_graph::segmented_spill::encode_edge_pad_of(&edge),
                    )
                };
                spill.append_edge_with_pad(edge.from, edge.to, edge.edge_type, pad)
            };
            if let Err(e) = res {
                self.spill_error = Some(e.to_string());
            } else {
                self.spilled_edges += 1;
            }
        } else {
            self.edges.push(edge);
        }
    }

    /// Ensure a file node exists and return its ID.
    pub fn ensure_file_node(&mut self, path: &Path) -> Uuid {
        self.ensure_file_node_with_source(path, None)
    }

    /// Ensure a file node exists, optionally recording full-file content hash / blob ref.
    pub fn ensure_file_node_with_source(&mut self, path: &Path, source: Option<&[u8]>) -> Uuid {
        let file_path = path.to_string_lossy().to_string();
        if let Some(id) = self.file_nodes.get(&file_path) {
            return *id;
        }

        let mut node =
            Node::new(NodeType::File, file_path.clone()).with_file_path(file_path.clone());
        if let Some(bytes) = source {
            let content_hash = hash_bytes(bytes);
            node = node
                .with_byte_spans(Some(0), u32::try_from(bytes.len()).ok(), None, None, None)
                .with_property("content_hash".to_string(), content_hash.clone());
            if bytes.len() > INLINE_BODY_MAX_BYTES
                && let Some(store) = self.content_store.as_mut()
            {
                store.insert_bytes(&content_hash, bytes.to_vec());
                node = node.with_property("blob_ref".to_string(), content_hash);
            }
        }
        let id = node.id;
        let norm = normalize_file_key(&file_path);
        self.index_import_file(&file_path);
        self.file_nodes.insert(file_path, id);
        register_file_lookup_keys(&mut self.file_path_lookup, &norm, id);
        self.commit_node(node);
        id
    }

    /// Attach a code index for body hashing during symbol insertion.
    pub fn set_code_index(&mut self, index: CodeIndex) {
        self.code_index = Some(index);
    }

    /// Mutable access to the optional code index.
    pub fn code_index_mut(&mut self) -> Option<&mut CodeIndex> {
        self.code_index.as_mut()
    }

    /// Attach a content blob store for truncated markdown bodies and large files.
    pub fn set_content_store(&mut self, store: ContentStore) {
        self.content_store = Some(store);
    }

    /// Mutable access to the optional content store.
    pub fn content_store_mut(&mut self) -> Option<&mut ContentStore> {
        self.content_store.as_mut()
    }

    /// Merge out-of-line content blobs from extraction.
    pub fn merge_content_blobs(&mut self, blobs: &std::collections::HashMap<String, String>) {
        if let Some(store) = self.content_store.as_mut() {
            store.merge_text_blobs(blobs);
        }
    }

    /// Take the accumulated content store after graph build.
    pub fn take_content_store(&mut self) -> Option<ContentStore> {
        self.content_store.take()
    }

    /// Take the accumulated code index after graph build.
    pub fn take_code_index(&mut self) -> Option<CodeIndex> {
        self.code_index.take()
    }

    /// Take the path → node-id mapping accumulated during commit (for FileTracker).
    pub fn take_tracker_mapping(&mut self) -> HashMap<String, Vec<Uuid>> {
        self.end_file_batch();
        std::mem::take(&mut self.tracker_mapping)
    }

    /// Add a symbol node linked to its file.
    pub fn add_symbol(&mut self, symbol: &Symbol, file_id: Uuid) -> Uuid {
        self.add_symbol_with_prep(symbol, file_id, None, None)
    }

    /// Add a symbol node and optionally hash its body for change detection.
    pub fn add_symbol_with_body(
        &mut self,
        symbol: &Symbol,
        file_id: Uuid,
        body: Option<&str>,
    ) -> Uuid {
        self.add_symbol_with_prep(symbol, file_id, body, None)
    }

    /// Add a symbol, preferring worker-precomputed hash/bloom when `prep` is set.
    pub fn add_symbol_with_prep(
        &mut self,
        symbol: &Symbol,
        file_id: Uuid,
        body: Option<&str>,
        prep: Option<&SymbolPass1Prep>,
    ) -> Uuid {
        self.add_symbol_with_prep_encoded(symbol, file_id, body, prep, None, None)
    }

    /// Add a symbol using worker-precomputed spill bytes when spilling and non-colliding.
    pub(crate) fn add_symbol_with_prep_encoded(
        &mut self,
        symbol: &Symbol,
        file_id: Uuid,
        body: Option<&str>,
        prep: Option<&SymbolPass1Prep>,
        encoded_arena: Option<&[u8]>,
        owned_signature: Option<Box<rgctl_plugin_api::CallableSignature>>,
    ) -> Uuid {
        if let Some(key) = includes::pool_key(symbol) {
            return self.add_pooled_include_reference(symbol, key, file_id, prep, encoded_arena);
        }
        let node_type = symbol_type_to_node_type(symbol.symbol_type);
        let import_discriminator = import_identity::discriminator(symbol);
        let discriminator_opt = import_discriminator.as_deref().or_else(|| {
            symbol
                .identity_discriminator_str()
                .filter(|v| !v.is_empty())
        });
        let file_intern = self.intern_file(&symbol.location.file);
        let key_file_intern = file_intern;
        let base_name = symbol
            .qualified_name
            .as_deref()
            .unwrap_or(symbol.name.as_str());
        let mut key_name: Cow<'_, str> = if let Some(discriminator) = discriminator_opt {
            Cow::Owned(format!("{base_name}\u{1f}{discriminator}"))
        } else {
            Cow::Borrowed(base_name)
        };
        let has_identity_discriminator = discriminator_opt.is_some();
        let mut qn_override: Option<String> = None;
        let mut overloaded_base_qn: Option<String> = None;
        let precomputed_disc = prep.and_then(|p| p.overload_disc);
        if has_identity_discriminator {
            if let Some(id) = self.get_symbol_id(key_file_intern, &key_name, node_type) {
                self.index_source_import_binding(symbol, id);
                return id;
            }
        } else if let Some(id) = self.resolve_overload_collision(
            symbol,
            key_file_intern,
            node_type,
            precomputed_disc,
            &mut key_name,
            &mut qn_override,
            &mut overloaded_base_qn,
        ) {
            self.index_source_import_binding(symbol, id);
            return id;
        }

        let role_str = symbol.callable_role_str();
        let superseded = symbol.is_superseded_definition();
        let param_id = symbol.parameter_identity_str();
        let generated_qualified = matches!(
            symbol.qualified_name_origin,
            rgctl_plugin_api::QualifiedNameOrigin::File
                | rgctl_plugin_api::QualifiedNameOrigin::Lexical
        );

        // Fast path: when spilling without a code_index and with no overload QN rewrite,
        // commit the worker's pre-serialized bincode Node bytes verbatim (zero merge-thread
        // Node alloc, HashMap properties, UUID v5, or bincode::serialize).
        if self.spill.is_some()
            && self.code_index.is_none()
            && qn_override.is_none()
            && let (Some(p), Some(arena)) = (prep, encoded_arena)
            && let (Some(id), Some((off, len))) = (p.node_id, p.encoded_node_range)
        {
            let start = off as usize;
            let end = start + len as usize;
            if let Some(encoded_bytes) = arena.get(start..end) {
                let parts = SymbolNodeParts::from_symbol(symbol, id);
                self.index_symbol_source_facts(symbol, id, node_type, file_intern, owned_signature);
                if node_type == NodeType::Function && !self.node_types.contains_key(&id) {
                    let (cyclomatic, cognitive, loc) = p.hot_metrics.unwrap_or((1, 1, 0));
                    self.hot_functions.push(HotFunctionSummary {
                        id,
                        cyclomatic,
                        cognitive,
                        loc,
                        token_bloom: p.token_bloom,
                    });
                }
                if !has_identity_discriminator
                    && matches!(
                        symbol.symbol_type,
                        SymbolType::Function | SymbolType::Method
                    )
                {
                    let span = LineSpan {
                        start: symbol.location.start_line,
                        end: symbol.location.end_line.max(symbol.location.start_line),
                        id,
                    };
                    let disc = precomputed_disc.unwrap_or_else(|| overload_disc(symbol));
                    self.callable_disc.insert(id, (disc, span));
                    if let Some(base_qn) = overloaded_base_qn {
                        let entries = self
                            .overloaded_callables
                            .entry(symbol.location.file.clone())
                            .or_default();
                        if !entries.iter().any(|e| e.span.id == id) {
                            entries.push(OverloadedCallableSpan {
                                base_qn,
                                bare_name: symbol.name.clone(),
                                span,
                            });
                        }
                    }
                }
                if role_str == Some("declaration") {
                    self.declaration_ids.insert(id);
                }
                if role_str == Some("implementation")
                    && !superseded
                    && let Some(parameters) = param_id
                {
                    self.callable_parameters.insert(id, parameters.to_owned());
                }
                self.symbol_files.insert(id, file_intern);
                if node_type != NodeType::Import && symbol.import_binding.is_none() {
                    self.index_symbol_resolution_parts(
                        &key_name,
                        parts.name,
                        parts.qualified_name,
                        id,
                        p.is_field_label,
                        has_identity_discriminator,
                        generated_qualified,
                    );
                }
                self.symbol_index.insert(
                    (
                        key_file_intern,
                        key_name.into_owned().into_boxed_str(),
                        node_type,
                    ),
                    id,
                );
                self.index_native_import_facts(symbol, parts);
                self.index_type_method(symbol, id);
                self.index_dispatch_symbol(symbol, parts, file_intern);
                self.index_import_binding(symbol);
                self.commit_preencoded_node(
                    id,
                    node_type,
                    &symbol.location.file,
                    symbol.location.start_line,
                    symbol.location.end_line,
                    encoded_bytes,
                );
                self.add_edge(id, file_id, EdgeType::DefinedIn);
                self.add_edge(file_id, id, EdgeType::Contains);
                if self.materialize_fields {
                    self.add_field_members(id, symbol, file_id);
                }
                return id;
            }
        }

        let code_hash = prep.and_then(|p| p.code_hash.clone()).or_else(|| {
            body.map(|b| {
                if let Some(index) = self.code_index.as_mut() {
                    index.add_code(b, &symbol.location)
                } else {
                    hash_code(b)
                }
            })
        });
        let metrics = rgctl_plugin_api::complexity_from_metadata(symbol);
        let mut node = build_node_from_symbol(
            symbol,
            qn_override.as_deref(),
            body,
            code_hash,
            prep,
            metrics.as_ref(),
        );
        if self.spill.is_none() {
            let capability = dispatch::capability(symbol);
            if capability != rgctl_plugin_api::OverrideCapability::ALL {
                node.properties
                    .insert("override_capability".into(), capability.bits().to_string());
            }
            if let Some(owner) = &symbol.dispatch_owner {
                node.properties
                    .insert("dispatch_owner".into(), owner.to_string());
            }
            if let Some(kind) = symbol.dispatch_kind {
                let kind = match kind {
                    rgctl_plugin_api::DispatchTypeKind::Class => "class",
                    rgctl_plugin_api::DispatchTypeKind::Interface => "interface",
                    rgctl_plugin_api::DispatchTypeKind::Mixin => "mixin",
                };
                node.properties.insert("dispatch_kind".into(), kind.into());
            }
            if matches!(
                node_type,
                NodeType::Class
                    | NodeType::Struct
                    | NodeType::Interface
                    | NodeType::Enum
                    | NodeType::Module
                    | NodeType::Annotation
            ) && let Some(policy) = self.dispatch_policies.get(&file_intern)
            {
                node.properties
                    .insert("dispatch_policy".into(), policy.as_str().into());
            }
        }
        let id = node.id;
        self.index_symbol_source_facts(symbol, id, node_type, file_intern, owned_signature);
        if node_type == NodeType::Function && !self.node_types.contains_key(&id) {
            let cyclomatic = metrics.as_ref().map_or(1, |m| m.cyclomatic) as u32;
            let cognitive = metrics
                .as_ref()
                .map_or(cyclomatic as usize, |m| m.cognitive) as u32;
            let loc = metrics.as_ref().map_or(0, |m| m.loc) as u32;
            self.hot_functions.push(HotFunctionSummary {
                id,
                cyclomatic,
                cognitive,
                loc,
                token_bloom: node.token_bloom,
            });
        }
        if !has_identity_discriminator
            && matches!(
                symbol.symbol_type,
                SymbolType::Function | SymbolType::Method
            )
        {
            let span = LineSpan {
                start: symbol.location.start_line,
                end: symbol.location.end_line.max(symbol.location.start_line),
                id,
            };
            let disc = precomputed_disc.unwrap_or_else(|| overload_disc(symbol));
            self.callable_disc.insert(id, (disc, span));
            if let Some(base_qn) = overloaded_base_qn {
                let entries = self
                    .overloaded_callables
                    .entry(symbol.location.file.clone())
                    .or_default();
                if !entries.iter().any(|e| e.span.id == id) {
                    entries.push(OverloadedCallableSpan {
                        base_qn,
                        bare_name: symbol.name.clone(),
                        span,
                    });
                }
            }
        }
        if role_str == Some("declaration") {
            self.declaration_ids.insert(id);
        }
        if role_str == Some("implementation")
            && !superseded
            && let Some(parameters) = param_id
        {
            self.callable_parameters.insert(id, parameters.to_owned());
        }
        self.symbol_files.insert(id, file_intern);
        if node_type != NodeType::Import && symbol.import_binding.is_none() {
            self.index_symbol_resolution(&key_name, &node, generated_qualified);
        }
        self.symbol_index.insert(
            (
                key_file_intern,
                key_name.into_owned().into_boxed_str(),
                node_type,
            ),
            id,
        );
        self.index_native_import_facts(symbol, SymbolNodeParts::from_node(&node));
        self.index_type_method(symbol, id);
        self.index_dispatch_symbol(symbol, SymbolNodeParts::from_node(&node), file_intern);
        self.index_import_binding(symbol);
        self.commit_node(node);
        self.add_edge(id, file_id, EdgeType::DefinedIn);
        self.add_edge(file_id, id, EdgeType::Contains);
        if self.materialize_fields {
            self.add_field_members(id, symbol, file_id);
        }
        id
    }

    fn index_symbol_source_facts(
        &mut self,
        symbol: &Symbol,
        id: Uuid,
        node_type: NodeType,
        file_intern: u32,
        owned_signature: Option<Box<rgctl_plugin_api::CallableSignature>>,
    ) {
        if node_type == NodeType::Function
            && let Some(receiver) = symbol.extension_receiver_type.as_deref()
        {
            self.extension_receivers.insert(id, receiver.into());
            if let Some(scope) = symbol.extension_scope {
                self.extension_scopes.insert(id, scope);
            }
        }
        if node_type == NodeType::Function
            && symbol.language_str() == Some("ruby")
            && let Some(name) = symbol.qualified_name.as_deref()
            && (name.contains('#') || name.contains('.'))
        {
            self.ruby_method_sides.insert(id, name.contains('#'));
        }
        if node_type == NodeType::Function
            && let Some(identity) = symbol.identity_discriminator_str()
        {
            self.callable_identities.insert(id, identity.into());
        }
        if node_type == NodeType::Function
            && symbol.language_str() == Some("elixir")
            && let Some(arity) = symbol
                .override_identity_str()
                .and_then(|identity| identity.strip_prefix("arity:"))
                .and_then(|arity| arity.split(':').next())
                .and_then(|arity| arity.parse::<u16>().ok())
        {
            self.import_callable_arities.insert(id, (arity, arity));
        }
        if node_type == NodeType::PuppetClass {
            self.puppet_class_spans.insert(
                id,
                SourceOwnerSpan {
                    file: file_intern,
                    start: (symbol.location.start_line, symbol.location.start_column),
                    end: (symbol.location.end_line, symbol.location.end_column),
                },
            );
        }
        if let Some(signature) = owned_signature.or_else(|| symbol.callable_signature.clone()) {
            self.callable_signatures.insert(id, signature);
        }
    }

    /// Record Import symbol bindings for parked-relation module hints.
    fn index_import_binding(&mut self, symbol: &Symbol) {
        if symbol.symbol_type != SymbolType::Import {
            return;
        }
        let raw_module = symbol
            .metadata
            .get("module")
            .or_else(|| symbol.metadata.get("module_path"))
            .and_then(|v| v.as_str())
            .or_else(|| symbol.qualified_name.as_deref().filter(|q| *q != "*"))
            .or(symbol.signature.as_deref())
            .map(clean_import_module_text)
            .filter(|m| !m.is_empty())
            .or_else(|| infer_import_module_from_name(&symbol.name));
        let Some(module) = raw_module.filter(|m| !m.is_empty()) else {
            return;
        };

        let explicit_binding = symbol
            .metadata
            .get("binding")
            .or_else(|| symbol.metadata.get("local"))
            .or_else(|| symbol.metadata.get("alias"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| infer_import_binding_from_name(&symbol.name, &module));

        let by_file = self
            .file_imports_index
            .entry(symbol.location.file.clone())
            .or_default();

        if let Some(binding) = explicit_binding {
            by_file.insert(binding, module.clone());
        } else {
            by_file.insert("*".to_string(), module.clone());
        }

        // Always also bind the trailing identifier of the module path (e.g. `UserService`
        // from `com.acme.billing.UserService` or `acme_billing::user::UserService`) if it
        // looks like a symbol/package name.
        let stripped_wildcard = module
            .strip_suffix(".*")
            .or_else(|| module.strip_suffix("::*"))
            .or_else(|| module.strip_suffix("\\*"))
            .unwrap_or(&module);
        if stripped_wildcard.len() < module.len() {
            by_file.insert("*".to_string(), stripped_wildcard.to_string());
        } else {
            let module_no_ext = strip_import_extension(&module);
            if let Some(tail) = module_no_ext.rsplit(['.', '/', ':', '\\']).next() {
                let tail = tail.trim();
                if !tail.is_empty() && tail != "*" {
                    by_file
                        .entry(tail.to_string())
                        .or_insert_with(|| module.clone());
                }
            }
        }
    }

    /// Index `Owner.method` / `Owner::method` / `Owner#method` for MRO Overrides.
    fn index_type_method(&mut self, symbol: &Symbol, id: Uuid) {
        if !matches!(
            symbol.symbol_type,
            SymbolType::Function | SymbolType::Method
        ) {
            return;
        }
        if symbol.is_superseded_definition() {
            return;
        }
        if let Some(identity) = symbol
            .override_identity_str()
            .or_else(|| symbol.identity_discriminator_str())
            .filter(|s| !s.is_empty())
        {
            self.method_identities.insert(id, identity.to_owned());
        }
    }

    /// Keep a second callable that shares a qualified name when its signature differs.
    ///
    /// Returns the existing node id when this symbol is a duplicate. Otherwise
    /// rewrites `key_name` / `qn_override` so the overload is stored beside the first.
    #[allow(clippy::too_many_arguments)]
    fn resolve_overload_collision<'a>(
        &mut self,
        symbol: &'a Symbol,
        file_intern: u32,
        node_type: NodeType,
        precomputed_disc: Option<u64>,
        key_name: &mut Cow<'a, str>,
        qn_override: &mut Option<String>,
        overloaded_base_qn: &mut Option<String>,
    ) -> Option<Uuid> {
        let existing = self.get_symbol_id(file_intern, key_name, node_type)?;
        if !matches!(
            symbol.symbol_type,
            SymbolType::Function | SymbolType::Method
        ) {
            return Some(existing);
        }
        let disc = precomputed_disc.unwrap_or_else(|| overload_disc(symbol));
        if let Some(&(first_disc, first_span)) = self.callable_disc.get(&existing)
            && first_disc != disc
        {
            let base = symbol
                .qualified_name
                .as_deref()
                .unwrap_or(symbol.name.as_str());
            let mut overloaded = format!("{base}({})", overload_params(symbol));
            if let Some(id) = self.get_symbol_id(file_intern, &overloaded, node_type) {
                if self.callable_disc.get(&id).map(|(d, _)| *d) == Some(disc) {
                    return Some(id);
                }
                overloaded = format!("{overloaded}#{disc:x}");
                if let Some(id2) = self.get_symbol_id(file_intern, &overloaded, node_type) {
                    return Some(id2);
                }
            }
            let entries = self
                .overloaded_callables
                .entry(symbol.location.file.clone())
                .or_default();
            if !entries.iter().any(|e| e.span.id == first_span.id) {
                entries.push(OverloadedCallableSpan {
                    base_qn: base.to_string(),
                    bare_name: symbol.name.clone(),
                    span: first_span,
                });
            }
            *overloaded_base_qn = Some(base.to_string());
            *key_name = Cow::Owned(overloaded.clone());
            *qn_override = Some(overloaded);
            return None;
        }
        Some(existing)
    }

    fn resolve_overloaded_source(&self, from: &str, file: &str, line: usize) -> Option<Uuid> {
        if line == 0 || self.overloaded_callables.is_empty() {
            return None;
        }
        let entries = self.overloaded_callables.get(file)?;
        entries
            .iter()
            .filter(|entry| {
                entry.span.start <= line
                    && line <= entry.span.end
                    && (entry.base_qn == from
                        || entry.bare_name == from
                        || entry.base_qn.strip_suffix(from).is_some_and(|p| {
                            p.ends_with('.') || p.ends_with("::") || p.ends_with('#')
                        }))
            })
            .max_by_key(|entry| entry.span.start)
            .map(|entry| entry.span.id)
    }

    /// Materialize `Symbol.fields` as Variable nodes contained by the owning type.
    ///
    /// Enables hybrid CPG member queries without waiting for per-language Variable
    /// symbols. Idempotent via `symbol_index` keys (`Owner.field` FQN).
    /// Only runs when [`Self::materialize_fields`] is true (`--with-cfg` discover).
    fn add_field_members(&mut self, owner_id: Uuid, symbol: &Symbol, file_id: Uuid) {
        if symbol.fields.is_empty() {
            return;
        }
        let owner_qn = symbol
            .qualified_name
            .clone()
            .unwrap_or_else(|| symbol.name.clone());
        let file_intern = self.intern_file(&symbol.location.file);
        for field in &symbol.fields {
            let field_qn = format!("{owner_qn}.{}", field.name);
            if self
                .get_symbol_id(file_intern, &field_qn, NodeType::Variable)
                .is_some()
            {
                continue;
            }
            let mut node = Node::new(NodeType::Variable, field.name.clone())
                .with_file_path(symbol.location.file.clone())
                .with_location(symbol.location.start_line, symbol.location.end_line)
                .with_qualified_name(field_qn.clone())
                .with_label("field".to_string())
                .with_property("member_of".to_string(), symbol.name.clone())
                .with_property("owner_qualified_name".to_string(), owner_qn.clone());
            if !symbol.metadata.is_null()
                && let Some(fqn) = symbol
                    .metadata
                    .get("field_type_fqns")
                    .and_then(|v| v.get(&field.name))
                    .and_then(|v| v.as_str())
            {
                node = node.with_property("field_type_fqn".into(), fqn.to_owned());
            }
            if let Some(span) = field.source_span {
                node = node
                    .with_byte_spans(
                        Some(span.start_byte),
                        Some(span.end_byte),
                        span.name_rel_offset,
                        span.name_token_len,
                        span.name_span_overflow,
                    )
                    .with_location(span.start_line as usize, span.end_line as usize);
            }
            if let Some(ty) = &field.field_type {
                node = node.with_property("field_type".to_string(), ty.clone());
                let simple = go_simple_type_from_str(ty);
                self.field_type_index
                    .insert(format!("{owner_qn}.{}", field.name), simple.clone());
                // Also index by bare owner name when owner_qn == struct name.
                self.field_type_index
                    .insert(format!("{}.{}", symbol.name, field.name), simple);
            }
            if let Some(vis) = &field.visibility {
                node = node.with_property("visibility".to_string(), vis.clone());
            }
            let field_id = node.id;
            self.index_symbol_resolution(&field_qn, &node, false);
            self.symbol_index.insert(
                (file_intern, field_qn.into_boxed_str(), NodeType::Variable),
                field_id,
            );
            self.commit_node(node);
            self.add_edge(field_id, file_id, EdgeType::DefinedIn);
            self.add_edge(file_id, field_id, EdgeType::Contains);
            self.add_edge(owner_id, field_id, EdgeType::Contains);
        }
    }

    /// Attach complexity metrics to an existing symbol node.
    ///
    /// Only supported in in-memory mode (not when spilling).
    pub fn add_complexity(&mut self, symbol: &Symbol, metrics: &ComplexityMetrics) {
        if self.spill.is_some() {
            return;
        }
        let Some(file_intern) = self.lookup_file_id(&symbol.location.file) else {
            return;
        };
        let base_name = symbol
            .qualified_name
            .as_deref()
            .unwrap_or(symbol.name.as_str());
        let name_key: Cow<'_, str> = if let Some(discriminator) = symbol
            .identity_discriminator_str()
            .filter(|v| !v.is_empty())
        {
            Cow::Owned(format!("{base_name}\u{1f}{discriminator}"))
        } else {
            Cow::Borrowed(base_name)
        };
        let node_type = symbol_type_to_node_type(symbol.symbol_type);
        if let Some(id) = self.get_symbol_id(file_intern, &name_key, node_type)
            && let Some(node) = self.nodes.iter_mut().find(|n| n.id == id)
        {
            node.properties
                .insert("cyclomatic".to_string(), metrics.cyclomatic.to_string());
            node.properties
                .insert("cognitive".to_string(), metrics.cognitive.to_string());
            node.properties
                .insert("loc".to_string(), metrics.loc.to_string());
            node.properties.insert(
                "nesting_depth".to_string(),
                metrics.nesting_depth.to_string(),
            );
        }
    }

    /// Build reverse indexes for fast symbol resolution.
    ///
    /// Call this after all symbols are added but before processing relations.
    /// Indexes are maintained incrementally at insert; this finalizes the flag.
    pub fn build_resolution_indexes(&mut self) {
        use tracing::info;

        if self.indexes_built {
            return;
        }

        // Suffix / qualified indexes are filled in `index_symbol_resolution` at insert.
        // Rebuild suffix from symbol_index only if somehow empty (legacy / partial path).
        if self.symbols_by_suffix.is_empty() && !self.symbol_index.is_empty() {
            for ((_, name_part, _), uuid) in &self.symbol_index {
                let parts: Vec<&str> = name_part.split("::").collect();
                for i in 0..parts.len() {
                    let suffix = parts[i..].join("::");
                    let entry = self.symbols_by_suffix.entry(suffix).or_default();
                    if !entry.contains(uuid) {
                        entry.push(*uuid);
                    }
                }
            }
        }

        self.index_dispatch_members();
        self.build_c_preferred_impl();
        self.link_import_declarations();

        self.indexes_built = true;

        info!(
            symbol_count = self.symbol_index.len(),
            qualified_count = self.symbols_by_qualified.len(),
            suffix_count = self.symbols_by_suffix.len(),
            c_preferred_impl = self.c_preferred_impl.len(),
            "built resolution indexes"
        );
    }

    /// Precompute `.c` preference for header/implementation name collisions (C Tier 1).
    fn build_c_preferred_impl(&mut self) {
        self.c_preferred_impl.clear();
        self.suffix_resolve_cache.clear();
        for (suffix, ids) in &self.symbols_by_suffix {
            if unique_resolved(ids).is_some() {
                continue;
            }
            if let Some(id) = single_c_preferred_impl(
                ids,
                &self.symbol_files,
                &self.interned_file_is_dot_c,
                &self.declaration_ids,
            ) {
                self.c_preferred_impl.insert(suffix.clone(), id);
            }
        }
    }

    /// Add a configuration key node linked to its file.
    pub fn add_config_key(&mut self, key: &ConfigKey, file_id: Uuid) -> Uuid {
        let lookup = format!("{}::{}", key.location.file, key.key_path);
        if let Some(id) = self.config_key_nodes.get(&lookup) {
            return *id;
        }

        let mut node = Node::new(NodeType::ConfigKey, key.key_path.clone())
            .with_file_path(key.location.file.clone())
            .with_property("value".to_string(), key.value.clone())
            .with_property("value_type".to_string(), format!("{:?}", key.value_type));
        if key.location.start_line >= 1 {
            node = node.with_location(
                key.location.start_line,
                key.location.end_line.max(key.location.start_line),
            );
        }

        let id = node.id;
        self.config_key_nodes.insert(lookup, id);
        self.commit_node(node);
        self.add_edge(id, file_id, EdgeType::DefinedIn);
        self.add_edge(file_id, id, EdgeType::Contains);
        id
    }

    pub(crate) fn register_signature_matcher(
        &mut self,
        file: &str,
        matcher: rgctl_plugin_api::SignatureMatcher,
    ) {
        let file_id = self.intern_file(file);
        self.signature_matchers.insert(file_id, matcher);
    }

    /// Select only among an established source family, never discover a receiver.
    fn select_signature_candidate(
        &self,
        candidates: &[Uuid],
        relation: &Relation,
        eligible: impl Fn(&Uuid) -> bool,
    ) -> Option<Option<Uuid>> {
        use rgctl_plugin_api::SignatureMatch;
        let call = relation.call_signature.as_deref()?;
        let rel_file = self.lookup_file_id(&relation.location.file)?;
        let matcher = self.signature_matchers.get(&rel_file)?;
        let eligible = |id: &Uuid| {
            eligible(id)
                && (!relation.lexical_callable_target
                    || ((relation.call_binding != rgctl_plugin_api::CallBinding::Named
                        || self.symbol_files.get(id) == Some(&rel_file))
                        && self
                            .callable_identities
                            .get(id)
                            .map(AsRef::as_ref)
                            .unwrap_or("")
                            == relation.to_identity_discriminator_str().unwrap_or("")))
        };
        let mut ranked = Vec::new();
        let mut missing = false;
        let mut known = false;
        for id in candidates.iter().filter(|id| eligible(id)) {
            let Some(declaration) = self.callable_signatures.get(id) else {
                missing = true;
                continue;
            };
            known = true;
            match matcher(declaration, call) {
                SignatureMatch::Inapplicable => {}
                SignatureMatch::Applicable(rank) => ranked.push((*id, rank, false)),
                SignatureMatch::Possible(rank) => ranked.push((*id, rank, true)),
            }
        }
        if !known {
            return None;
        }
        if missing {
            return Some(None);
        }
        let Some(best) = ranked.iter().map(|(_, rank, _)| *rank).min() else {
            return Some(None);
        };
        let mut winners = ranked.iter().filter(|(_, rank, _)| *rank == best);
        let winner = winners.next();
        if winners.next().is_some()
            || winner.is_some_and(|(_, _, possible)| *possible && ranked.len() > 1)
        {
            return Some(None);
        }
        // A less certain candidate can still win if it is the only applicable
        // member of the proven family; no type-dependent tie is guessed.
        Some(winner.map(|(id, _, _)| *id))
    }

    /// Resolve only the supplied canonical identity. Do not fall back to a
    /// different overload if the exact identity is absent or ambiguous.
    fn resolve_callable_identity(
        &self,
        name: &str,
        file: &str,
        discriminator: &str,
    ) -> Option<Uuid> {
        let name_key: Cow<'_, str> = if discriminator.is_empty() {
            Cow::Borrowed(name)
        } else {
            Cow::Owned(format!("{name}\u{1f}{discriminator}"))
        };
        self.lookup_file_id(file)
            .and_then(|fid| self.get_symbol_id(fid, &name_key, NodeType::Function))
            .or_else(|| {
                self.symbols_by_suffix
                    .get(name_key.as_ref())
                    .and_then(|ids| self.unique_typed(ids, Some(NodeType::Function)))
            })
    }

    // Argument tuples are evidence, not canonical identities: qualifiers,
    // generic arity and implementation roles may distinguish the same tuple.
    fn resolve_argument_identity(
        &self,
        name: &str,
        file: &str,
        arguments: &str,
        free_only: bool,
    ) -> Option<Option<Uuid>> {
        let candidates = self
            .symbols_by_qualified
            .get(name)
            .map(SmallVec::as_slice)
            .filter(|ids| {
                ids.iter().any(|id| {
                    self.node_types.get(id) == Some(&NodeType::Function)
                        && (!free_only || !self.member_method_ids.contains(id))
                })
            })
            .or_else(|| self.symbols_by_suffix.get(name).map(SmallVec::as_slice))?;
        let mut known = false;
        let mut global = None;
        let mut local = None;
        let mut global_ambiguous = false;
        let mut local_ambiguous = false;
        for id in candidates {
            if free_only && self.member_method_ids.contains(id) {
                continue;
            }
            if let Some(parameters) = self.callable_parameters.get(id) {
                known = true;
                if parameters != arguments {
                    continue;
                }
                if global.is_some_and(|old| old != *id) {
                    global_ambiguous = true;
                } else {
                    global = Some(*id);
                }
                if self
                    .symbol_files
                    .get(id)
                    .and_then(|&idx| self.file_str(idx))
                    == Some(file)
                {
                    if local.is_some_and(|old| old != *id) {
                        local_ambiguous = true;
                    } else {
                        local = Some(*id);
                    }
                }
            }
        }
        known.then_some(if local_ambiguous {
            None
        } else if local.is_some() {
            local
        } else if global_ambiguous {
            None
        } else {
            global
        })
    }

    /// Resolve a signature-aware call within its receiver/lexical owner before
    /// considering any speculative bare-name fallback. `Some(None)` means a
    /// known family was ambiguous or incompatible and must not be bypassed.
    fn resolve_scoped_callable(
        &self,
        name: &str,
        file: &str,
        evidence: (Option<&str>, Option<&str>),
        inherited_overloads: bool,
        free_only: bool,
        proof: Option<&Relation>,
    ) -> Option<Option<Uuid>> {
        let (identity, arguments) = evidence;
        let typed_arguments = proof.is_some_and(|proof| proof.call_signature.is_some())
            && self
                .lookup_file_id(file)
                .is_some_and(|file_id| self.signature_matchers.contains_key(&file_id));
        let search_arguments = typed_arguments || (arguments.is_some() && identity.is_none());
        let direct = |name: &str| {
            let candidates = self
                .symbols_by_qualified
                .get(name)
                .map(SmallVec::as_slice)
                .filter(|ids| {
                    ids.iter().any(|id| {
                        self.node_types.get(id) == Some(&NodeType::Function)
                            && (!free_only || !self.member_method_ids.contains(id))
                    })
                })
                .or_else(|| self.symbols_by_suffix.get(name).map(SmallVec::as_slice))?;
            if let Some(proof) = proof
                && proof.relation_type == RelationType::Calls
            {
                if !candidates.iter().any(|id| {
                    self.call_candidate_eligible(id, proof)
                        && (!free_only || !self.member_method_ids.contains(id))
                }) {
                    return None;
                }
                // Canonical file/name identity is a declaration family, while
                // a suffix bucket may also contain Owner::name methods. Keep
                // the existing exact-family precedence before suffix ambiguity.
                // Signature matchers still own overload selection when present.
                if let Some(identity) = identity {
                    if let Some(selected) =
                        self.select_signature_candidate(candidates, proof, |id| {
                            self.call_candidate_eligible(id, proof)
                                && (!free_only || !self.member_method_ids.contains(id))
                        })
                    {
                        return Some(selected);
                    }
                    let key: Cow<'_, str> = if identity.is_empty() {
                        Cow::Borrowed(name)
                    } else {
                        Cow::Owned(format!("{name}\u{1f}{identity}"))
                    };
                    if let Some(id) = self
                        .lookup_file_id(file)
                        .and_then(|file| self.get_symbol_id(file, &key, NodeType::Function))
                        .filter(|id| {
                            candidates.contains(id)
                                && self.call_candidate_eligible(id, proof)
                                && (!free_only || !self.member_method_ids.contains(id))
                        })
                    {
                        return Some(Some(id));
                    }
                }
                return Some(self.resolve_call_family(candidates, proof, true, free_only));
            }
            let eligible = |id: &Uuid| {
                self.node_types.get(id) == Some(&NodeType::Function)
                    && (!free_only || !self.member_method_ids.contains(id))
            };
            if !candidates.iter().any(eligible) {
                return None;
            }
            if let Some(proof) = proof
                && let Some(selected) = self.select_signature_candidate(candidates, proof, eligible)
            {
                return Some(selected);
            }
            if let Some(identity) = identity {
                return Some(
                    self.resolve_callable_identity(name, file, identity)
                        .filter(eligible),
                );
            }
            if let Some(arguments) = arguments {
                // Non-overloaded declarations need no argument-type proof.
                // Literal spellings (e.g. Rust int vs i32) are only hints.
                if let Some(id) = unique_matching(candidates, eligible)
                    && !self.method_identities.contains_key(&id)
                    && !self.declaration_ids.contains(&id)
                {
                    return Some(Some(id));
                }
                return Some(
                    self.resolve_argument_identity(name, file, arguments, free_only)
                        .unwrap_or_else(|| {
                            self.resolve_callable_identity(name, file, arguments)
                                .filter(eligible)
                        }),
                );
            }
            let chosen = unique_matching(candidates, eligible).or_else(|| {
                // Prefer a unique non-declaration implementation over paired header/overload declarations.
                unique_matching(candidates, |id| {
                    eligible(id) && !self.declaration_ids.contains(id)
                })
                .or_else(|| {
                    if !free_only {
                        self.c_preferred_impl.get(name).copied().filter(eligible)
                    } else {
                        None
                    }
                })
            });
            Some(chosen)
        };
        if inherited_overloads
            && typed_arguments
            && let Some(proof) = proof
            && let Some((owner, method)) = split_owner_method(name)
            && let Some(owner) = self.resolve_dispatch_type(owner, Some(file))
        {
            let candidates =
                self.inherited_signature_candidates(self.override_resolver.chain(owner), method);
            if !candidates.is_empty()
                && let Some(selected) = self.select_signature_candidate(&candidates, proof, |id| {
                    (!free_only || !self.member_method_ids.contains(id))
                        && self.call_candidate_eligible(id, proof)
                })
            {
                return Some(selected);
            }
        }
        let local = direct(name);
        if local.is_some_and(|found| found.is_some())
            || local.is_some() && !(inherited_overloads && search_arguments)
        {
            return local;
        }
        let Some((owner, method)) = split_owner_method(name) else {
            return local;
        };
        let Some(owner_id) = self.resolve_dispatch_type(owner, Some(file)) else {
            return local;
        };
        let mut key = String::with_capacity(name.len());
        for ancestor in self.override_resolver.chain(owner_id).iter().skip(1) {
            let Some(ancestor) = self.dispatch_type_names.get(ancestor) else {
                continue;
            };
            for separator in [".", "::", "#"] {
                key.clear();
                key.push_str(ancestor);
                key.push_str(separator);
                key.push_str(method);
                if let Some(found) = direct(&key) {
                    if found.is_some() || !inherited_overloads || !search_arguments {
                        return Some(found);
                    }
                }
            }
        }
        local
    }

    /// Pre-warm MRO chains after inheritance relations finish so parallel Pass-2 reads `&self` lock-free.
    pub(crate) fn warm_mro_cache(&mut self) {
        self.prepare_dispatch();
    }

    fn resolve_from_endpoint_readonly(&self, relation: &Relation, is_calls: bool) -> Option<Uuid> {
        if is_puppet_class_relation(relation)
            && let Some(class) = self
                .resolve_symbol_readonly_typed(
                    &relation.from,
                    &relation.location.file,
                    None,
                    None,
                    Some(NodeType::PuppetClass),
                    None,
                )
                .filter(|id| self.puppet_class_owns(*id, relation))
        {
            return Some(class);
        }
        let expected_callable = is_calls.then_some(NodeType::Function);
        let exact_from = relation.from_identity_discriminator_str();
        let mut from_id = if let Some(identity) = exact_from {
            self.resolve_callable_identity(&relation.from, &relation.location.file, identity)
        } else {
            self.resolve_overloaded_source(
                &relation.from,
                &relation.location.file,
                relation.location.start_line,
            )
            .or_else(|| {
                self.resolve_symbol_readonly_typed(
                    &relation.from,
                    &relation.location.file,
                    None,
                    None,
                    expected_callable,
                    None,
                )
            })
        };
        if from_id.is_none() && exact_from.is_none() {
            from_id =
                self.unique_same_file_symbol(&relation.from, &relation.location.file, is_calls);
        }
        if from_id.is_none() && exact_from.is_none() {
            from_id = self
                .symbols_by_qualified
                .get(&relation.from)
                .and_then(|ids| self.unique_typed(ids, expected_callable));
        }
        if from_id.is_none() && exact_from.is_none() && !is_calls {
            from_id = self.lookup_file_node(&relation.from, &relation.location.file);
        }
        from_id
    }

    /// Read-only Pass-2 endpoint resolution for non-inheritance relations (parallelizable across Rayon workers).
    pub(crate) fn resolve_non_inheritance_relation(
        &self,
        relation: &Relation,
        scratch: &mut Pass2WorkerScratch,
    ) -> NonInheritancePlan {
        if relation.relation_type == RelationType::Calls {
            if relation.import_call.is_some() && !relation.indirect_call {
                return self.resolve_import_plan(relation);
            }
            let cacheable = relation.call_binding == rgctl_plugin_api::CallBinding::Named
                && !relation.indirect_call
                && relation.dispatch.is_none()
                && relation.receiver_type_lookup.is_none()
                && relation.receiver_type_constraints.is_none()
                && relation.extension_receiver_type.is_none()
                && relation.to_qualified_hint.is_none()
                && relation.to_type_hint.is_none()
                && relation.fallback_qualified_hint.is_none()
                && !relation.is_inferred_callable_owner()
                && !relation.lexical_callable_target
                && relation.call_signature.is_none()
                && relation.to_identity_discriminator_str().is_none()
                && relation.argument_identity_discriminator_str().is_none()
                && relation.explicit_generic_arity_val().is_none()
                && relation.to_qualified_hint_origin
                    != rgctl_plugin_api::QualifiedNameOrigin::Package;
            let to_id = if cacheable {
                let lang = relation.language_str();
                if lang == Some("c")
                    && self
                        .unique_same_file_symbol(&relation.to, &relation.location.file, true)
                        .is_none()
                {
                    if let Some(&cached) = scratch.bare_c_call_cache.get(relation.to.as_str()) {
                        cached
                    } else {
                        let resolved = self.resolve_bound_call_target(relation);
                        scratch
                            .bare_c_call_cache
                            .insert(relation.to.clone(), resolved);
                        resolved
                    }
                } else if let Some(file) = self.lookup_file_id(&relation.location.file) {
                    let lang_static = match lang {
                        Some("c") => Some("c"),
                        Some("cpp") => Some("cpp"),
                        Some("java") => Some("java"),
                        Some("python") => Some("python"),
                        Some("javascript") => Some("javascript"),
                        Some("typescript") => Some("typescript"),
                        Some("rust") => Some("rust"),
                        Some("go") => Some("go"),
                        Some("csharp") => Some("csharp"),
                        Some("ruby") => Some("ruby"),
                        Some("php") => Some("php"),
                        Some("kotlin") => Some("kotlin"),
                        Some("groovy") => Some("groovy"),
                        _ => None,
                    };
                    if scratch.file_named_cache_file != Some(file)
                        || scratch.file_named_cache_lang != lang_static
                    {
                        scratch.file_named_cache.clear();
                        scratch.file_named_cache_file = Some(file);
                        scratch.file_named_cache_lang = lang_static;
                    }
                    if lang_static.is_some() {
                        if let Some(&cached) = scratch.file_named_cache.get(relation.to.as_str()) {
                            cached
                        } else {
                            let resolved = self.resolve_bound_call_target(relation);
                            scratch
                                .file_named_cache
                                .insert(relation.to.clone(), resolved);
                            resolved
                        }
                    } else {
                        self.resolve_bound_call_target(relation)
                    }
                } else {
                    self.resolve_bound_call_target(relation)
                }
            } else {
                self.resolve_bound_call_target(relation)
            };
            return NonInheritancePlan::Standard {
                from_id: self.resolve_from_endpoint_readonly(relation, true),
                to_id,
                to_type_hint: relation.to_type_hint.clone(),
                to_qualified_hint: relation.to_qualified_hint.clone(),
                signature_call: relation.language_str() == Some("java")
                    || relation.is_exact_callable_resolution()
                    || relation.call_signature.is_some()
                    || relation.dispatch.is_some(),
            };
        }
        if relation.import_call.is_some() && !relation.indirect_call {
            return self.resolve_import_plan(relation);
        }
        let is_calls = false;
        let lang = relation.language_str();

        let expected_callable = if is_puppet_class_relation(relation) {
            Some(NodeType::PuppetClass)
        } else {
            is_calls.then_some(NodeType::Function)
        };
        let from_id = self.resolve_from_endpoint_readonly(relation, is_calls);
        let (to_type_hint, to_qualified_hint) = self.enrich_go_type_hints(relation);

        let java_call = is_calls && lang == Some("java");
        let target = to_qualified_hint
            .as_deref()
            .or(relation.to_qualified_hint.as_deref())
            .unwrap_or(&relation.to);
        let explicit_to = relation.to_identity_discriminator_str();
        let argument_to = relation.argument_identity_discriminator_str();
        let unresolved_generic = relation.explicit_generic_arity_val().is_some()
            && explicit_to.is_none()
            && relation.call_signature.is_none();

        let mut scoped = if is_calls && !relation.indirect_call && relation.dispatch.is_some() {
            self.resolve_dispatch_call(relation)
        } else if let Some(identity) =
            explicit_to.filter(|_| !is_calls && relation.relation_type == RelationType::Defines)
        {
            Some(self.resolve_callable_identity(target, &relation.location.file, identity))
        } else if is_calls && !relation.indirect_call {
            if explicit_to.is_none() && argument_to.is_none() && relation.call_signature.is_none() {
                if let Some(&cached) = scratch.scoped_none_cache.get(target) {
                    cached
                } else {
                    let res = self.resolve_scoped_callable(
                        target,
                        &relation.location.file,
                        (None, None),
                        java_call,
                        false,
                        Some(relation),
                    );
                    scratch.scoped_none_cache.insert(target.to_owned(), res);
                    res
                }
            } else {
                self.resolve_scoped_callable(
                    target,
                    &relation.location.file,
                    (explicit_to, argument_to),
                    java_call,
                    false,
                    Some(relation),
                )
            }
        } else {
            None
        };

        let inferred_owner = relation.is_inferred_callable_owner();
        if scoped.is_none() && inferred_owner && explicit_to.is_none() {
            scoped = self.resolve_scoped_callable(
                &relation.to,
                &relation.location.file,
                (None, argument_to),
                java_call,
                true,
                Some(relation),
            );
        }
        let exact_id = if unresolved_generic {
            None
        } else if !is_calls
            && relation.to_qualified_hint_origin == rgctl_plugin_api::QualifiedNameOrigin::Package
        {
            self.symbols_by_qualified
                .get(target)
                .and_then(|ids| self.unique_typed(ids, expected_callable))
        } else {
            scoped.flatten()
        };
        let exact_id = exact_id.or_else(|| {
            if !is_calls
                || self
                    .symbols_by_qualified
                    .get(target)
                    .is_some_and(|ids| ids.iter().any(|id| self.is_callable_id(*id)))
            {
                return None;
            }
            let fallback = relation.fallback_qualified_hint.as_deref()?;
            self.resolve_exact_fallback(fallback, relation)
        });
        let signature_call = java_call
            || (is_calls
                && (relation.is_exact_callable_resolution()
                    || relation.call_signature.is_some()
                    || relation.dispatch.is_some()));
        let ambiguous_java = signature_call
            && exact_id.is_none()
            && self
                .symbols_by_qualified
                .get(target)
                .map(SmallVec::as_slice)
                .or_else(|| self.symbols_by_suffix.get(target).map(SmallVec::as_slice))
                .is_some_and(|ids| self.unique_typed(ids, Some(NodeType::Function)).is_none());
        let mut to_id = if exact_id.is_some() {
            exact_id
        } else if relation.indirect_call
            || explicit_to.is_some()
            || relation.to_qualified_hint_origin == rgctl_plugin_api::QualifiedNameOrigin::Package
            || ambiguous_java
            || signature_call
                && (argument_to.is_some()
                    || relation.call_signature.is_some()
                    || scoped == Some(None))
        {
            None
        } else {
            let fn_cache = is_calls.then_some(&mut scratch.bare_fn_cache);
            self.resolve_symbol_readonly_typed(
                &relation.to,
                &relation.location.file,
                to_qualified_hint
                    .as_deref()
                    .or(relation.to_qualified_hint.as_deref()),
                to_type_hint.as_deref().or(relation.to_type_hint.as_deref()),
                expected_callable,
                fn_cache,
            )
        };
        if to_id.is_none() && is_mainframe_relation(relation) {
            to_id = self.unique_same_file_symbol(&relation.to, &relation.location.file, is_calls);
        }
        if to_id.is_none()
            && relation.to_qualified_hint_origin != rgctl_plugin_api::QualifiedNameOrigin::Package
        {
            if let Some(id) = self.lookup_file_node(&relation.to, &relation.location.file) {
                to_id = Some(id);
            } else if relation
                .to_type_hint
                .as_deref()
                .is_some_and(|hint| hint.eq_ignore_ascii_case("file"))
            {
                return NonInheritancePlan::Skip;
            }
        }

        NonInheritancePlan::Standard {
            from_id,
            to_id,
            to_type_hint,
            to_qualified_hint,
            signature_call,
        }
    }

    /// Sequentially materialize external stubs (if needed), park unresolved relations, and commit the edge.
    pub(crate) fn apply_non_inheritance_plan(
        &mut self,
        relation: &Relation,
        plan: NonInheritancePlan,
        runtime_stub_qns: &mut FxHashSet<String>,
    ) -> Result<()> {
        match plan {
            NonInheritancePlan::Skip => Ok(()),
            NonInheritancePlan::Imported {
                from_id,
                binding_id,
                to_id,
            } => {
                self.apply_import_plan(relation, from_id, binding_id, to_id);
                Ok(())
            }
            NonInheritancePlan::Standard {
                from_id,
                mut to_id,
                to_type_hint,
                to_qualified_hint,
                signature_call,
            } => {
                // Reconcile rare case where an earlier non-inheritance relation in Pass 2 created
                // an external stub in `symbols_by_qualified` that a later relation references.
                if !runtime_stub_qns.is_empty() && (from_id.is_none() || to_id.is_none()) {
                    let target_probe = to_qualified_hint
                        .as_deref()
                        .or(relation.to_qualified_hint.as_deref())
                        .unwrap_or(&relation.to);
                    let touches_stub = (from_id.is_none()
                        && runtime_stub_qns.contains(relation.from.as_str()))
                        || (to_id.is_none()
                            && (runtime_stub_qns.contains(target_probe)
                                || runtime_stub_qns.contains(relation.to.as_str())
                                || to_type_hint
                                    .as_deref()
                                    .or(relation.to_type_hint.as_deref())
                                    .is_some_and(|h| {
                                        runtime_stub_qns.contains(h)
                                            || runtime_stub_qns.contains(type_simple_name(h))
                                    })));
                    if touches_stub {
                        return self.add_relation_recording_stubs(relation, Some(runtime_stub_qns));
                    }
                }
                self.finish_resolved_relation(
                    relation,
                    from_id,
                    &mut to_id,
                    to_type_hint,
                    to_qualified_hint,
                    signature_call,
                    Some(runtime_stub_qns),
                )
            }
        }
    }

    /// Add a relation between symbols when endpoints resolve.
    ///
    /// For allowlisted relation kinds, missing endpoints become deduplicated
    /// external stub nodes (`is_external_stub`) so Instantiates / JPMS /
    /// AnnotatedWith edges survive into GQL. Field-like `References` are not
    /// stubbed (they must not invent Class nodes named like fields).
    ///
    /// Unresolved or stubbed `Calls`/`Uses`/`Extends`/`Implements`/`Injects`
    /// from in-repo nodes are also parked for cross-repo `rgctl merge`.
    pub fn add_relation(&mut self, relation: &Relation) -> Result<()> {
        self.add_relation_recording_stubs(relation, None)
    }

    fn add_relation_recording_stubs(
        &mut self,
        relation: &Relation,
        runtime_stub_qns: Option<&mut FxHashSet<String>>,
    ) -> Result<()> {
        if relation.relation_type == RelationType::Calls {
            self.prepare_dispatch();
            let plan =
                self.resolve_non_inheritance_relation(relation, &mut Pass2WorkerScratch::default());
            return match plan {
                NonInheritancePlan::Imported {
                    from_id,
                    binding_id,
                    to_id,
                } => {
                    self.apply_import_plan(relation, from_id, binding_id, to_id);
                    Ok(())
                }
                NonInheritancePlan::Standard {
                    from_id,
                    mut to_id,
                    to_type_hint,
                    to_qualified_hint,
                    signature_call,
                } => self.finish_resolved_relation(
                    relation,
                    from_id,
                    &mut to_id,
                    to_type_hint,
                    to_qualified_hint,
                    signature_call,
                    runtime_stub_qns,
                ),
                _ => Ok(()),
            };
        }
        if relation.import_call.is_some() && !relation.indirect_call {
            if let NonInheritancePlan::Imported {
                from_id,
                binding_id,
                to_id,
            } = self.resolve_import_plan(relation)
            {
                self.apply_import_plan(relation, from_id, binding_id, to_id);
            }
            return Ok(());
        }
        let is_calls = relation.relation_type == RelationType::Calls;
        let lang = relation.language_str();
        if is_calls
            && lang == Some("c")
            && !self.c_preferred_impl.contains_key(&relation.to)
            && self
                .unique_same_file_symbol(&relation.to, &relation.location.file, true)
                .is_none()
            && !self.suffix_resolve_cache.contains_key(&relation.to)
        {
            let can_resolve = self.symbols_by_suffix.get(&relation.to).is_some_and(|ids| {
                self.unique_typed(ids, Some(NodeType::Function)).is_some()
                    || single_c_preferred_impl(
                        ids,
                        &self.symbol_files,
                        &self.interned_file_is_dot_c,
                        &self.declaration_ids,
                    )
                    .is_some()
            });
            if !can_resolve {
                let mut from_id = self.resolve_symbol_tracked_typed(
                    &relation.from,
                    &relation.location.file,
                    None,
                    None,
                    Some(NodeType::Function),
                );
                if from_id.is_none() {
                    from_id =
                        self.unique_same_file_symbol(&relation.from, &relation.location.file, true);
                }
                if from_id.is_none() {
                    from_id = self
                        .symbols_by_qualified
                        .get(&relation.from)
                        .and_then(|ids| self.unique_typed(ids, Some(NodeType::Function)));
                }
                if let Some(from) = from_id {
                    self.park_relation_if_needed(
                        relation,
                        from,
                        None,
                        relation.to_type_hint.clone(),
                        relation.to_qualified_hint.clone(),
                    );
                }
                return Ok(());
            }
        }

        let expected_callable = if is_puppet_class_relation(relation) {
            Some(NodeType::PuppetClass)
        } else {
            is_calls.then_some(NodeType::Function)
        };
        let from_expected_callable = is_calls.then_some(NodeType::Function);
        let exact_from = relation.from_identity_discriminator_str();
        let mut from_id = if let Some(identity) = exact_from {
            self.resolve_callable_identity(&relation.from, &relation.location.file, identity)
        } else {
            self.resolve_overloaded_source(
                &relation.from,
                &relation.location.file,
                relation.location.start_line,
            )
            .or_else(|| {
                self.resolve_symbol_tracked_typed(
                    &relation.from,
                    &relation.location.file,
                    None,
                    None,
                    from_expected_callable,
                )
            })
        };
        if from_id.is_none() && exact_from.is_none() {
            from_id =
                self.unique_same_file_symbol(&relation.from, &relation.location.file, is_calls);
        }
        if from_id.is_none() && exact_from.is_none() {
            from_id = self
                .symbols_by_qualified
                .get(&relation.from)
                .and_then(|ids| self.unique_typed(ids, from_expected_callable));
        }
        if from_id.is_none() && exact_from.is_none() && !is_calls {
            from_id = self.lookup_file_node(&relation.from, &relation.location.file);
        }

        if is_puppet_class_relation(relation)
            && let Some(class) = self
                .resolve_symbol_readonly_typed(
                    &relation.from,
                    &relation.location.file,
                    None,
                    None,
                    Some(NodeType::PuppetClass),
                    None,
                )
                .filter(|id| self.puppet_class_owns(*id, relation))
        {
            from_id = Some(class);
        }

        let (to_type_hint, to_qualified_hint) = self.enrich_go_type_hints(relation);

        let java_call = is_calls && lang == Some("java");
        let target = to_qualified_hint
            .as_deref()
            .or(relation.to_qualified_hint.as_deref())
            .unwrap_or(&relation.to);
        let explicit_to = relation.to_identity_discriminator_str();
        let argument_to = relation.argument_identity_discriminator_str();
        let unresolved_generic = relation.explicit_generic_arity_val().is_some()
            && explicit_to.is_none()
            && relation.call_signature.is_none();
        let mut scoped = if is_calls && !relation.indirect_call && relation.dispatch.is_some() {
            self.resolve_dispatch_call(relation)
        } else if let Some(identity) =
            explicit_to.filter(|_| !is_calls && relation.relation_type == RelationType::Defines)
        {
            Some(self.resolve_callable_identity(target, &relation.location.file, identity))
        } else if is_calls && !relation.indirect_call {
            self.resolve_scoped_callable(
                target,
                &relation.location.file,
                (explicit_to, argument_to),
                java_call,
                false,
                Some(relation),
            )
        } else {
            None
        };
        let inferred_owner = relation.is_inferred_callable_owner();
        if scoped.is_none() && inferred_owner && explicit_to.is_none() {
            scoped = self.resolve_scoped_callable(
                &relation.to,
                &relation.location.file,
                (None, argument_to),
                java_call,
                true,
                Some(relation),
            );
        }
        let exact_id = if unresolved_generic {
            None
        } else if !is_calls
            && relation.to_qualified_hint_origin == rgctl_plugin_api::QualifiedNameOrigin::Package
        {
            self.symbols_by_qualified
                .get(target)
                .and_then(|ids| self.unique_typed(ids, expected_callable))
        } else {
            scoped.flatten()
        };
        let exact_id = exact_id.or_else(|| {
            if !is_calls
                || self
                    .symbols_by_qualified
                    .get(target)
                    .is_some_and(|ids| ids.iter().any(|id| self.is_callable_id(*id)))
            {
                return None;
            }
            let fallback = relation.fallback_qualified_hint.as_deref()?;
            self.resolve_exact_fallback(fallback, relation)
        });
        let signature_call = java_call
            || (is_calls
                && (relation.is_exact_callable_resolution()
                    || relation.call_signature.is_some()
                    || relation.dispatch.is_some()));
        let ambiguous_java = signature_call
            && exact_id.is_none()
            && self
                .symbols_by_qualified
                .get(target)
                .map(SmallVec::as_slice)
                .or_else(|| self.symbols_by_suffix.get(target).map(SmallVec::as_slice))
                .is_some_and(|ids| self.unique_typed(ids, Some(NodeType::Function)).is_none());
        let mut to_id = if exact_id.is_some() {
            exact_id
        } else if relation.indirect_call
            || explicit_to.is_some()
            || relation.to_qualified_hint_origin == rgctl_plugin_api::QualifiedNameOrigin::Package
            || ambiguous_java
            || signature_call
                && (argument_to.is_some()
                    || relation.call_signature.is_some()
                    || scoped == Some(None))
        {
            None
        } else {
            self.resolve_symbol_tracked_with_mro(
                &relation.to,
                &relation.location.file,
                to_qualified_hint
                    .as_deref()
                    .or(relation.to_qualified_hint.as_deref()),
                to_type_hint.as_deref().or(relation.to_type_hint.as_deref()),
                expected_callable,
                !is_inheritance_relation(relation.relation_type),
            )
        };
        if to_id.is_none() && is_mainframe_relation(relation) {
            to_id = self.unique_same_file_symbol(&relation.to, &relation.location.file, is_calls);
        }
        if to_id.is_none()
            && relation.to_qualified_hint_origin != rgctl_plugin_api::QualifiedNameOrigin::Package
        {
            if let Some(id) = self.lookup_file_node(&relation.to, &relation.location.file) {
                to_id = Some(id);
            } else if relation
                .to_type_hint
                .as_deref()
                .is_some_and(|hint| hint.eq_ignore_ascii_case("file"))
            {
                return Ok(());
            }
        }

        if is_inheritance_relation(relation.relation_type)
            && let Some(to) = to_id
            && !(is_puppet_class_relation(relation)
                && self.node_types.get(&to) == Some(&NodeType::PuppetClass))
            && !matches!(
                self.node_types.get(&to),
                Some(
                    NodeType::Class
                        | NodeType::Struct
                        | NodeType::Enum
                        | NodeType::Interface
                        | NodeType::Module
                        | NodeType::Annotation
                        | NodeType::TypeAlias
                )
            )
        {
            to_id = None;
        }

        self.finish_resolved_relation(
            relation,
            from_id,
            &mut to_id,
            to_type_hint,
            to_qualified_hint,
            signature_call,
            runtime_stub_qns,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_resolved_relation(
        &mut self,
        relation: &Relation,
        from_id: Option<Uuid>,
        to_id: &mut Option<Uuid>,
        to_type_hint: Option<String>,
        to_qualified_hint: Option<String>,
        signature_call: bool,
        mut runtime_stub_qns: Option<&mut FxHashSet<String>>,
    ) -> Result<()> {
        if relation.language_str() == Some("csharp")
            && is_inheritance_relation(relation.relation_type)
            && let Some(owner) = from_id.filter(|id| self.dispatch_type_kinds.contains_key(id))
            && !to_id.as_ref().is_some_and(|id| {
                self.dispatch_type_kinds.contains_key(id) && !self.external_stub_ids.contains(id)
            })
        {
            // An unavailable ancestor can supply a better overload. A stub
            // preserves the written relationship, not a complete member set.
            self.csharp_incomplete_bases.insert(owner);
        }
        if relation.indirect_call
            || (relation.relation_type == RelationType::Calls
                && relation.call_binding == rgctl_plugin_api::CallBinding::Unresolved)
        {
            // Lexical values are not external declaration names. Keep the raw
            // fact and diagnostics, but never commit or park a guessed target
            // for a later name-based module merge.
            *to_id = None;
        }
        if !relation.indirect_call
            && relation.relation_type != RelationType::Calls
            && relation_allows_external_stub(relation)
        {
            // Only stub unresolved *targets*. Stubbing missing `from` when
            // resolution is ambiguous invents phantom callers and inflates
            // Function counts on large Java repos.
            if from_id.is_some() && to_id.is_none() {
                let md_url = (!relation.metadata.is_null()
                    && relation.metadata.get("kind").and_then(|v| v.as_str())
                        == Some("markdown_link"))
                .then(|| {
                    relation
                        .metadata
                        .get("url")
                        .and_then(|v| v.as_str())
                        .map(|u| u.trim().trim_start_matches("./"))
                        .filter(|u| !u.is_empty())
                })
                .flatten();
                let stub_name = md_url.unwrap_or(&relation.to);
                let qn = md_url.or_else(|| {
                    to_qualified_hint
                        .as_deref()
                        .or(relation.to_qualified_hint.as_deref())
                });
                let target_nt = stub_node_type_for_target(relation);
                let shadows_in_repo = match qn {
                    Some(q) => {
                        self.has_in_repo_qualified_candidate(q, target_nt)
                            || (q == stub_name && self.has_in_repo_candidate(stub_name, target_nt))
                    }
                    None => self.has_in_repo_candidate(stub_name, target_nt),
                };
                if !shadows_in_repo {
                    let prev_stubs = self.external_stub_ids.len();
                    let id = self.ensure_external_stub(stub_name, qn, target_nt);
                    if self.external_stub_ids.len() > prev_stubs
                        && let Some(ref mut stub_qns) = runtime_stub_qns
                    {
                        let effective_qn = qn.filter(|s| !s.is_empty()).unwrap_or(stub_name);
                        stub_qns.insert(effective_qn.to_string());
                        stub_qns.insert(type_simple_name(effective_qn).to_string());
                    }
                    *to_id = Some(id);
                }
            }
        }

        // Binding and extension/member precedence were selected by the shared
        // resolver. Commit only real eligible callables; do not reinterpret an
        // ordinary member as the provisional extension it took precedence over.
        if relation.relation_type == RelationType::Calls
            && let Some(to) = *to_id
            && !self.call_base_candidate_eligible(&to, relation)
        {
            *to_id = None;
        }

        let effective_qualified_hint = to_qualified_hint
            .clone()
            .or_else(|| relation.to_qualified_hint.clone());
        let call_parkable = match relation.call_binding {
            rgctl_plugin_api::CallBinding::Named => true,
            rgctl_plugin_api::CallBinding::Receiver | rgctl_plugin_api::CallBinding::Qualified => {
                effective_qualified_hint.is_some()
            }
            rgctl_plugin_api::CallBinding::Unresolved => false,
        };
        if let Some(from) = from_id
            && !relation.indirect_call
            && (relation.relation_type != RelationType::Calls || call_parkable)
        {
            self.park_relation_if_needed(
                relation,
                from,
                *to_id,
                to_type_hint
                    .clone()
                    .or_else(|| relation.to_type_hint.clone())
                    .or_else(|| {
                        if relation.metadata.is_null() {
                            None
                        } else {
                            relation
                                .metadata
                                .get("to_type_hint")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                        }
                    }),
                effective_qualified_hint,
            );
        }

        if signature_call && (from_id.is_none() || to_id.is_none()) {
            self.unresolved_calls += 1;
            if self.callable_resolution_samples.len() < crate::callable_resolution::DIAGNOSTIC_LIMIT
            {
                let mut sample = relation.clone();
                if !sample.metadata.is_object() {
                    sample.metadata = serde_json::Value::Object(serde_json::Map::new());
                }
                sample.metadata["resolution_reason"] = if relation.indirect_call {
                    "The callee is a lexical value; direct declaration lookup is not applicable"
                } else {
                    "No unique canonical callable matched the available source evidence; no name-only overload fallback was applied"
                }.into();
                self.callable_resolution_samples.push(sample);
            }
        }

        if let (Some(from), Some(to)) = (from_id, *to_id) {
            let mut edge_type = relation_type_to_edge_type(relation.relation_type);
            let target_is_interface_node =
                self.node_types.get(&to).copied() == Some(NodeType::Interface);
            if edge_type == EdgeType::Extends
                && target_is_interface_node
                && matches!(
                    self.node_types.get(&from).copied(),
                    Some(NodeType::Class | NodeType::Module)
                )
            {
                edge_type = EdgeType::Implements;
            }
            let spilling = self.spill.is_some();
            let mut edge = Edge::new(from, to, edge_type);
            // P3: no `edge.properties` while spilling. `call_site_line` has a pad
            // column, so it goes straight into the spill key instead.
            let spill_pad = if spilling && relation.relation_type == RelationType::Calls {
                rgctl_graph::segmented_spill::call_site_line_pad(relation.location.start_line)
            } else {
                [0u8; 7]
            };
            if !spilling && relation.relation_type == RelationType::Calls {
                edge = edge.with_property(
                    "call_site_line".to_string(),
                    relation.location.start_line.to_string(),
                );
                // Persist receiver type / callee for post-ingest MRO retargeting (in-memory mode).
                let hint = to_type_hint
                    .as_deref()
                    .or(relation.to_type_hint.as_deref())
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("file"));
                if let Some(h) = hint {
                    edge = edge.with_property("to_type_hint".to_string(), h.to_string());
                }
                let callee = relation
                    .to
                    .rsplit(['.', ':', '#'])
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(relation.to.as_str());
                if !callee.is_empty() {
                    edge = edge.with_property("callee".to_string(), callee.to_string());
                }
            }
            if is_inheritance_relation(relation.relation_type) {
                self.record_dispatch_base(from, to, relation);
            }
            if relation.relation_type == RelationType::AnnotatedWith
                && !relation.metadata.is_null()
                && let Some(args) = relation
                    .metadata
                    .get("arguments")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            {
                let ann = relation
                    .to
                    .rsplit(['.', '/', ':'])
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(relation.to.as_str());
                if !spilling {
                    edge = edge.with_property("arguments".into(), args.to_string());
                }
                self.annotation_args.push(AnnotationArgEntry {
                    source_id: from.to_string(),
                    annotation: ann.to_string(),
                    arguments: args.to_string(),
                });
            }
            if !spilling
                && !relation.metadata.is_null()
                && matches!(
                    relation.relation_type,
                    RelationType::ExposesRoute | RelationType::Injects
                )
            {
                for key in [
                    "http_method",
                    "route_path",
                    "framework",
                    "rule_id",
                    "call_context",
                ] {
                    if let Some(v) = relation
                        .metadata
                        .get(key)
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        edge = edge.with_property(key.to_string(), v.to_string());
                    }
                }
            }
            if relation.relation_type == RelationType::Injects
                && !relation.metadata.is_null()
                && let Some(target_vocab) = relation
                    .metadata
                    .get("target_vocab")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            {
                self.append_target_vocab(to, target_vocab);
            }
            self.commit_edge_with_spill_pad(edge, spill_pad);
        }
        Ok(())
    }

    /// Append `target_vocab` tokens onto an in-repo Injects target's `semantic_tags` in O(1).
    fn append_target_vocab(&mut self, to: Uuid, target_vocab: &str) {
        if self.spill.is_some() {
            return;
        }
        if self.node_index_by_id.is_empty() && !self.nodes.is_empty() {
            self.node_index_by_id.reserve(self.nodes.len());
            for (idx, n) in self.nodes.iter().enumerate() {
                self.node_index_by_id.insert(n.id, idx);
            }
        }
        let Some(&idx) = self.node_index_by_id.get(&to) else {
            return;
        };
        let Some(node) = self.nodes.get_mut(idx) else {
            return;
        };
        if node.properties.get("is_external_stub").map(String::as_str) == Some("true") {
            return;
        }
        let existing = node
            .properties
            .get("semantic_tags")
            .cloned()
            .unwrap_or_default();
        let mut parts: Vec<&str> = existing
            .split_whitespace()
            .chain(target_vocab.split_whitespace())
            .filter(|t| !t.is_empty())
            .collect();
        parts.sort_unstable();
        parts.dedup();
        let merged = parts.join(" ");
        node.properties
            .insert("semantic_tags".to_string(), merged.clone());
        let bloom = build_token_bloom(
            &node.name,
            node.qualified_name.as_deref(),
            node.signature_text(),
            None,
            Some(merged.as_str()),
        );
        let mut cur = node.token_bloom.unwrap_or([0; 4]);
        for (slot, b) in cur.iter_mut().zip(bloom) {
            *slot |= b;
        }
        node.token_bloom = Some(cur);
    }

    /// Compatibility lookup over the same prepared declaration-identity index.
    fn resolve_via_mro(&mut self, type_name: &str, method: &str, skip_self: bool) -> Option<Uuid> {
        self.prepare_dispatch();
        self.resolve_via_mro_ref(type_name, method, skip_self)
    }

    fn resolve_via_mro_ref(&self, type_name: &str, method: &str, _skip_self: bool) -> Option<Uuid> {
        let owner = self.resolve_dispatch_type(type_name, None)?;
        // Own members were already checked with exact overload evidence. Never
        // collapse an ambiguous direct family through the compatibility path.
        self.override_resolver.resolve_method(owner, method, true)
    }

    /// Emit `EdgeType::Overrides` for every subtype method that shadows an ancestor.
    ///
    /// Call after inheritance relations are committed (end of pass 2).
    pub fn emit_mro_overrides(&mut self) {
        self.prepare_dispatch();
        for (child, parent) in self.override_resolver.override_pairs() {
            self.commit_edge(Edge::new(child, parent, EdgeType::Overrides));
        }
    }

    /// Resolve a file path string to a registered File node (absolute/relative tolerant).
    fn lookup_file_node(&self, path_str: &str, anchor_file: &str) -> Option<Uuid> {
        let target = normalize_file_key(path_str);
        if !target.is_empty()
            && let Some(id) = self.file_path_lookup.get(&target)
        {
            return Some(*id);
        }
        let anchor = Path::new(anchor_file);
        if let Some(parent) = anchor.parent() {
            let joined = normalize_file_key(&join_path_normalized(parent, path_str));
            if !joined.is_empty() {
                return self.file_path_lookup.get(&joined).copied();
            }
        }
        None
    }

    fn has_in_repo_qualified_candidate(&self, qn: &str, target_nt: NodeType) -> bool {
        self.symbols_by_qualified.get(qn).is_some_and(|ids| {
            ids.iter().any(|id| {
                !self.external_stub_ids.contains(id)
                    && self.node_types.get(id).copied() == Some(target_nt)
            })
        })
    }

    fn has_in_repo_candidate(&self, name: &str, target_nt: NodeType) -> bool {
        let check_key = |k: &str| -> bool {
            self.symbols_by_suffix.get(k).is_some_and(|ids| {
                ids.iter().any(|id| {
                    !self.external_stub_ids.contains(id)
                        && self.node_types.get(id).copied() == Some(target_nt)
                })
            })
        };
        if check_key(name) {
            return true;
        }
        let simple = name
            .rsplit(['.', '/', ':', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(name);
        simple != name && check_key(simple)
    }

    /// Create or reuse a stub node for an unresolved relation endpoint.
    ///
    /// External stubs are indexed under `symbols_by_qualified` / `symbol_index` only —
    /// never `symbols_by_suffix` — so a stub cannot hijack bare simple-name lookups (#125).
    fn ensure_external_stub(
        &mut self,
        name: &str,
        qualified_hint: Option<&str>,
        node_type: NodeType,
    ) -> Uuid {
        // Preserve full HTTP route names — `rsplit` on `/` would turn
        // `"GET /api/users/{id}"` into `"{id}"`.
        let is_route_stub = qualified_hint.is_some_and(|h| h.starts_with("route::"))
            || name.starts_with('/')
            || [
                "GET ", "POST ", "PUT ", "DELETE ", "PATCH ", "OPTIONS ", "HEAD ", "ANY ",
            ]
            .iter()
            .any(|p| name.starts_with(p));
        let simple = if is_route_stub {
            name
        } else {
            name.rsplit(['.', '/', ':', '\\'])
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(name)
        };
        let qn = qualified_hint
            .filter(|s| !s.is_empty())
            .unwrap_or(name)
            .to_string();

        let compatible = |id: &Uuid| {
            let Some(kind) = self.node_types.get(id) else {
                return false;
            };
            if matches!(
                node_type,
                NodeType::Class | NodeType::Interface | NodeType::Annotation
            ) {
                matches!(
                    kind,
                    NodeType::Class
                        | NodeType::Struct
                        | NodeType::Enum
                        | NodeType::Interface
                        | NodeType::Module
                        | NodeType::Annotation
                        | NodeType::TypeAlias
                )
            } else {
                *kind == node_type
            }
        };
        // Prefer an existing unique resolution (another stub or late symbol).
        if let Some(id) = self
            .symbols_by_qualified
            .get(&qn)
            .and_then(|ids| unique_matching(ids, compatible))
        {
            return id;
        }
        // Only coalesce via bare suffix when the caller did not provide a distinct QN.
        // Otherwise `com.foo.Builder` and `org.bar.Builder` would collapse.
        if qualified_hint.is_none() {
            if let Some(id) = self
                .symbols_by_suffix
                .get(name)
                .and_then(|ids| unique_matching(ids, compatible))
            {
                return id;
            }
            if name != simple
                && let Some(id) = self
                    .symbols_by_suffix
                    .get(simple)
                    .and_then(|ids| unique_matching(ids, compatible))
            {
                return id;
            }
        }

        const STUB_FILE: &str = "<external>";
        let stub_file_intern = self.intern_file(STUB_FILE);
        if let Some(id) = self.get_symbol_id(stub_file_intern, &qn, node_type) {
            self.external_stub_ids.insert(id);
            return id;
        }

        let file_id = self.ensure_file_node(Path::new(STUB_FILE));
        // JPMS / dotted module ids keep the full name; types use the last segment.
        // Route stubs keep the full `"METHOD /path"` display name.
        let display_name = if node_type == NodeType::Module {
            qn.clone()
        } else {
            simple.to_string()
        };
        let mut node = Node::new(node_type, display_name)
            .with_qualified_name(qn.clone())
            .with_file_path(STUB_FILE.to_string())
            .with_property("is_external_stub".to_string(), "true".to_string());
        if is_route_stub {
            node = node.with_label("route".to_string());
        }
        let id = node.id;
        if node_type == NodeType::Function && !self.node_types.contains_key(&id) {
            self.hot_functions.push(HotFunctionSummary {
                id,
                cyclomatic: 1,
                cognitive: 1,
                loc: 0,
                token_bloom: node.token_bloom,
            });
        }
        self.symbol_index.insert(
            (stub_file_intern, qn.clone().into_boxed_str(), node_type),
            id,
        );
        self.external_stub_ids.insert(id);
        self.symbols_by_qualified.entry(qn).or_default().push(id);
        self.commit_node(node);
        self.add_edge(id, file_id, EdgeType::DefinedIn);
        self.add_edge(file_id, id, EdgeType::Contains);
        id
    }

    /// Park unresolved / external-stub targets for cross-repo merge when applicable.
    fn park_relation_if_needed(
        &mut self,
        relation: &Relation,
        from_id: Uuid,
        to_id: Option<Uuid>,
        to_type_hint: Option<String>,
        to_qualified_hint: Option<String>,
    ) {
        if !is_parkable_relation(relation.relation_type) {
            return;
        }
        let stub_node_id = to_id.filter(|id| self.is_external_stub_id(*id));
        let unresolved = to_id.is_none();
        if !unresolved && stub_node_id.is_none() {
            return;
        }

        let file_path = &relation.location.file;
        let import_module_hint =
            self.lookup_import_module_hint(file_path, &relation.to, to_type_hint.as_deref());

        let identity = relation
            .to_identity_discriminator_str()
            .map(str::to_owned)
            .or_else(|| {
                relation
                    .argument_identity_discriminator_str()
                    .map(|arguments| format!("args:{arguments}"))
            });
        let to_qualified_hint = identity
            .map(|identity| {
                format!(
                    "{}\u{1f}{identity}",
                    to_qualified_hint.as_deref().unwrap_or(&relation.to)
                )
            })
            .or(to_qualified_hint);

        self.parked_relations.push(ParkedRelationRecord {
            from_node_id: from_id,
            from_qualified_name: relation.from.clone(),
            from_file: file_path.clone(),
            to_name: relation.to.clone(),
            to_qualified_hint,
            to_type_hint,
            import_module_hint,
            relation_type: relation.relation_type,
            call_site_line: relation.location.start_line as u32,
            stub_node_id,
        });
    }

    #[inline]
    fn is_external_stub_id(&self, id: Uuid) -> bool {
        self.external_stub_ids.contains(&id)
    }

    fn lookup_import_module_hint(
        &self,
        file_path: &str,
        to_name: &str,
        to_type_hint: Option<&str>,
    ) -> Option<String> {
        let by_file = self.file_imports_index.get(file_path)?;
        if let Some(module) = by_file.get(to_name) {
            return Some(module.clone());
        }
        if let Some(hint) = to_type_hint {
            if let Some(module) = by_file.get(hint) {
                return Some(module.clone());
            }
            let simple_hint = type_simple_name(hint);
            if simple_hint != hint
                && let Some(module) = by_file.get(simple_hint)
            {
                return Some(module.clone());
            }
        }
        // `UserService.charge` / `UserService::charge` / `Vendor\Client::charge` → bind on receiver prefix.
        let clean_target = to_name.trim_start_matches('\\');
        let prefix = clean_target
            .split(['.', ':', '\\'])
            .next()
            .filter(|s| !s.is_empty() && *s != clean_target);
        if let Some(prefix) = prefix
            && let Some(module) = by_file.get(prefix)
        {
            return Some(module.clone());
        }
        // Wildcard import fallback.
        by_file.get("*").cloned()
    }

    /// Bounded diagnostic evidence for missing or ambiguous canonical calls.
    pub fn take_callable_resolution_report(
        &mut self,
    ) -> crate::callable_resolution::CallableResolutionReport {
        let unresolved_calls = std::mem::take(&mut self.unresolved_calls);
        let mut samples = std::mem::take(&mut self.callable_resolution_samples);
        samples.sort_by(|a, b| {
            (
                &a.location.file,
                a.location.start_line,
                a.location.start_column,
                &a.from,
                &a.to,
            )
                .cmp(&(
                    &b.location.file,
                    b.location.start_line,
                    b.location.start_column,
                    &b.from,
                    &b.to,
                ))
        });
        crate::callable_resolution::CallableResolutionReport {
            schema_version: 1,
            unresolved_calls,
            samples_truncated: unresolved_calls > samples.len(),
            samples,
        }
    }

    pub fn take_parked_relations(&mut self) -> Vec<ParkedRelationRecord> {
        std::mem::take(&mut self.parked_relations)
    }

    /// Late-bind Go `recv.field.Method` using field Variable nodes from Pass 1.
    fn enrich_go_type_hints(&self, relation: &Relation) -> (Option<String>, Option<String>) {
        if relation.to_type_hint.is_some() || relation.metadata.is_null() {
            return (None, None);
        }
        let lang = relation.language_str();
        if lang != Some("go") {
            return (None, None);
        }
        let Some(recv_ty) = relation
            .metadata
            .get("go_recv_type")
            .and_then(|v| v.as_str())
        else {
            return (None, None);
        };
        let Some(field) = relation.metadata.get("go_field").and_then(|v| v.as_str()) else {
            return (None, None);
        };
        let callee = relation
            .metadata
            .get("go_callee")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| {
                relation
                    .to
                    .split('.')
                    .next_back()
                    .unwrap_or(relation.to.as_str())
            });

        let Some(ty) = self
            .field_type_index
            .get(&format!("{recv_ty}.{field}"))
            .cloned()
        else {
            return (None, None);
        };
        let qh = format!("{ty}.{callee}");
        (Some(ty), Some(qh))
    }

    /// Link code to a configuration key or environment variable usage.
    pub fn link_config_usage(
        &mut self,
        file_path: &str,
        line: usize,
        key: &str,
        usage_type: ConfigUsageKind,
    ) {
        let file_id = self.file_nodes.get(file_path).copied();
        let code_node = self
            .find_symbol_at_line_tracked(file_path, line)
            .or(file_id);

        let Some(from_id) = code_node else {
            return;
        };

        let target_id = match usage_type {
            ConfigUsageKind::EnvVar => Some(self.ensure_env_node(key)),
            // v1: only link when a ConfigKey already exists — do not invent stubs.
            ConfigUsageKind::ConfigKey => self.find_existing_config_key(key),
        };

        let Some(target_id) = target_id else {
            return;
        };

        self.add_edge(from_id, target_id, EdgeType::UsesConfig);
    }

    /// Resolve an already-ingested ConfigKey by exact or normalized key path.
    fn find_existing_config_key(&self, key: &str) -> Option<Uuid> {
        // Match on the key-path tail without allocating `format!("::{key}")` per probe.
        for (lookup, id) in &self.config_key_nodes {
            if lookup.rsplit("::").next() == Some(key) {
                return Some(*id);
            }
        }
        let norm = crate::usage_detector::ConfigUsageDetector::normalize_key(key);
        for (lookup, id) in &self.config_key_nodes {
            let existing = lookup.rsplit("::").next().unwrap_or(lookup);
            if crate::usage_detector::ConfigUsageDetector::normalize_key(existing) == norm {
                return Some(*id);
            }
        }
        None
    }

    fn ensure_env_node(&mut self, key: &str) -> Uuid {
        if let Some(id) = self.env_nodes.get(key) {
            return *id;
        }

        let mut node = Node::new(NodeType::Variable, key.to_string())
            .with_label("env".to_string())
            .with_property("env_var".to_string(), key.to_string());
        node.id = rgctl_graph::stable_key::deterministic_node_id(
            Some("<env>"),
            key,
            NodeType::Variable,
            Some(&format!("env::{key}")),
        );

        let id = node.id;
        self.env_nodes.insert(key.to_string(), id);
        self.commit_node(node);
        id
    }

    #[allow(dead_code)] // retained for future stub policy / tests
    fn ensure_config_key_node(&mut self, key: &str, file_path: &str) -> Uuid {
        let lookup = format!("{file_path}::{key}");
        if let Some(id) = self.config_key_nodes.get(&lookup) {
            return *id;
        }

        let node =
            Node::new(NodeType::ConfigKey, key.to_string()).with_file_path(file_path.to_string());
        let id = node.id;
        self.config_key_nodes.insert(lookup, id);
        self.commit_node(node);
        id
    }

    fn find_symbol_at_line_tracked(&mut self, file_path: &str, line: usize) -> Option<Uuid> {
        use std::time::Instant;

        let start = Instant::now();
        self.resolution_stats.line_lookups += 1;

        let result = if self.spill.is_some() {
            self.file_line_spans.get(file_path).and_then(|spans| {
                spans
                    .iter()
                    .filter(|s| s.start <= line && s.end >= line)
                    .max_by_key(|s| s.start)
                    .map(|s| s.id)
            })
        } else {
            self.nodes
                .iter()
                .filter(|n| n.file_path.as_deref() == Some(file_path))
                .filter(|n| {
                    n.start_line
                        .map(|start| start <= line && n.end_line.unwrap_or(start) >= line)
                        .unwrap_or(false)
                })
                .max_by_key(|n| n.start_line.unwrap_or(0))
                .map(|n| n.id)
        };

        self.resolution_stats.line_lookup_time += start.elapsed();
        result
    }

    #[allow(dead_code)]
    fn find_symbol_at_line(&self, file_path: &str, line: usize) -> Option<Uuid> {
        if self.spill.is_some() {
            return self.file_line_spans.get(file_path).and_then(|spans| {
                spans
                    .iter()
                    .filter(|s| s.start <= line && s.end >= line)
                    .max_by_key(|s| s.start)
                    .map(|s| s.id)
            });
        }
        self.nodes
            .iter()
            .filter(|n| n.file_path.as_deref() == Some(file_path))
            .filter(|n| {
                n.start_line
                    .map(|start| start <= line && n.end_line.unwrap_or(start) >= line)
                    .unwrap_or(false)
            })
            .max_by_key(|n| n.start_line.unwrap_or(0))
            .map(|n| n.id)
    }

    fn is_callable_id(&self, id: Uuid) -> bool {
        self.node_types
            .get(&id)
            .copied()
            .is_some_and(is_callable_kind)
    }

    fn matches_expected(&self, id: &Uuid, expected: Option<NodeType>) -> bool {
        match expected {
            None => self.node_types.get(id) != Some(&NodeType::Import),
            Some(NodeType::Function) => self.is_callable_id(*id),
            Some(kind) => self.node_types.get(id) == Some(&kind),
        }
    }

    fn unique_same_file_symbol(&self, name: &str, file: &str, calls_only: bool) -> Option<Uuid> {
        let ids = self.symbols_by_suffix.get(name)?;
        let file_idx = self.file_intern_map.get(file).copied();
        let mut found: Option<Uuid> = None;
        for &id in ids {
            let same_file = match file_idx {
                Some(idx) => self.symbol_files.get(&id).copied() == Some(idx),
                None => false,
            };
            if !same_file {
                continue;
            }
            if calls_only && !self.is_callable_id(id) {
                continue;
            }
            match found {
                None => found = Some(id),
                Some(prev) if prev == id => {}
                Some(_) => return None,
            }
        }
        found
    }

    fn unique_typed(&self, ids: &[Uuid], expected: Option<NodeType>) -> Option<Uuid> {
        let mut result = None;
        for id in ids {
            if !self.matches_expected(id, expected) {
                continue;
            }
            if result.is_some_and(|old| old != *id) {
                return None;
            }
            result = Some(*id);
        }
        result
    }

    fn exact_symbol(&self, name: &str, file: &str, expected: Option<NodeType>) -> Option<Uuid> {
        let file_id = self.lookup_file_id(file)?;
        if let Some(nt) = expected {
            return self.get_symbol_id(file_id, name, nt);
        }
        let candidates = self
            .symbols_by_qualified
            .get(name)
            .map(SmallVec::as_slice)
            .or_else(|| self.symbols_by_suffix.get(name).map(SmallVec::as_slice))?;
        let mut result = None;
        for id in candidates {
            let nt = *self.node_types.get(id)?;
            if let Some(found) = self.get_symbol_id(file_id, name, nt) {
                if result.is_some_and(|old| old != found) {
                    return None;
                }
                result = Some(found);
            }
        }
        result
    }

    /// Lock-free read-only symbol resolution used by parallel Pass-2 workers.
    fn resolve_symbol_readonly_typed(
        &self,
        name: &str,
        file: &str,
        qualified_hint: Option<&str>,
        type_hint: Option<&str>,
        expected: Option<NodeType>,
        bare_fn_cache: Option<&mut FxHashMap<String, Option<Uuid>>>,
    ) -> Option<Uuid> {
        // 1. Try exact match in current file (probe qualified_hint first when present).
        if let Some(hint) = qualified_hint
            && let Some(id) = self.exact_symbol(hint, file, expected)
        {
            return Some(id);
        }
        if qualified_hint != Some(name)
            && let Some(id) = self.exact_symbol(name, file, expected)
        {
            return Some(id);
        }

        // 2. Try qualified hint global lookup (O(1)).
        if let Some(hint) = qualified_hint {
            if let Some(id) = self
                .symbols_by_qualified
                .get(hint)
                .and_then(|ids| self.unique_typed(ids, expected))
            {
                return Some(id);
            }
            if let Some(id) = self
                .symbols_by_suffix
                .get(hint)
                .and_then(|ids| self.unique_typed(ids, expected))
            {
                return Some(id);
            }
        }

        // 3. Try type hint + simple name (O(1)); walk MRO when subtype did not declare method.
        if let Some(type_name) = type_hint {
            let simple_name = method_simple_name(name, qualified_hint);
            let type_name = type_simple_name(type_name);
            let skip_self = is_super_call(name, qualified_hint, type_name);

            let mut type_qualified = String::with_capacity(type_name.len() + simple_name.len() + 2);
            for sep in [".", "::", "#"] {
                type_qualified.clear();
                type_qualified.push_str(type_name);
                type_qualified.push_str(sep);
                type_qualified.push_str(simple_name);
                if let Some(id) = self
                    .symbols_by_suffix
                    .get(&type_qualified)
                    .and_then(|ids| self.unique_typed(ids, expected))
                    .or_else(|| {
                        self.symbols_by_qualified
                            .get(&type_qualified)
                            .and_then(|ids| self.unique_typed(ids, expected))
                    })
                {
                    return Some(id);
                }
            }

            if let Some(id) = self.resolve_via_mro_ref(type_name, simple_name, skip_self) {
                return Some(id);
            }
        } else if let Some(hint) = qualified_hint
            && let Some((owner, method)) = split_owner_method(hint)
        {
            let skip_self = is_super_call(name, Some(hint), owner);
            if let Some(id) = self.resolve_via_mro_ref(owner, method, skip_self) {
                return Some(id);
            }
        }

        // 4. Fallback: suffix index — `.c` preference map, worker cache, then live lookup.
        if qualified_hint.is_none() && type_hint.is_none() {
            if let Some(&id) = self
                .c_preferred_impl
                .get(name)
                .filter(|id| self.matches_expected(id, expected))
            {
                return Some(id);
            }
            if expected == Some(NodeType::Function)
                && let Some(cache) = bare_fn_cache
            {
                if let Some(&cached) = cache.get(name) {
                    return cached;
                }
                let resolved = self.symbols_by_suffix.get(name).and_then(|ids| {
                    self.unique_typed(ids, expected).or_else(|| {
                        single_c_preferred_impl(
                            ids,
                            &self.symbol_files,
                            &self.interned_file_is_dot_c,
                            &self.declaration_ids,
                        )
                        .filter(|id| self.matches_expected(id, expected))
                    })
                });
                cache.insert(name.to_string(), resolved);
                return resolved;
            }
            self.symbols_by_suffix.get(name).and_then(|ids| {
                self.unique_typed(ids, expected).or_else(|| {
                    single_c_preferred_impl(
                        ids,
                        &self.symbol_files,
                        &self.interned_file_is_dot_c,
                        &self.declaration_ids,
                    )
                    .filter(|id| self.matches_expected(id, expected))
                })
            })
        } else {
            self.symbols_by_suffix
                .get(name)
                .and_then(|ids| self.unique_typed(ids, expected))
        }
    }

    /// Resolve a symbol name to its UUID with performance tracking.
    ///
    /// Ambiguous qualified-name or suffix matches return `None` (do not pick arbitrarily).
    #[allow(dead_code)]
    fn resolve_symbol_tracked(
        &mut self,
        name: &str,
        file: &str,
        qualified_hint: Option<&str>,
        type_hint: Option<&str>,
    ) -> Option<Uuid> {
        self.resolve_symbol_tracked_typed(name, file, qualified_hint, type_hint, None)
    }

    fn resolve_symbol_tracked_typed(
        &mut self,
        name: &str,
        file: &str,
        qualified_hint: Option<&str>,
        type_hint: Option<&str>,
        expected: Option<NodeType>,
    ) -> Option<Uuid> {
        self.resolve_symbol_tracked_with_mro(name, file, qualified_hint, type_hint, expected, true)
    }

    fn resolve_symbol_tracked_with_mro(
        &mut self,
        name: &str,
        file: &str,
        qualified_hint: Option<&str>,
        type_hint: Option<&str>,
        expected: Option<NodeType>,
        allow_inherited_methods: bool,
    ) -> Option<Uuid> {
        self.resolution_stats.total_calls += 1;

        // 1. Try exact match in current file (probe qualified_hint first when present).
        if let Some(hint) = qualified_hint
            && let Some(id) = self.exact_symbol(hint, file, expected)
        {
            self.resolution_stats.hashmap_hits += 1;
            return Some(id);
        }
        if qualified_hint != Some(name)
            && let Some(id) = self.exact_symbol(name, file, expected)
        {
            self.resolution_stats.hashmap_hits += 1;
            return Some(id);
        }

        // 2. Try qualified hint global lookup (O(1)).
        if let Some(hint) = qualified_hint {
            self.resolution_stats.qualified_hint_scans += 1;

            if let Some(id) = self
                .symbols_by_qualified
                .get(hint)
                .and_then(|ids| self.unique_typed(ids, expected))
            {
                self.resolution_stats.qualified_hint_hits += 1;
                return Some(id);
            }

            if let Some(id) = self
                .symbols_by_suffix
                .get(hint)
                .and_then(|ids| self.unique_typed(ids, expected))
            {
                self.resolution_stats.qualified_hint_hits += 1;
                return Some(id);
            }
        }

        // 3. Try type hint + simple name (O(1)); walk MRO when the subtype
        //    did not declare the method (inherited Calls would otherwise drop).
        // Inheritance endpoints retain direct type-qualified lookup, but must
        // not enter inherited-method lookup while bases are being collected.
        // Pass 2 prepares the complete hierarchy after recording all bases.
        if let Some(type_name) = type_hint {
            self.resolution_stats.type_hint_scans += 1;
            let simple_name = method_simple_name(name, qualified_hint);
            let type_name = type_simple_name(type_name);
            let skip_self = is_super_call(name, qualified_hint, type_name);

            let mut type_qualified = String::with_capacity(type_name.len() + simple_name.len() + 2);
            for sep in [".", "::", "#"] {
                type_qualified.clear();
                type_qualified.push_str(type_name);
                type_qualified.push_str(sep);
                type_qualified.push_str(simple_name);
                if let Some(id) = self
                    .symbols_by_suffix
                    .get(&type_qualified)
                    .and_then(|ids| self.unique_typed(ids, expected))
                    .or_else(|| {
                        self.symbols_by_qualified
                            .get(&type_qualified)
                            .and_then(|ids| self.unique_typed(ids, expected))
                    })
                {
                    self.resolution_stats.type_hint_hits += 1;
                    return Some(id);
                }
            }

            if allow_inherited_methods
                && let Some(id) = self.resolve_via_mro(type_name, simple_name, skip_self)
            {
                self.resolution_stats.type_hint_hits += 1;
                return Some(id);
            }
        } else if allow_inherited_methods
            && let Some(hint) = qualified_hint
            && let Some((owner, method)) = split_owner_method(hint)
        {
            // Qualified hint alone (e.g. `Child.run`) — walk MRO when Child has no `run`.
            self.resolution_stats.type_hint_scans += 1;
            let skip_self = is_super_call(name, Some(hint), owner);
            if let Some(id) = self.resolve_via_mro(owner, method, skip_self) {
                self.resolution_stats.type_hint_hits += 1;
                return Some(id);
            }
        }

        // 4. Fallback: suffix index — `.c` preference map, then lazy cache, then live lookup.
        self.resolution_stats.fuzzy_scans += 1;
        let result = if qualified_hint.is_none() && type_hint.is_none() {
            if let Some(&id) = self
                .c_preferred_impl
                .get(name)
                .filter(|id| self.matches_expected(id, expected))
            {
                Some(id)
            } else if let Some(&id) = self
                .suffix_resolve_cache
                .get(name)
                .filter(|_| expected.is_none())
            {
                Some(id)
            } else {
                let resolved = self.symbols_by_suffix.get(name).and_then(|ids| {
                    self.unique_typed(ids, expected).or_else(|| {
                        single_c_preferred_impl(
                            ids,
                            &self.symbol_files,
                            &self.interned_file_is_dot_c,
                            &self.declaration_ids,
                        )
                        .filter(|id| self.matches_expected(id, expected))
                    })
                });
                if let Some(id) = resolved.filter(|_| expected.is_none()) {
                    self.suffix_resolve_cache.insert(name.to_string(), id);
                }
                resolved
            }
        } else {
            self.symbols_by_suffix
                .get(name)
                .and_then(|ids| self.unique_typed(ids, expected))
        };

        if result.is_some() {
            self.resolution_stats.fuzzy_hits += 1;
        }
        result
    }

    /// Resolve a symbol name to its UUID (internal use without tracking).
    ///
    /// Resolution strategy (in order):
    /// 1. Try exact match in current file: `{file}::{name}`
    /// 2. If qualified_hint provided, try unique match on qualified / suffix indexes
    /// 3. If type_hint provided, try unique suffix match for `{type}.{name}`
    /// 4. Fallback to unique fuzzy suffix match on `name`
    ///
    /// Ambiguous matches return `None`.
    #[allow(dead_code)]
    fn resolve_symbol(
        &self,
        name: &str,
        file: &str,
        qualified_hint: Option<&str>,
        type_hint: Option<&str>,
    ) -> Option<Uuid> {
        if let Some(id) = self.exact_symbol(name, file, None) {
            return Some(id);
        }

        if let Some(hint) = qualified_hint
            && let Some(id) = self
                .symbols_by_qualified
                .get(hint)
                .and_then(|ids| unique_resolved(ids))
        {
            return Some(id);
        }
        if let Some(hint) = qualified_hint
            && let Some(id) = self
                .symbols_by_suffix
                .get(hint)
                .and_then(|ids| unique_resolved(ids))
        {
            return Some(id);
        }

        if let Some(type_name) = type_hint {
            let simple_name = method_simple_name(name, qualified_hint);
            let type_name = type_simple_name(type_name);
            let skip_self = is_super_call(name, qualified_hint, type_name);
            for sep in [".", "::", "#"] {
                let type_qualified = format!("{type_name}{sep}{simple_name}");
                if let Some(id) = self
                    .symbols_by_suffix
                    .get(&type_qualified)
                    .and_then(|ids| unique_resolved(ids))
                    .or_else(|| {
                        self.symbols_by_qualified
                            .get(&type_qualified)
                            .and_then(|ids| unique_resolved(ids))
                    })
                {
                    return Some(id);
                }
            }
            if let Some(id) = self.resolve_via_mro_ref(type_name, simple_name, skip_self) {
                return Some(id);
            }
        } else if let Some(hint) = qualified_hint
            && let Some((owner, method)) = split_owner_method(hint)
        {
            let skip_self = is_super_call(name, Some(hint), owner);
            if let Some(id) = self.resolve_via_mro_ref(owner, method, skip_self) {
                return Some(id);
            }
        }

        self.symbols_by_suffix
            .get(name)
            .and_then(|ids| unique_resolved(ids))
    }

    /// Log resolution performance statistics.
    pub fn log_resolution_stats(&self) {
        use tracing::info;

        let stats = &self.resolution_stats;
        let avg_time_micros = if stats.total_calls > 0 {
            stats.total_time.as_micros() / stats.total_calls as u128
        } else {
            0
        };

        let avg_line_lookup_micros = if stats.line_lookups > 0 {
            stats.line_lookup_time.as_micros() / stats.line_lookups as u128
        } else {
            0
        };

        let scan_calls = stats.qualified_hint_scans + stats.type_hint_scans + stats.fuzzy_scans;
        let index_hits = stats.qualified_hint_hits + stats.type_hint_hits + stats.fuzzy_hits;
        let total_index_lookups = scan_calls;
        let index_hit_rate = if total_index_lookups > 0 {
            (index_hits as f64 / total_index_lookups as f64) * 100.0
        } else {
            0.0
        };

        info!(
            total_calls = stats.total_calls,
            hashmap_hits = stats.hashmap_hits,
            qualified_hint_scans = stats.qualified_hint_scans,
            qualified_hint_hits = stats.qualified_hint_hits,
            type_hint_scans = stats.type_hint_scans,
            type_hint_hits = stats.type_hint_hits,
            fuzzy_scans = stats.fuzzy_scans,
            fuzzy_hits = stats.fuzzy_hits,
            total_scan_calls = scan_calls,
            index_hits,
            index_hit_rate_percent = format!("{:.1}", index_hit_rate),
            total_time_secs = stats.total_time.as_secs_f64(),
            avg_time_micros,
            line_lookups = stats.line_lookups,
            line_lookup_time_secs = stats.line_lookup_time.as_secs_f64(),
            avg_line_lookup_micros,
            "symbol resolution statistics"
        );
    }

    fn add_edge(&mut self, from: Uuid, to: Uuid, edge_type: EdgeType) {
        self.commit_edge(Edge::new(from, to, edge_type));
    }

    /// Borrow built nodes (testing / inspection). Empty when spilling.
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Consume the builder and return all nodes and edges.
    ///
    /// Panics if the builder was created with [`Self::with_spill`] — use
    /// [`Self::finish_spill`] instead.
    pub fn into_graph(self) -> (Vec<Node>, Vec<Edge>) {
        assert!(
            self.spill.is_none(),
            "into_graph called on spilling GraphBuilder; use finish_spill"
        );
        (self.nodes, self.edges)
    }

    /// Take collected annotation argument entries (for `.rgctl/annotation_args.json`).
    pub fn take_annotation_args(&mut self) -> Vec<AnnotationArgEntry> {
        std::mem::take(&mut self.annotation_args)
    }

    /// Finish spill writers and return a [`FinishedSpill`] for columnar compile.
    pub fn finish_spill(mut self) -> Result<FinishedSpill> {
        if let Some(err) = self.spill_error.take() {
            return Err(Error::SerdeError(err));
        }
        let spill = self
            .spill
            .take()
            .ok_or_else(|| Error::SerdeError("finish_spill called without spill mode".into()))?;
        // Offload multi-million-entry GraphBuilder resolution table deallocation off the critical path.
        if self.symbol_index.len() >= 10_000 {
            std::thread::spawn(move || drop(self));
        } else {
            drop(self);
        }
        spill.finish()
    }
}

/// Kind of configuration reference detected in source code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigUsageKind {
    /// Environment variable reference
    EnvVar,
    /// Configuration key reference
    ConfigKey,
}

fn is_callable_kind(kind: NodeType) -> bool {
    matches!(
        kind,
        NodeType::Function
            | NodeType::PuppetClass
            | NodeType::PuppetDefinedType
            | NodeType::PuppetNode
            | NodeType::ChefRecipe
            | NodeType::ChefResource
            | NodeType::AnsibleTask
            | NodeType::AnsibleHandler
    )
}

pub(crate) fn overload_disc_for_symbol(symbol: &Symbol) -> u64 {
    overload_disc(symbol)
}

fn canonical_symbol_name(symbol: &Symbol) -> &str {
    symbol
        .import_binding
        .as_ref()
        .map_or(symbol.name.as_str(), |binding| binding.local.as_ref())
}

fn canonical_symbol_qualified_name<'a>(
    symbol: &'a Symbol,
    qn_override: Option<&'a str>,
) -> Option<&'a str> {
    symbol
        .import_binding
        .as_ref()
        .map(|binding| binding.target.as_ref())
        .or(qn_override)
        .or(symbol.qualified_name.as_deref())
}

/// Construct the canonical [`Node`] for `symbol` (shared between parallel extract workers and
/// the merge-thread fallback so pre-encoded bytes match bit-for-bit).
pub(crate) fn build_node_from_symbol(
    symbol: &Symbol,
    qn_override: Option<&str>,
    body: Option<&str>,
    code_hash: Option<String>,
    prep: Option<&SymbolPass1Prep>,
    metrics: Option<&ComplexityMetrics>,
) -> Node {
    let node_type = symbol_type_to_node_type(symbol.symbol_type);
    let discriminator_opt = symbol
        .identity_discriminator_str()
        .filter(|v| !v.is_empty());

    let start_byte = prep.and_then(|p| p.start_byte).or(symbol.start_byte);
    let end_byte = prep.and_then(|p| p.end_byte).or(symbol.end_byte);
    let name_rel_offset = prep
        .and_then(|p| p.name_rel_offset)
        .or(symbol.name_rel_offset);
    let name_token_len = prep
        .and_then(|p| p.name_token_len)
        .or(symbol.name_token_len);
    let name_span_overflow = prep
        .and_then(|p| p.name_span_overflow)
        .or(symbol.name_span_overflow);

    let mut node = Node::new(node_type, canonical_symbol_name(symbol))
        .with_file_path(symbol.location.file.clone())
        .with_location(symbol.location.start_line, symbol.location.end_line)
        .with_byte_spans(
            start_byte,
            end_byte,
            name_rel_offset,
            name_token_len,
            name_span_overflow,
        );
    node.visibility = derive_symbol_visibility(symbol);

    if let Some(qn) = canonical_symbol_qualified_name(symbol, qn_override) {
        node = node.with_qualified_name(qn);
    }
    if let Some(sig) = &symbol.signature {
        node = node.with_signature(sig.clone());
    }
    if let Some(ret) = &symbol.return_type {
        node = node.with_return_type(ret.clone());
    }
    if !symbol.parameters.is_empty() {
        node = node.with_parameters(
            symbol
                .parameters
                .iter()
                .cloned()
                .map(graph_parameter_from_plugin)
                .collect(),
        );
    }

    if let Some(code_hash) = code_hash {
        node = node.with_code_hash(code_hash);
    }

    let semantic_tags = if symbol.metadata.is_null() {
        None
    } else {
        symbol
            .metadata
            .get("semantic_tags")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    };
    if let Some(bloom) = prep.and_then(|p| p.token_bloom) {
        node = node.with_token_bloom(bloom);
    } else if should_sketch_symbol(symbol.symbol_type, semantic_tags.is_some()) {
        let bloom = build_token_bloom(
            &symbol.name,
            symbol.qualified_name.as_deref(),
            symbol.signature.as_deref(),
            body,
            semantic_tags,
        );
        node = node.with_token_bloom(bloom);
    }

    let lang_str = symbol.language_str();
    let role_str = symbol.callable_role_str();
    let persist_role = role_str == Some("declaration")
        || (lang_str == Some("typescript") && role_str == Some("implementation"));
    let superseded = symbol.is_superseded_definition();
    let override_id = symbol.override_identity_str();
    let override_owner = symbol.override_owner_str();
    let param_id = symbol.parameter_identity_str();
    let generic_arity = symbol.generic_arity_val();

    let prop_cap = usize::from(!symbol.modifiers.is_empty())
        + usize::from(symbol.documentation.is_some())
        + if metrics.is_some() { 5 } else { 0 }
        + usize::from(lang_str.is_some())
        + usize::from(persist_role)
        + usize::from(superseded)
        + usize::from(override_id.is_some())
        + usize::from(override_owner.is_some())
        + usize::from(param_id.is_some())
        + usize::from(generic_arity.is_some());
    if prop_cap > 0 {
        node.properties.reserve(prop_cap);
    }

    if let Some(lang) = lang_str {
        node.properties
            .insert("language".to_string(), lang.to_owned());
    }
    if !symbol.modifiers.is_empty() {
        node.properties
            .insert("modifiers".to_string(), symbol.modifiers.join(" "));
    }
    if let Some(doc) = &symbol.documentation {
        node.properties
            .insert("documentation".to_string(), doc.clone());
    }
    if let Some(m) = metrics {
        node.properties
            .insert("cyclomatic".to_string(), m.cyclomatic.to_string());
        node.properties
            .insert("cognitive".to_string(), m.cognitive.to_string());
        node.properties.insert("loc".to_string(), m.loc.to_string());
        node.properties
            .insert("nesting_depth".to_string(), m.nesting_depth.to_string());
        node.properties
            .insert("returns".to_string(), m.returns.to_string());
    }
    if persist_role && let Some(role) = role_str {
        node.properties
            .insert("callable_role".to_string(), role.to_string());
    }
    if superseded {
        node.properties
            .insert("superseded_definition".to_string(), "true".to_string());
    }
    if let Some(dispatch) = override_id
        && (dispatch.is_empty() || discriminator_opt != Some(dispatch))
    {
        node.properties
            .insert("override_identity".to_string(), dispatch.to_owned());
    }
    if let Some(owner) = override_owner {
        node.properties
            .insert("override_owner".to_string(), owner.to_owned());
    }
    if let Some(params) = param_id {
        node.properties
            .insert("parameter_identity".to_string(), params.to_owned());
    }
    if let Some(arity) = generic_arity {
        node.properties
            .insert("generic_arity".to_string(), arity.to_string());
    }
    if let Some(obj) = symbol.metadata.as_object() {
        for (k, v) in obj {
            if k == rgctl_plugin_api::COMPLEXITY_META_KEY
                || matches!(
                    k.as_str(),
                    "source_start_byte"
                        | "source_end_byte"
                        | "identity_discriminator"
                        | "language"
                        | "callable_role"
                        | "override_identity"
                        | "override_owner"
                        | "parameter_identity"
                        | "generic_arity"
                        | "superseded_definition"
                )
            {
                continue;
            }
            let prop_val = match v {
                serde_json::Value::String(s) => Some(s.clone()),
                serde_json::Value::Bool(b) => Some(b.to_string()),
                serde_json::Value::Number(n) => Some(n.to_string()),
                _ => None,
            };
            if let Some(s) = prop_val {
                if k == "kind" && s == "field" {
                    node = node.with_label("field".to_string());
                }
                node.properties.insert(k.clone(), s);
            }
        }
    }

    if let Some(discriminator) = discriminator_opt {
        node = node.with_identity_discriminator(discriminator);
    }
    if let Some(discriminator) = import_identity::discriminator(symbol) {
        node = node.with_identity_discriminator(discriminator);
    }
    includes::canonicalize_reference(symbol, &mut node);
    node
}

fn overload_disc(symbol: &Symbol) -> u64 {
    let mut hasher = blake3::Hasher::new();
    if let Some(sig) = symbol.signature.as_deref() {
        hasher.update(sig.as_bytes());
    }
    hasher.update(&[0]);
    hasher.update(&(symbol.parameters.len() as u32).to_le_bytes());
    for param in &symbol.parameters {
        hasher.update(param.name.as_bytes());
        hasher.update(&[0xfe]);
        hasher.update(param.param_type.as_deref().unwrap_or("").as_bytes());
        hasher.update(&[0xfe]);
        hasher.update(param.default_value.as_deref().unwrap_or("").as_bytes());
        hasher.update(&[0xff]);
    }
    hasher.update(symbol.return_type.as_deref().unwrap_or("").as_bytes());
    let hash = hasher.finalize();
    u64::from_le_bytes(hash.as_bytes()[..8].try_into().expect("8 bytes"))
}

fn overload_params(symbol: &Symbol) -> String {
    if symbol
        .parameters
        .iter()
        .any(|p| p.param_type.as_deref().is_some_and(|t| !t.is_empty()))
    {
        return symbol
            .parameters
            .iter()
            .map(|param| {
                param
                    .param_type
                    .as_deref()
                    .filter(|t| !t.is_empty())
                    .unwrap_or("_")
            })
            .collect::<Vec<_>>()
            .join(",");
    }
    if let Some(sig) = symbol.signature.as_deref() {
        let line = sig.lines().next().unwrap_or(sig).trim();
        if let (Some(open), Some(close)) = (line.find('('), line.rfind(')'))
            && open < close
        {
            let inner = line[open + 1..close].trim();
            if !inner.is_empty() {
                return inner.to_string();
            }
        }
        if !line.is_empty() {
            return line.to_string();
        }
    }
    if !symbol.parameters.is_empty() {
        return symbol
            .parameters
            .iter()
            .map(|param| {
                if param.name.is_empty() {
                    "_"
                } else {
                    param.name.as_str()
                }
            })
            .collect::<Vec<_>>()
            .join(",");
    }
    format!("{:x}", overload_disc(symbol))
}

fn unique_matching(ids: &[Uuid], matches: impl Fn(&Uuid) -> bool) -> Option<Uuid> {
    let mut found = None;
    for id in ids.iter().filter(|id| matches(id)) {
        if found.is_some_and(|old| old != *id) {
            return None;
        }
        found = Some(*id);
    }
    found
}

/// Return the sole candidate UUID, or `None` when zero or multiple distinct IDs.
fn unique_resolved(ids: &[Uuid]) -> Option<Uuid> {
    match ids {
        [id] => Some(*id),
        [first, rest @ ..] if rest.iter().all(|id| id == first) => Some(*first),
        _ => None,
    }
}

/// Return the sole method UUID for `method` on an owner, or `None` if ambiguous.
fn single_c_preferred_impl(
    ids: &[Uuid],
    symbol_files: &FxHashMap<Uuid, u32>,
    interned_file_is_dot_c: &[bool],
    declarations: &FxHashSet<Uuid>,
) -> Option<Uuid> {
    let mut c_impl = None;
    for id in ids {
        if !declarations.contains(id)
            && symbol_files
                .get(id)
                .and_then(|&idx| interned_file_is_dot_c.get(idx as usize))
                .copied()
                == Some(true)
        {
            if c_impl.is_some() {
                return None;
            }
            c_impl = Some(*id);
        }
    }
    c_impl
}

fn should_sketch_symbol(symbol_type: SymbolType, has_semantic_tags: bool) -> bool {
    matches!(symbol_type, SymbolType::Function | SymbolType::Method)
        || (has_semantic_tags
            && matches!(
                symbol_type,
                SymbolType::Class | SymbolType::Struct | SymbolType::Interface
            ))
}

fn symbol_type_to_node_type(symbol_type: SymbolType) -> NodeType {
    match symbol_type {
        SymbolType::Function | SymbolType::Method => NodeType::Function,
        SymbolType::Class => NodeType::Class,
        SymbolType::Struct => NodeType::Struct,
        SymbolType::Enum => NodeType::Enum,
        SymbolType::Interface => NodeType::Interface,
        SymbolType::Annotation => NodeType::Annotation,
        SymbolType::Module => NodeType::Module,
        SymbolType::Variable => NodeType::Variable,
        SymbolType::TypeAlias => NodeType::TypeAlias,
        SymbolType::Macro => NodeType::Macro,
        SymbolType::Import => NodeType::Import,
        SymbolType::Table => NodeType::Table,
        SymbolType::Dependency => NodeType::Dependency,
        SymbolType::Job => NodeType::Job,
        SymbolType::BuildStep => NodeType::BuildStep,
        SymbolType::AnsiblePlaybook => NodeType::AnsiblePlaybook,
        SymbolType::AnsiblePlay => NodeType::AnsiblePlay,
        SymbolType::AnsibleTask => NodeType::AnsibleTask,
        SymbolType::AnsibleRole => NodeType::AnsibleRole,
        SymbolType::AnsibleHandler => NodeType::AnsibleHandler,
        SymbolType::AnsibleVariable => NodeType::AnsibleVariable,
        SymbolType::AnsibleTemplate => NodeType::AnsibleTemplate,
        SymbolType::ChefCookbook => NodeType::ChefCookbook,
        SymbolType::ChefRecipe => NodeType::ChefRecipe,
        SymbolType::ChefResource => NodeType::ChefResource,
        SymbolType::ChefAttribute => NodeType::ChefAttribute,
        SymbolType::ChefTemplate => NodeType::ChefTemplate,
        SymbolType::ChefCustomResource => NodeType::ChefCustomResource,
        SymbolType::PuppetModule => NodeType::PuppetModule,
        SymbolType::PuppetClass => NodeType::PuppetClass,
        SymbolType::PuppetDefinedType => NodeType::PuppetDefinedType,
        SymbolType::PuppetResource => NodeType::PuppetResource,
        SymbolType::PuppetVariable => NodeType::PuppetVariable,
        SymbolType::PuppetFact => NodeType::PuppetFact,
        SymbolType::PuppetNode => NodeType::PuppetNode,
    }
}

const MAX_FILE_LOOKUP_SUFFIX_KEYS: usize = 8;

fn register_file_lookup_keys(index: &mut FxHashMap<String, Uuid>, norm_path: &str, id: Uuid) {
    if norm_path.is_empty() {
        return;
    }
    index.entry(norm_path.to_string()).or_insert(id);
    let slash_positions: Vec<usize> = norm_path.match_indices('/').map(|(i, _)| i).collect();
    let start = slash_positions
        .len()
        .saturating_sub(MAX_FILE_LOOKUP_SUFFIX_KEYS);
    for i in slash_positions.into_iter().skip(start) {
        if i + 1 < norm_path.len() {
            let suffix = &norm_path[i + 1..];
            index.entry(suffix.to_string()).or_insert(id);
        }
    }
}

fn normalize_file_key(path: &str) -> String {
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Prefix(prefix) => out = PathBuf::from(prefix.as_os_str()),
            Component::RootDir => out.push(std::path::MAIN_SEPARATOR_STR),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    normalize_path_str(out.to_string_lossy().as_ref()).into_owned()
}

fn join_path_normalized(base: &Path, rel: &str) -> String {
    let mut out = base.to_path_buf();
    for component in Path::new(rel).components() {
        match component {
            Component::Prefix(prefix) => out = PathBuf::from(prefix.as_os_str()),
            Component::RootDir => out = PathBuf::from(std::path::MAIN_SEPARATOR_STR),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    normalize_file_key(out.to_string_lossy().as_ref())
}

fn is_parkable_relation(relation_type: RelationType) -> bool {
    matches!(
        relation_type,
        RelationType::Calls
            | RelationType::Uses
            | RelationType::Extends
            | RelationType::Implements
            | RelationType::Injects
    )
}

fn clean_import_module_text(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches(';').trim();
    for prefix in [
        "import static ",
        "import ",
        "using static ",
        "using ",
        "use ",
        "#include ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    // C# alias `using Alias = Namespace.Type` → extract RHS module path
    if let Some((_, rhs)) = s.split_once('=') {
        s = rhs.trim();
    }
    s = s.trim_matches(['"', '\'', '<', '>']).trim();
    // `module:binding` (ECMAScript/Python helper convention, not Rust `::` or Dart/URL schemes `package:` / `dart:` / `https:`)
    let is_uri_scheme = s.starts_with("package:")
        || s.starts_with("dart:")
        || s.starts_with("http://")
        || s.starts_with("https://");
    if !is_uri_scheme
        && !s.contains("::")
        && let Some((module, _)) = s.split_once(':')
        && !module.is_empty()
    {
        s = module.trim();
    }
    s.trim_matches(['"', '\'', '<', '>']).trim().to_string()
}

fn infer_import_module_from_name(name: &str) -> Option<String> {
    let cleaned = clean_import_module_text(name);
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.contains('/')
        || cleaned.contains('.')
        || cleaned.contains("::")
        || cleaned.starts_with('@')
        || name.trim_start().starts_with("import ")
        || name.trim_start().starts_with("using ")
    {
        return Some(cleaned);
    }
    None
}

fn infer_import_binding_from_name(name: &str, cleaned_module: &str) -> Option<String> {
    let trimmed = name.trim().trim_end_matches(';').trim();
    // C# alias: `using Alias = Namespace.Type`
    if let Some(rest) = trimmed.strip_prefix("using ")
        && let Some((lhs, _)) = rest.split_once('=')
    {
        let alias = lhs.trim();
        if !alias.is_empty() && !alias.contains(' ') {
            return Some(alias.to_string());
        }
    }
    // ECMAScript/Python `module:binding` / `module:* as alias` (skip Rust `::` and Dart/URL schemes)
    let trimmed_unquoted = trimmed.trim_matches(['"', '\'']);
    let is_uri_scheme = trimmed_unquoted.starts_with("package:")
        || trimmed_unquoted.starts_with("dart:")
        || trimmed_unquoted.starts_with("http://")
        || trimmed_unquoted.starts_with("https://");
    if !is_uri_scheme
        && !trimmed.contains("::")
        && let Some((_, rest)) = trimmed.split_once(':')
    {
        let rest = rest.trim();
        if rest.is_empty() {
            return None;
        }
        if rest == "*" {
            return Some("*".to_string());
        }
        if let Some(alias) = rest.strip_prefix("* as ") {
            let alias = alias.trim();
            if !alias.is_empty() {
                return Some(alias.to_string());
            }
        }
        return Some(rest.to_string());
    }
    // Rust / Go / Zig style: `symbol.name` is a bare identifier (`"UserService"`, `"tu"`, `"*"`)
    // while `cleaned_module` has the full module path (`"acme_billing::user::UserService"`).
    if trimmed == "*" {
        return Some("*".to_string());
    }
    if !trimmed.is_empty()
        && trimmed != cleaned_module
        && !trimmed.contains(['/', '.', ':', ' ', ';', '"', '\''])
    {
        return Some(trimmed.to_string());
    }
    None
}

fn is_mainframe_relation(relation: &Relation) -> bool {
    matches!(relation.language_str(), Some("cobol" | "pli" | "jcl"))
}

/// Derive the normalized [`SymbolVisibility`] once, at graph-build time.
///
/// Precedence (first wins):
/// 1. Plugin-typed `symbol.visibility` (e.g. C `static` linkage, Elixir
///    `def`/`defp`).
/// 2. `metadata["visibility"]` (Java plugins).
/// 3. `modifiers` tokens (`pub`, `public`, `export`, `private`, …).
/// 4. Language rules: Go uppercase-initial exports; Elixir `kind`
///    (`def`/`defmacro` public vs `defp`/`defmacrop` private).
///
/// The result is stored as 2 hot `NodeRow` bits so query paths (e.g.
/// `rgctl dead-code` confidence tiers) never decode cold extensions or
/// join `modifiers` strings per node.
fn derive_symbol_visibility(
    symbol: &rgctl_plugin_api::Symbol,
) -> rgctl_plugin_api::SymbolVisibility {
    use rgctl_plugin_api::SymbolVisibility as SV;
    if symbol.visibility != SV::Unknown {
        return symbol.visibility;
    }
    // 2. Plugin metadata marker (Java/PHP emit compound strings like
    //    "public static" / "public const" — scan tokens).
    if !symbol.metadata.is_null() {
        if let Some(vis) = symbol
            .metadata
            .get("visibility")
            .and_then(|v| v.as_str())
            .and_then(|v| v.split_whitespace().find_map(visibility_from_token))
        {
            return vis;
        }
    }
    // 3. Modifier tokens (declaration order; first visibility-relevant wins).
    for modifier in &symbol.modifiers {
        if let Some(vis) = visibility_from_token(modifier) {
            return vis;
        }
    }
    // 4. Language rules.
    match symbol.language_str() {
        Some("go") => {
            // Go exports are uppercase-initial identifiers.
            if symbol
                .name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
            {
                SV::Public
            } else {
                SV::Unknown
            }
        }
        Some("elixir") => {
            if !symbol.metadata.is_null()
                && let Some(kind) = symbol.metadata.get("kind").and_then(|v| v.as_str())
            {
                return match kind {
                    "def" | "defmacro" => SV::Public,
                    "defp" | "defmacrop" => SV::Private,
                    _ => SV::Unknown,
                };
            }
            SV::Unknown
        }
        _ => SV::Unknown,
    }
}

/// Map a visibility-ish modifier / metadata token to a tier.
fn visibility_from_token(token: &str) -> Option<rgctl_plugin_api::SymbolVisibility> {
    use rgctl_plugin_api::SymbolVisibility as SV;
    let token = token.trim();
    Some(match token {
        "pub" | "public" | "export" | "exported" | "open" | "global" => SV::Public,
        // Rust path-restricted visibility (`pub(crate)`, `pub(in crate::…)`).
        _ if token.starts_with("pub(") => SV::Internal,
        "internal" | "package" | "package-private" | "module" => SV::Internal,
        "private" | "protected" | "fileprivate" => SV::Private,
        _ => return None,
    })
}

fn relation_allows_external_stub(relation: &Relation) -> bool {
    match relation.relation_type {
        RelationType::Instantiates
        | RelationType::DependsOn
        | RelationType::Uses
        | RelationType::AnnotatedWith
        | RelationType::Extends
        | RelationType::Implements
        | RelationType::Permits
        | RelationType::UsesVariable
        | RelationType::UsesFact
        | RelationType::ExposesRoute
        | RelationType::Injects => true,
        // Bare field `References` (no type hint / type metadata) must not invent
        // Class stubs that pollute suffix resolution (#125). Typed References
        // (throws, class literals, Puppet resources, explicit type hints) still stub.
        RelationType::References => references_allows_external_stub(relation),
        _ => false,
    }
}

fn references_allows_external_stub(relation: &Relation) -> bool {
    if !relation.metadata.is_null()
        && (relation
            .metadata
            .get("throws")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || relation
                .metadata
                .get("class_literal")
                .and_then(|v| v.as_bool())
                .unwrap_or(false))
    {
        return true;
    }
    matches!(
        relation
            .to_type_hint
            .as_deref()
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("puppetresource")
            | Some("puppetclass")
            | Some("class")
            | Some("interface")
            | Some("enum")
            | Some("annotation")
            | Some("module")
            | Some("struct")
    )
}

fn stub_node_type_for_target(relation: &Relation) -> NodeType {
    if let Some(hint) = relation.to_type_hint.as_deref() {
        match hint.to_ascii_lowercase().as_str() {
            "module" => return NodeType::Module,
            "annotation" => return NodeType::Annotation,
            "interface" => return NodeType::Interface,
            "enum" => return NodeType::Enum,
            "function" | "method" => return NodeType::Function,
            "class" | "struct" => return NodeType::Class,
            "dependency" => return NodeType::Dependency,
            "puppetvariable" => return NodeType::PuppetVariable,
            "puppetfact" => return NodeType::PuppetFact,
            "puppetresource" => return NodeType::PuppetResource,
            "puppetclass" => return NodeType::PuppetClass,
            "route" => return NodeType::Function,
            _ => {}
        }
    }
    match relation.relation_type {
        RelationType::DependsOn => NodeType::Module,
        RelationType::AnnotatedWith => NodeType::Annotation,
        RelationType::Calls | RelationType::ExposesRoute => NodeType::Function,
        RelationType::Implements => NodeType::Interface,
        RelationType::Injects => NodeType::Class,
        RelationType::Extends
        | RelationType::Instantiates
        | RelationType::Permits
        | RelationType::Uses
        | RelationType::References => NodeType::Class,
        _ => NodeType::Class,
    }
}

fn relation_type_to_edge_type(relation_type: RelationType) -> EdgeType {
    match relation_type {
        RelationType::Calls => EdgeType::Calls,
        RelationType::Uses => EdgeType::Uses,
        RelationType::Implements => EdgeType::Implements,
        RelationType::Extends => EdgeType::Extends,
        RelationType::AnnotatedWith => EdgeType::AnnotatedWith,
        RelationType::Permits => EdgeType::Permits,
        RelationType::Defines => EdgeType::Contains,
        RelationType::References => EdgeType::References,
        RelationType::Instantiates => EdgeType::Instantiates,
        RelationType::Modifies => EdgeType::Modifies,
        RelationType::DependsOn => EdgeType::DependsOn,
        RelationType::IncludesRole => EdgeType::IncludesRole,
        RelationType::DependsOnRole => EdgeType::DependsOnRole,
        RelationType::ExecutesTask => EdgeType::ExecutesTask,
        RelationType::NotifiesHandler => EdgeType::NotifiesHandler,
        RelationType::IncludesPlaybook => EdgeType::IncludesPlaybook,
        RelationType::UsesVariable => EdgeType::Uses,
        RelationType::RendersTemplate => EdgeType::RendersTemplate,
        RelationType::DependsOnCookbook => EdgeType::DependsOnCookbook,
        RelationType::IncludesRecipe => EdgeType::IncludesRecipe,
        RelationType::DeclaresResource => EdgeType::DeclaresResource,
        RelationType::UsesTemplate => EdgeType::UsesTemplate,
        RelationType::DefinesAttribute => EdgeType::DefinesAttribute,
        RelationType::NotifiesResource => EdgeType::NotifiesResource,
        RelationType::DependsOnModule => EdgeType::DependsOnModule,
        RelationType::IncludesClass => EdgeType::IncludesClass,
        RelationType::InheritsClass => EdgeType::InheritsClass,
        RelationType::RequiresResource => EdgeType::RequiresResource,
        RelationType::UsesFact => EdgeType::UsesFact,
        RelationType::ExposesRoute => EdgeType::ExposesRoute,
        RelationType::Injects => EdgeType::Injects,
    }
}

fn go_simple_type_from_str(ty: &str) -> String {
    ty.trim_start_matches('*')
        .rsplit(['.', '/'])
        .next()
        .unwrap_or(ty)
        .to_string()
}

pub(crate) fn is_inheritance_relation(rt: RelationType) -> bool {
    matches!(
        rt,
        RelationType::Extends
            | RelationType::Implements
            | RelationType::IncludesClass
            | RelationType::InheritsClass
    )
}

/// Strip known source/header file extensions from import paths (e.g. `package:foo/client.dart` →
/// `package:foo/client`, `openssl/ssl.h` → `openssl/ssl`) before extracting the trailing binding stem.
fn strip_import_extension(module: &str) -> &str {
    for ext in [
        ".dart", ".hpp", ".hxx", ".hh", ".h", ".cpp", ".cc", ".c", ".php", ".rb", ".lua", ".sh",
        ".mjs", ".cjs", ".tsx", ".ts", ".jsx", ".js", ".py", ".exs", ".ex", ".pp",
    ] {
        if let Some(stripped) = module.strip_suffix(ext)
            && !stripped.is_empty()
        {
            return stripped;
        }
    }
    module
}

/// Rightmost type segment: `com.foo.Child` → `Child`, `pkg::Child` → `Child`, `App\Child` → `Child`.
fn type_simple_name(name: &str) -> &str {
    name.split('<')
        .next()
        .unwrap_or(name)
        .rsplit(['.', '/', ':', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(name)
}

/// Split `Owner.method` / `Owner::method` / Ruby `Owner#method`.
fn split_owner_method(qn: &str) -> Option<(&str, &str)> {
    if let Some((owner, method)) = qn.rsplit_once("::")
        && !owner.is_empty()
        && !method.is_empty()
    {
        let method = method.split('<').next().unwrap_or(method);
        let owner = owner.split('<').next().unwrap_or(owner);
        return Some((owner, method));
    }
    if let Some((owner, method)) = qn.rsplit_once('#')
        && !owner.is_empty()
        && !method.is_empty()
    {
        return Some((owner, method));
    }
    if let Some((owner, method)) = qn.rsplit_once('.')
        && !owner.is_empty()
        && !method.is_empty()
    {
        return Some((owner, method));
    }
    None
}

fn method_simple_name<'a>(name: &'a str, qualified_hint: Option<&'a str>) -> &'a str {
    if let Some(hint) = qualified_hint
        && let Some((_, method)) = split_owner_method(hint)
    {
        return method;
    }
    name.rsplit(['.', ':', '#', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(name)
}

fn is_super_call(name: &str, qualified_hint: Option<&str>, type_name: &str) -> bool {
    if type_name.eq_ignore_ascii_case("super") {
        return true;
    }
    let probe = qualified_hint.unwrap_or(name);
    probe.starts_with("super.")
        || probe.starts_with("super::")
        || probe.starts_with("super#")
        || name == "super"
}
#[cfg(test)]
mod tests {
    use super::*;
    use rgctl_plugin_api::{ConfigValueType, SourceLocation, SymbolType};

    #[test]
    fn derive_symbol_visibility_precedence() {
        use rgctl_plugin_api::SymbolVisibility as SV;
        let mut s = sample_symbol();
        // 1. Plugin-typed wins.
        s.visibility = SV::Private;
        assert_eq!(derive_symbol_visibility(&s), SV::Private);
        s.visibility = SV::Unknown;
        // 2. Metadata `visibility` marker (Java plugins).
        s.metadata = serde_json::json!({"visibility": "public"});
        assert_eq!(derive_symbol_visibility(&s), SV::Public);
        s.metadata = serde_json::Value::Null;
        // 3. Modifier tokens (declaration order; first visibility token wins).
        s.modifiers = vec!["async".to_string(), "pub".to_string()];
        assert_eq!(derive_symbol_visibility(&s), SV::Public);
        s.modifiers = vec!["pub(crate)".to_string()];
        assert_eq!(derive_symbol_visibility(&s), SV::Internal);
        s.modifiers = vec!["private".to_string()];
        assert_eq!(derive_symbol_visibility(&s), SV::Private);
        s.modifiers = vec!["static".to_string(), "final".to_string()];
        assert_eq!(
            derive_symbol_visibility(&s),
            SV::Unknown,
            "non-visibility tokens"
        );
        // 4a. Go uppercase-initial exports.
        s.modifiers = vec![];
        s.name = "CorrectnessRoot".to_string();
        s.language = Some(std::borrow::Cow::Borrowed("go"));
        assert_eq!(derive_symbol_visibility(&s), SV::Public);
        s.name = "correctnessRoot".to_string();
        assert_eq!(derive_symbol_visibility(&s), SV::Unknown);
        // 4b. Elixir def/defp kind metadata.
        s.language = Some(std::borrow::Cow::Borrowed("elixir"));
        s.name = "handle_call".to_string();
        s.metadata = serde_json::json!({"kind": "def"});
        assert_eq!(derive_symbol_visibility(&s), SV::Public);
        s.metadata = serde_json::json!({"kind": "defp"});
        assert_eq!(derive_symbol_visibility(&s), SV::Private);
    }

    fn sample_symbol() -> Symbol {
        Symbol {
            name: "main".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: None,
            location: SourceLocation {
                file: "src/main.rs".to_string(),
                start_line: 1,
                end_line: 3,
                start_column: 0,
                end_column: 1,
            },
            signature: Some("fn main()".to_string()),
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({}),
            ..Default::default()
        }
    }

    #[test]
    fn java_overloaded_callers_and_literal_targets_are_independent() {
        let registry = std::sync::Arc::new(rgctl_languages::default_registry());
        let extractor = crate::Extractor::new(registry);
        let source = br#"package demo;
class Library {
 static int intHelper() { return 1; }
 static int stringHelper() { return 2; }
 static int quote(int value) { return intHelper(); }
 static int quote(String value) { return stringHelper(); }
 static int runInt() { return quote(7); }
 static int runString() { return quote("hello"); }
}"#;
        let extraction = extractor
            .extract_file_with_source(Path::new("Library.java"), source.to_vec())
            .unwrap();
        let mut builder = GraphBuilder::new();
        extractor
            .populate_graph(&[extraction], &mut builder)
            .unwrap();
        let (nodes, edges) = builder.into_graph();
        let find = |name: &str, identity: Option<&str>| {
            nodes
                .iter()
                .find(|n| {
                    n.name == name && identity.is_none_or(|i| n.identity_discriminator() == Some(i))
                })
                .unwrap()
                .id
        };
        let calls = |from, to| {
            edges
                .iter()
                .any(|e| e.from == from && e.to == to && e.edge_type == EdgeType::Calls)
        };
        let int = find("quote", Some("(int)"));
        let string = find("quote", Some("(String)"));
        assert!(calls(int, find("intHelper", None)));
        assert!(calls(string, find("stringHelper", None)));
        assert!(!calls(int, find("stringHelper", None)));
        assert!(calls(find("runInt", None), int));
        assert!(!calls(find("runInt", None), string));
        assert!(calls(find("runString", None), string));
    }

    #[test]
    fn java_overloads_survive_snapshots_body_changes_line_shifts_and_removal() {
        use crate::Extractor;
        use rgctl_graph::{
            SnapshotNodeStore, stable_key_from_node, stable_key_from_row,
            write_columnar_from_nodes_edges,
        };
        let registry = std::sync::Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);
        let baseline = include_bytes!(
            "../../../tests/fixtures/tier1_identity_dependencies/java/dependencies/library/baseline/demo/Library.java"
        );
        let candidate = include_bytes!(
            "../../../tests/fixtures/tier1_identity_dependencies/java/dependencies/library/candidate/demo/Library.java"
        );
        let build = |source: &[u8]| {
            let extraction = extractor
                .extract_file_with_source(Path::new("Library.java"), source.to_vec())
                .unwrap();
            let mut builder = GraphBuilder::new();
            extractor
                .populate_graph(&[extraction], &mut builder)
                .unwrap();
            let (nodes, edges) = builder.into_graph();
            let temporary = tempfile::tempdir().unwrap();
            let path = temporary.path().join("graph.snapshot.bin");
            write_columnar_from_nodes_edges(nodes.clone(), edges, &path).unwrap();
            let store = SnapshotNodeStore::open(&path).unwrap();
            let col = store.columnar().unwrap();
            for index in 0..col.node_count() {
                let node = col.materialize_node_at(index).unwrap();
                assert_eq!(
                    stable_key_from_row(col, index).unwrap(),
                    stable_key_from_node(&node)
                );
            }
            nodes
                .into_iter()
                .filter(|node| node.name == "quote")
                .map(|node| {
                    let restored = store.get_node(node.id).unwrap().unwrap();
                    assert_eq!(
                        restored.identity_discriminator(),
                        node.identity_discriminator()
                    );
                    (
                        node.identity_discriminator().unwrap().to_owned(),
                        (node.id, node.code_hash.clone()),
                    )
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let before = build(baseline);
        let after = build(candidate);
        assert_eq!(before.len(), 2);
        assert_eq!(after.len(), 2);
        assert_ne!(before["(int)"].0, before["(String)"].0);
        assert_eq!(before["(int)"], after["(int)"]);
        assert_eq!(before["(String)"].0, after["(String)"].0);
        assert_ne!(before["(String)"].1, after["(String)"].1);
        let shifted = format!("\n\n{}", std::str::from_utf8(baseline).unwrap());
        assert_eq!(before, build(shifted.as_bytes()));
        let removed = std::str::from_utf8(baseline).unwrap().replace(
            "    public static int quote(String value) {\n        return value.length();\n    }\n",
            "",
        );
        let remaining = build(removed.as_bytes());
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining["(int)"], before["(int)"]);
    }

    #[test]
    fn java_annotated_with_resolves_package_qualified_annotation() {
        let mut builder = GraphBuilder::new();
        let marker_file = builder.ensure_file_node(Path::new("Marker.java"));
        let foo_file = builder.ensure_file_node(Path::new("Foo.java"));

        let annotation = Symbol {
            name: "Marker".to_string(),
            symbol_type: SymbolType::Annotation,
            qualified_name: Some("demo.Marker".to_string()),
            location: SourceLocation {
                file: "Marker.java".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec!["public".into()],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        let method = Symbol {
            name: "bar".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("demo.Foo.bar".to_string()),
            location: SourceLocation {
                file: "Foo.java".to_string(),
                start_line: 3,
                end_line: 4,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec!["public".into()],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        builder.add_symbol(&annotation, marker_file);
        builder.add_symbol(&method, foo_file);
        builder
            .add_relation(&Relation {
                from: "demo.Foo.bar".to_string(),
                to: "Marker".to_string(),
                relation_type: RelationType::AnnotatedWith,
                location: SourceLocation {
                    file: "Foo.java".to_string(),
                    start_line: 3,
                    end_line: 3,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: None,
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();

        assert!(
            builder
                .edges
                .iter()
                .any(|e| e.edge_type == EdgeType::AnnotatedWith),
            "AnnotatedWith edge must resolve Marker via dotted QN suffix index"
        );
    }

    #[test]
    fn instantiates_unresolved_type_creates_stub_and_edge() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("C.java"));
        let method = Symbol {
            name: "m".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("C.m".to_string()),
            location: SourceLocation {
                file: "C.java".to_string(),
                start_line: 2,
                end_line: 3,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        builder.add_symbol(&method, file_id);
        builder
            .add_relation(&Relation {
                from: "C.m".to_string(),
                to: "String".to_string(),
                relation_type: RelationType::Instantiates,
                location: SourceLocation {
                    file: "C.java".to_string(),
                    start_line: 2,
                    end_line: 2,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: Some("java.lang.String".to_string()),
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();

        let stub = builder
            .nodes()
            .iter()
            .find(|n| {
                n.name == "String"
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            })
            .expect("String stub");
        assert_eq!(stub.node_type, NodeType::Class);
        assert!(
            builder
                .edges
                .iter()
                .any(|e| { e.edge_type == EdgeType::Instantiates && e.to == stub.id })
        );
    }

    #[test]
    fn extends_unresolved_superclass_creates_stub_and_edge() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("App.java"));
        let class = Symbol {
            name: "App".to_string(),
            symbol_type: SymbolType::Class,
            qualified_name: Some("com.example.App".to_string()),
            location: SourceLocation {
                file: "App.java".to_string(),
                start_line: 1,
                end_line: 5,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        builder.add_symbol(&class, file_id);
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "com.example.App".to_string(),
                to: "RuntimeException".to_string(),
                relation_type: RelationType::Extends,
                location: SourceLocation {
                    file: "App.java".to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: None,
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();

        let stub = builder
            .nodes()
            .iter()
            .find(|n| {
                n.name == "RuntimeException"
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            })
            .expect("RuntimeException stub");
        assert_eq!(stub.node_type, NodeType::Class);
        assert!(
            builder
                .edges
                .iter()
                .any(|e| e.edge_type == EdgeType::Extends && e.to == stub.id)
        );
    }

    #[test]
    fn implements_unresolved_interface_creates_stub_and_edge() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("Svc.java"));
        let class = Symbol {
            name: "Svc".to_string(),
            symbol_type: SymbolType::Class,
            qualified_name: Some("com.example.Svc".to_string()),
            location: SourceLocation {
                file: "Svc.java".to_string(),
                start_line: 1,
                end_line: 5,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        builder.add_symbol(&class, file_id);
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "com.example.Svc".to_string(),
                to: "UserDetailsService".to_string(),
                relation_type: RelationType::Implements,
                location: SourceLocation {
                    file: "Svc.java".to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: Some(
                    "org.springframework.security.core.userdetails.UserDetailsService".to_string(),
                ),
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();

        let stub = builder
            .nodes()
            .iter()
            .find(|n| {
                n.name == "UserDetailsService"
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            })
            .expect("UserDetailsService stub");
        assert_eq!(stub.node_type, NodeType::Interface);
        assert!(
            builder
                .edges
                .iter()
                .any(|e| e.edge_type == EdgeType::Implements && e.to == stub.id)
        );
    }

    #[test]
    fn permits_unresolved_type_creates_stub_and_edge() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("Shape.java"));
        let class = Symbol {
            name: "Shape".to_string(),
            symbol_type: SymbolType::Class,
            qualified_name: Some("com.example.Shape".to_string()),
            location: SourceLocation {
                file: "Shape.java".to_string(),
                start_line: 1,
                end_line: 5,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        builder.add_symbol(&class, file_id);
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "com.example.Shape".to_string(),
                to: "Circle".to_string(),
                relation_type: RelationType::Permits,
                location: SourceLocation {
                    file: "Shape.java".to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: None,
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();

        let stub = builder
            .nodes()
            .iter()
            .find(|n| {
                n.name == "Circle"
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            })
            .expect("Circle stub");
        assert!(
            builder
                .edges
                .iter()
                .any(|e| e.edge_type == EdgeType::Permits && e.to == stub.id)
        );
    }

    #[test]
    fn depends_on_unresolved_module_creates_module_stub() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("module-info.java"));
        let module = Symbol {
            name: "M".to_string(),
            symbol_type: SymbolType::Module,
            qualified_name: Some("M".to_string()),
            location: SourceLocation {
                file: "module-info.java".to_string(),
                start_line: 1,
                end_line: 4,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        builder.add_symbol(&module, file_id);
        builder
            .add_relation(&Relation {
                from: "M".to_string(),
                to: "java.base".to_string(),
                relation_type: RelationType::DependsOn,
                location: SourceLocation {
                    file: "module-info.java".to_string(),
                    start_line: 2,
                    end_line: 2,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: Some("java.base".to_string()),
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();

        let stub = builder
            .nodes()
            .iter()
            .find(|n| {
                n.qualified_name.as_deref() == Some("java.base")
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            })
            .expect("java.base stub");
        assert_eq!(stub.node_type, NodeType::Module);
        assert!(
            builder
                .edges
                .iter()
                .any(|e| { e.edge_type == EdgeType::DependsOn && e.to == stub.id })
        );
    }

    #[test]
    fn annotated_with_unresolved_annotation_creates_stub() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("C.java"));
        let method = Symbol {
            name: "m".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("C.m".to_string()),
            location: SourceLocation {
                file: "C.java".to_string(),
                start_line: 2,
                end_line: 3,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        builder.add_symbol(&method, file_id);
        builder
            .add_relation(&Relation {
                from: "C.m".to_string(),
                to: "NonNull".to_string(),
                relation_type: RelationType::AnnotatedWith,
                location: SourceLocation {
                    file: "C.java".to_string(),
                    start_line: 2,
                    end_line: 2,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: None,
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();

        let stub = builder
            .nodes()
            .iter()
            .find(|n| n.name == "NonNull" && n.node_type == NodeType::Annotation)
            .expect("NonNull stub");
        assert_eq!(
            stub.properties.get("is_external_stub").map(String::as_str),
            Some("true")
        );
        assert!(
            builder
                .edges
                .iter()
                .any(|e| { e.edge_type == EdgeType::AnnotatedWith && e.to == stub.id })
        );
    }

    #[test]
    fn c_header_and_source_disambiguate_to_dot_c() {
        let mut builder = GraphBuilder::new();
        let header = builder.ensure_file_node(Path::new("cart_service.h"));
        let source = builder.ensure_file_node(Path::new("cart_service.c"));
        let proto = Symbol {
            name: "cart_add_item".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("cart_service::cart_add_item".to_string()),
            location: SourceLocation {
                file: "cart_service.h".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "c" }),
            ..Default::default()
        };
        let defn = Symbol {
            location: SourceLocation {
                file: "cart_service.c".to_string(),
                start_line: 1,
                end_line: 5,
                start_column: 0,
                end_column: 1,
            },
            ..proto.clone()
        };
        builder.add_symbol(&proto, header);
        builder.add_symbol(&defn, source);
        builder.build_resolution_indexes();

        let rel = Relation {
            from: "cart_service::cart_add_item".to_string(),
            to: "cart_add_item".to_string(),
            relation_type: RelationType::Calls,
            location: SourceLocation {
                file: "cart_service.c".to_string(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "c" }),
            to_qualified_hint: None,
            to_type_hint: None,
            ..Default::default()
        };
        let before = builder.edge_count();
        builder.add_relation(&rel).unwrap();
        assert_eq!(builder.edge_count(), before + 1);
    }

    #[test]
    fn cpp_cross_namespace_call_resolves_with_qualified_hint() {
        let mut builder = GraphBuilder::new();
        let checkout_file = builder.ensure_file_node(Path::new("order_service.cpp"));
        let repo_file = builder.ensure_file_node(Path::new("order_repository.cpp"));
        let checkout = Symbol {
            name: "checkout".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("ecommerce::services::checkout".to_string()),
            location: SourceLocation {
                file: "order_service.cpp".to_string(),
                start_line: 2,
                end_line: 6,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "cpp" }),
            ..Default::default()
        };
        let order_create = Symbol {
            name: "order_create".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("ecommerce::repositories::order_create".to_string()),
            location: SourceLocation {
                file: "order_repository.cpp".to_string(),
                start_line: 2,
                end_line: 4,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "cpp" }),
            ..Default::default()
        };
        builder.add_symbol(&checkout, checkout_file);
        builder.add_symbol(&order_create, repo_file);
        builder.build_resolution_indexes();

        let rel = Relation {
            from: "ecommerce::services::checkout".to_string(),
            to: "repositories::order_create".to_string(),
            relation_type: RelationType::Calls,
            location: SourceLocation {
                file: "order_service.cpp".to_string(),
                start_line: 4,
                end_line: 4,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "cpp" }),
            to_qualified_hint: Some("ecommerce::repositories::order_create".to_string()),
            to_type_hint: None,
            ..Default::default()
        };
        let before = builder.edge_count();
        builder.add_relation(&rel).unwrap();
        assert_eq!(
            builder.edge_count(),
            before + 1,
            "expected CALLS edge for cross-namespace C++ hint"
        );
    }

    /// End to end through the `rgctl discover` path: `GraphBuilder::with_spill` must
    /// carry `call_site_line` into the snapshot (via the spill pad, P3 — no edge
    /// properties), matching the in-memory builder line for line and digest for digest.
    #[test]
    fn spilling_builder_preserves_call_site_line_like_in_memory() {
        use rgctl_graph::{SnapshotNodeStore, write_columnar_from_nodes_edges};

        let func = |name: &str, line: usize| Symbol {
            name: name.to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some(format!("app::{name}")),
            location: SourceLocation {
                file: "app.cpp".to_string(),
                start_line: line,
                end_line: line + 2,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "cpp" }),
            ..Default::default()
        };
        let call = |from: &str, to: &str, line: usize| Relation {
            from: format!("app::{from}"),
            to: to.to_string(),
            relation_type: RelationType::Calls,
            location: SourceLocation {
                file: "app.cpp".to_string(),
                start_line: line,
                end_line: line,
                start_column: 0,
                end_column: 1,
            },
            metadata: serde_json::json!({ "language": "cpp" }),
            to_qualified_hint: Some(format!("app::{to}")),
            ..Default::default()
        };
        // Two calls main -> helper (duplicate edge, different lines) and one call
        // whose line exceeds the v5 u16 pad column.
        let relations = [
            call("main", "helper", 256),
            call("main", "helper", 10),
            call("main", "helper", 50),
            call("main", "big", 70_000),
        ];
        let populate = |builder: &mut GraphBuilder| {
            let file = builder.ensure_file_node(Path::new("app.cpp"));
            for (name, line) in [("main", 1), ("helper", 100), ("big", 200)] {
                builder.add_symbol(&func(name, line), file);
            }
            builder.build_resolution_indexes();
            for rel in &relations {
                builder.add_relation(rel).unwrap();
            }
        };

        let dir = tempfile::TempDir::new().unwrap();
        let mut spilling = GraphBuilder::with_spill(dir.path().join("spill")).unwrap();
        populate(&mut spilling);
        let spill_path = dir.path().join("spill.bin");
        let spill_digest =
            rgctl_graph::write_columnar_from_spill(spilling.finish_spill().unwrap(), &spill_path)
                .unwrap();

        let mut in_memory = GraphBuilder::new();
        populate(&mut in_memory);
        let (nodes, edges) = in_memory.into_graph();
        let mem_path = dir.path().join("mem.bin");
        let mem_digest = write_columnar_from_nodes_edges(nodes, edges, &mem_path).unwrap();

        let calls = |path: &Path| {
            let prepared = SnapshotNodeStore::open(path).unwrap().prepared().unwrap();
            let name = |id: Uuid| {
                prepared
                    .nodes
                    .iter()
                    .find(|n| n.id == id)
                    .map(|n| n.name.to_string())
                    .unwrap()
            };
            let mut out: Vec<_> = prepared
                .edges
                .iter()
                .filter(|e| e.edge_type == EdgeType::Calls)
                .map(|e| {
                    (
                        name(e.from),
                        name(e.to),
                        e.get_property("call_site_line").map(str::to_string),
                    )
                })
                .collect();
            out.sort();
            out
        };
        let expected = vec![
            (
                "main".to_string(),
                "big".to_string(),
                Some("65535".to_string()),
            ),
            // Duplicate edge: earliest call site wins (numeric, not LE byte order).
            (
                "main".to_string(),
                "helper".to_string(),
                Some("10".to_string()),
            ),
        ];
        assert_eq!(calls(&spill_path), expected, "spilled discover path");
        assert_eq!(calls(&mem_path), expected, "in-memory path");
        assert_eq!(
            spill_digest, mem_digest,
            "spill and in-memory digests agree"
        );
    }

    fn auth_register_symbol() -> Symbol {
        Symbol {
            name: "register".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("AuthService.register".to_string()),
            location: SourceLocation {
                file: "AuthService.java".to_string(),
                start_line: 1,
                end_line: 10,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        }
    }

    fn auth_loc(line: usize) -> SourceLocation {
        SourceLocation {
            file: "AuthService.java".to_string(),
            start_line: line,
            end_line: line,
            start_column: 0,
            end_column: 1,
        }
    }

    /// Issue #125: field References must not invent Class stubs that bare Calls can bind.
    #[test]
    fn references_to_field_does_not_create_class_stub() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("AuthService.java"));
        builder.add_symbol(&auth_register_symbol(), file_id);
        builder.build_resolution_indexes();
        let before_nodes = builder.node_count();
        builder
            .add_relation(&Relation {
                from: "AuthService.register".to_string(),
                to: "email".to_string(),
                relation_type: RelationType::References,
                location: auth_loc(2),
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: Some("User.email".to_string()),
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            builder.node_count(),
            before_nodes,
            "unresolved field References must not invent nodes"
        );
        assert!(
            !builder.nodes().iter().any(|n| {
                n.name == "email"
                    && n.node_type == NodeType::Class
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            }),
            "no Class stub named email"
        );
    }

    /// Issue #125: bare Calls never bind Class stubs, regardless of relation order.
    #[test]
    fn calls_never_bind_class_stub_regardless_of_order() {
        let references = Relation {
            from: "AuthService.register".to_string(),
            to: "email".to_string(),
            relation_type: RelationType::References,
            location: auth_loc(2),
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: Some("User.email".to_string()),
            to_type_hint: None,
            ..Default::default()
        };
        let calls = Relation {
            from: "AuthService.register".to_string(),
            to: "email".to_string(),
            relation_type: RelationType::Calls,
            location: auth_loc(3),
            metadata: serde_json::json!({ "language": "java" }),
            to_qualified_hint: None,
            to_type_hint: None,
            ..Default::default()
        };

        for order_refs_first in [true, false] {
            let mut builder = GraphBuilder::new();
            let file_id = builder.ensure_file_node(Path::new("AuthService.java"));
            builder.add_symbol(&auth_register_symbol(), file_id);
            // Plant a Class stub via Instantiates (still allowlisted) to prove Calls rejects it.
            builder
                .add_relation(&Relation {
                    from: "AuthService.register".to_string(),
                    to: "email".to_string(),
                    relation_type: RelationType::Instantiates,
                    location: auth_loc(1),
                    metadata: serde_json::json!({ "language": "java" }),
                    to_qualified_hint: Some("User.email".to_string()),
                    to_type_hint: None,
                    ..Default::default()
                })
                .unwrap();
            let stub_id = builder
                .nodes()
                .iter()
                .find(|n| {
                    n.name == "email"
                        && n.node_type == NodeType::Class
                        && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
                })
                .map(|n| n.id)
                .expect("Class stub via Instantiates");
            builder.build_resolution_indexes();
            if order_refs_first {
                builder.add_relation(&references).unwrap();
                builder.add_relation(&calls).unwrap();
            } else {
                builder.add_relation(&calls).unwrap();
                builder.add_relation(&references).unwrap();
            }
            assert!(
                !builder
                    .edges
                    .iter()
                    .any(|e| e.edge_type == EdgeType::Calls && e.to == stub_id),
                "Calls must not target Class stub (refs_first={order_refs_first})"
            );
        }
    }

    #[test]
    fn calls_to_existing_function_suffix_still_commits() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("AuthService.java"));
        builder.add_symbol(&auth_register_symbol(), file_id);
        let callee = Symbol {
            name: "encode".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("PasswordEncoder.encode".to_string()),
            location: SourceLocation {
                file: "PasswordEncoder.java".to_string(),
                start_line: 1,
                end_line: 3,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        let enc_file = builder.ensure_file_node(Path::new("PasswordEncoder.java"));
        builder.add_symbol(&callee, enc_file);
        builder.build_resolution_indexes();
        let before = builder.edge_count();
        builder
            .add_relation(&Relation {
                from: "AuthService.register".to_string(),
                to: "encode".to_string(),
                relation_type: RelationType::Calls,
                location: auth_loc(5),
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: None,
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(builder.edge_count(), before + 1);
        assert!(builder.edges.iter().any(|e| e.edge_type == EdgeType::Calls));
    }

    #[test]
    fn same_file_lambdas_with_different_qn_keep_distinct_ids() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("AuthService.java"));
        let login_lambda = Symbol {
            name: "$lambda$0".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("AuthService.login.$lambda$0".to_string()),
            location: SourceLocation {
                file: "AuthService.java".to_string(),
                start_line: 63,
                end_line: 63,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java", "is_lambda": true }),
            ..Default::default()
        };
        let current_lambda = Symbol {
            name: "$lambda$0".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("AuthService.currentUser.$lambda$0".to_string()),
            location: SourceLocation {
                file: "AuthService.java".to_string(),
                start_line: 77,
                end_line: 77,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java", "is_lambda": true }),
            ..Default::default()
        };
        let id_a = builder.add_symbol(&login_lambda, file_id);
        let id_b = builder.add_symbol(&current_lambda, file_id);
        assert_ne!(id_a, id_b);
        let qns: Vec<_> = builder
            .nodes()
            .iter()
            .filter(|n| n.name == "$lambda$0")
            .filter_map(|n| n.qualified_name.as_deref())
            .collect();
        assert!(qns.contains(&"AuthService.login.$lambda$0"));
        assert!(qns.contains(&"AuthService.currentUser.$lambda$0"));
    }

    #[test]
    fn external_stub_dedupes_by_qualified_name() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("C.java"));
        let method = Symbol {
            name: "m".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("C.m".to_string()),
            location: SourceLocation {
                file: "C.java".to_string(),
                start_line: 2,
                end_line: 5,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        builder.add_symbol(&method, file_id);
        for _ in 0..2 {
            builder
                .add_relation(&Relation {
                    from: "C.m".to_string(),
                    to: "String".to_string(),
                    relation_type: RelationType::Instantiates,
                    location: SourceLocation {
                        file: "C.java".to_string(),
                        start_line: 3,
                        end_line: 3,
                        start_column: 0,
                        end_column: 1,
                    },
                    metadata: serde_json::json!({ "language": "java" }),
                    to_qualified_hint: Some("java.lang.String".to_string()),
                    to_type_hint: None,
                    ..Default::default()
                })
                .unwrap();
        }
        let stubs: Vec<_> = builder
            .nodes()
            .iter()
            .filter(|n| {
                n.qualified_name.as_deref() == Some("java.lang.String")
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            })
            .collect();
        assert_eq!(stubs.len(), 1, "expected one stub for java.lang.String");
    }

    #[test]
    fn references_file_target_resolves_to_file_node() {
        let mut builder = GraphBuilder::new();
        let guide_id = builder.ensure_file_node(Path::new("docs/guide.md"));
        let adr_id = builder.ensure_file_node(Path::new("docs/adr.md"));
        let heading = Symbol {
            name: "Checkout Flow".to_string(),
            symbol_type: SymbolType::Module,
            qualified_name: Some("docs/guide.md#checkout-flow".to_string()),
            location: SourceLocation {
                file: "docs/guide.md".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "kind": "heading" }),
            ..Default::default()
        };
        builder.add_symbol(&heading, guide_id);
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "docs/guide.md#checkout-flow".to_string(),
                to: "docs/adr.md".to_string(),
                relation_type: RelationType::References,
                location: SourceLocation {
                    file: "docs/guide.md".to_string(),
                    start_line: 2,
                    end_line: 2,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "kind": "markdown_link" }),
                to_qualified_hint: Some("docs/adr.md".to_string()),
                to_type_hint: Some("file".to_string()),
                ..Default::default()
            })
            .unwrap();

        let heading_id = builder
            .nodes()
            .iter()
            .find(|n| n.qualified_name.as_deref() == Some("docs/guide.md#checkout-flow"))
            .expect("heading node")
            .id;
        assert!(builder.edges.iter().any(|e| {
            e.edge_type == EdgeType::References && e.from == heading_id && e.to == adr_id
        }));
        assert!(
            !builder.nodes().iter().any(|n| {
                n.node_type == NodeType::Class
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
                    && n.name.contains("adr")
            }),
            "file target must not create Class stub"
        );
    }

    #[test]
    fn references_from_document_path_resolves_to_file_node() {
        let mut builder = GraphBuilder::new();
        let guide_id = builder.ensure_file_node(Path::new("docs/guide.md"));
        let adr_id = builder.ensure_file_node(Path::new("docs/adr.md"));
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "docs/guide.md".to_string(),
                to: "docs/adr.md".to_string(),
                relation_type: RelationType::References,
                location: SourceLocation {
                    file: "docs/guide.md".to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "kind": "markdown_link" }),
                to_qualified_hint: Some("docs/adr.md".to_string()),
                to_type_hint: Some("file".to_string()),
                ..Default::default()
            })
            .unwrap();

        assert!(builder.edges.iter().any(|e| {
            e.edge_type == EdgeType::References && e.from == guide_id && e.to == adr_id
        }));
    }

    #[test]
    fn references_missing_file_target_skips_edge_and_stub() {
        let mut builder = GraphBuilder::new();
        let guide_id = builder.ensure_file_node(Path::new("docs/guide.md"));
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "docs/guide.md".to_string(),
                to: "docs/missing.md".to_string(),
                relation_type: RelationType::References,
                location: SourceLocation {
                    file: "docs/guide.md".to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "kind": "markdown_link" }),
                to_qualified_hint: Some("docs/missing.md".to_string()),
                to_type_hint: Some("file".to_string()),
                ..Default::default()
            })
            .unwrap();

        assert!(
            !builder
                .edges
                .iter()
                .any(|e| e.edge_type == EdgeType::References),
            "missing file href must not create an edge"
        );
        assert_eq!(builder.node_count(), 1, "only guide file node");
        assert!(
            !builder.nodes().iter().any(|n| n
                .properties
                .get("is_external_stub")
                .map(String::as_str)
                == Some("true")),
            "missing file href must not stub"
        );
        let _ = guide_id;
    }

    #[test]
    fn references_file_target_resolves_with_absolute_discover_paths() {
        let mut builder = GraphBuilder::new();
        let guide_abs = "/tmp/fixture/./docs/guide.md";
        let java_abs = "/tmp/fixture/src/CheckoutService.java";
        let guide_id = builder.ensure_file_node(Path::new(guide_abs));
        let java_id = builder.ensure_file_node(Path::new(java_abs));
        let checkout = Symbol {
            name: "Checkout Flow".to_string(),
            symbol_type: SymbolType::Module,
            qualified_name: Some(format!("{guide_abs}#checkout-flow")),
            location: SourceLocation {
                file: guide_abs.to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "kind": "heading", "level": 1 }),
            ..Default::default()
        };
        let checkout_id = builder.add_symbol(&checkout, guide_id);
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: format!("{guide_abs}#checkout-flow"),
                to: "src/CheckoutService.java".to_string(),
                relation_type: RelationType::References,
                location: SourceLocation {
                    file: guide_abs.to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "kind": "markdown_link" }),
                to_qualified_hint: Some("src/CheckoutService.java".to_string()),
                to_type_hint: Some("file".to_string()),
                ..Default::default()
            })
            .unwrap();

        assert!(
            builder.edges.iter().any(|e| {
                e.edge_type == EdgeType::References && e.from == checkout_id && e.to == java_id
            }),
            "relative file href must resolve against absolute discover paths"
        );
    }

    #[test]
    fn references_unresolved_type_name_does_not_stub_class() {
        // #125: bare field-like References (no type hint / type metadata) must not stub.
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("Demo.java"));
        let method = Symbol {
            name: "run".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("Demo.run".to_string()),
            location: SourceLocation {
                file: "Demo.java".to_string(),
                start_line: 2,
                end_line: 4,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        builder.add_symbol(&method, file_id);
        builder.build_resolution_indexes();
        let before = builder.node_count();
        builder
            .add_relation(&Relation {
                from: "Demo.run".to_string(),
                to: "ArrayList".to_string(),
                relation_type: RelationType::References,
                location: SourceLocation {
                    file: "Demo.java".to_string(),
                    start_line: 3,
                    end_line: 3,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: None,
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(builder.node_count(), before);
        assert!(
            !builder.nodes().iter().any(|n| {
                n.name == "ArrayList"
                    && n.node_type == NodeType::Class
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            }),
            "bare References must not invent Class stubs"
        );
    }

    #[test]
    fn references_throws_still_stubs_external_exception() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("Demo.java"));
        builder.add_symbol(
            &Symbol {
                name: "run".to_string(),
                symbol_type: SymbolType::Function,
                qualified_name: Some("Demo.run".to_string()),
                location: SourceLocation {
                    file: "Demo.java".to_string(),
                    start_line: 2,
                    end_line: 4,
                    start_column: 0,
                    end_column: 1,
                },
                signature: None,
                return_type: None,
                parameters: vec![],
                fields: vec![],
                modifiers: vec![],
                documentation: None,
                metadata: serde_json::json!({ "language": "java" }),
                ..Default::default()
            },
            file_id,
        );
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "Demo.run".to_string(),
                to: "IOException".to_string(),
                relation_type: RelationType::References,
                location: SourceLocation {
                    file: "Demo.java".to_string(),
                    start_line: 2,
                    end_line: 2,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java", "throws": true }),
                to_qualified_hint: Some("java.io.IOException".to_string()),
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();
        assert!(
            builder.nodes().iter().any(|n| {
                n.qualified_name.as_deref() == Some("java.io.IOException")
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            }),
            "throws References must still create external stubs"
        );
        assert!(
            !builder.symbols_by_suffix.contains_key("IOException"),
            "external stubs must not enter symbols_by_suffix"
        );
    }

    #[test]
    fn references_puppetresource_hint_still_stubs() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("site.pp"));
        builder.add_symbol(
            &Symbol {
                name: "main".to_string(),
                symbol_type: SymbolType::Function,
                qualified_name: Some("main".to_string()),
                location: SourceLocation {
                    file: "site.pp".to_string(),
                    start_line: 1,
                    end_line: 5,
                    start_column: 0,
                    end_column: 1,
                },
                signature: None,
                return_type: None,
                parameters: vec![],
                fields: vec![],
                modifiers: vec![],
                documentation: None,
                metadata: serde_json::json!({ "language": "puppet" }),
                ..Default::default()
            },
            file_id,
        );
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "main".to_string(),
                to: "nginx".to_string(),
                relation_type: RelationType::References,
                location: SourceLocation {
                    file: "site.pp".to_string(),
                    start_line: 2,
                    end_line: 2,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "puppet" }),
                to_qualified_hint: Some("Package[nginx]".to_string()),
                to_type_hint: Some("puppetresource".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert!(
            builder.nodes().iter().any(|n| {
                n.node_type == NodeType::PuppetResource
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            }),
            "PuppetResource References must still stub"
        );
    }

    #[test]
    fn external_stubs_with_distinct_qualified_hints_do_not_coalesce() {
        let mut builder = GraphBuilder::new();
        let a = builder.ensure_file_node(Path::new("FileA.java"));
        let b = builder.ensure_file_node(Path::new("FileB.java"));
        builder.add_symbol(&function_symbol("FileA.java", "a", "FileA.a"), a);
        builder.add_symbol(&function_symbol("FileB.java", "b", "FileB.b"), b);
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "FileA.a".to_string(),
                to: "Builder".to_string(),
                relation_type: RelationType::Instantiates,
                location: SourceLocation {
                    file: "FileA.java".to_string(),
                    start_line: 2,
                    end_line: 2,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: Some("com.foo.Builder".to_string()),
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();
        builder
            .add_relation(&Relation {
                from: "FileB.b".to_string(),
                to: "Builder".to_string(),
                relation_type: RelationType::Instantiates,
                location: SourceLocation {
                    file: "FileB.java".to_string(),
                    start_line: 2,
                    end_line: 2,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "java" }),
                to_qualified_hint: Some("org.bar.Builder".to_string()),
                to_type_hint: None,
                ..Default::default()
            })
            .unwrap();
        let stubs: Vec<_> = builder
            .nodes()
            .iter()
            .filter(|n| {
                n.name == "Builder"
                    && n.properties.get("is_external_stub").map(String::as_str) == Some("true")
            })
            .map(|n| n.qualified_name.clone())
            .collect();
        assert_eq!(
            stubs.len(),
            2,
            "expected distinct external Builders, got {stubs:?}"
        );
        assert!(
            stubs
                .iter()
                .any(|q| q.as_deref() == Some("com.foo.Builder"))
        );
        assert!(
            stubs
                .iter()
                .any(|q| q.as_deref() == Some("org.bar.Builder"))
        );
    }

    #[test]
    fn add_symbol_with_body_sets_token_bloom() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("src/main.rs"));
        let symbol = sample_symbol();
        builder.add_symbol_with_body(&symbol, file_id, Some("let port = ntohs(raw);"));
        let node = builder
            .nodes()
            .iter()
            .find(|n| n.name == symbol.name)
            .unwrap();
        let bloom = node.token_bloom.expect("token bloom");
        assert!(rgctl_graph::keyword_in_bloom("ntohs", &bloom));
    }

    #[test]
    fn test_add_symbol_creates_file_and_symbol_nodes() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("src/main.rs"));
        builder.add_symbol(&sample_symbol(), file_id);

        assert_eq!(builder.node_count(), 2);
        assert_eq!(builder.edge_count(), 2);
    }

    #[test]
    fn test_add_symbol_materializes_fields() {
        let mut builder = GraphBuilder::new();
        builder.set_materialize_fields(true);
        let file_id = builder.ensure_file_node(Path::new("OrderDTO.java"));
        let mut symbol = sample_symbol();
        symbol.name = "OrderDTO".to_string();
        symbol.symbol_type = SymbolType::Class;
        symbol.location.file = "OrderDTO.java".to_string();
        symbol.fields = vec![rgctl_plugin_api::Field {
            source_span: None,
            name: "status".to_string(),
            field_type: Some("String".to_string()),
            visibility: Some("private".to_string()),
        }];
        builder.add_symbol(&symbol, file_id);

        let field = builder
            .nodes()
            .iter()
            .find(|n| n.name == "status" && n.node_type == NodeType::Variable)
            .expect("field variable node");
        assert_eq!(
            field.properties.get("member_of").map(String::as_str),
            Some("OrderDTO")
        );
        assert_eq!(
            field.properties.get("field_type").map(String::as_str),
            Some("String")
        );
        let owner = builder
            .nodes()
            .iter()
            .find(|n| n.name == "OrderDTO")
            .unwrap();
        assert!(builder.edges.iter().any(|e| {
            e.from == owner.id && e.to == field.id && e.edge_type == EdgeType::Contains
        }));
    }

    #[test]
    fn materialized_field_does_not_drop_same_named_method() {
        let mut builder = GraphBuilder::new();
        builder.set_materialize_fields(true);
        let file_id = builder.ensure_file_node(Path::new("Mod.java"));
        let mut class_sym = sample_symbol();
        class_sym.name = "Mod".to_string();
        class_sym.symbol_type = SymbolType::Class;
        class_sym.qualified_name = Some("Mod".to_string());
        class_sym.location.file = "Mod.java".to_string();
        class_sym.fields = vec![rgctl_plugin_api::Field {
            name: "status".to_string(),
            field_type: Some("int".to_string()),
            visibility: Some("public".to_string()),
            source_span: None,
        }];
        builder.add_symbol(&class_sym, file_id);

        let mut method = sample_symbol();
        method.name = "status".to_string();
        method.symbol_type = SymbolType::Method;
        method.qualified_name = Some("Mod.status".to_string());
        method.location.file = "Mod.java".to_string();
        builder.add_symbol(&method, file_id);

        assert!(
            builder
                .nodes()
                .iter()
                .any(|n| n.node_type == NodeType::Variable && n.name == "status"),
            "field variable"
        );
        assert!(
            builder
                .nodes()
                .iter()
                .any(|n| n.node_type == NodeType::Function && n.name == "status"),
            "same-named method must survive field materialization"
        );
    }

    #[test]
    fn same_qualified_name_overloads_both_survive() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("Service.java"));
        let mut int_serve = sample_symbol();
        int_serve.name = "serve".to_string();
        int_serve.symbol_type = SymbolType::Function;
        int_serve.qualified_name = Some("svc.Service.serve".to_string());
        int_serve.location.file = "Service.java".to_string();
        int_serve.signature = Some("int serve(int x)".to_string());
        int_serve.parameters = vec![rgctl_plugin_api::Parameter {
            name: "x".to_string(),
            param_type: Some("int".to_string()),
            default_value: None,
        }];
        let mut str_serve = int_serve.clone();
        str_serve.signature = Some("String serve(String s)".to_string());
        str_serve.parameters = vec![rgctl_plugin_api::Parameter {
            name: "s".to_string(),
            param_type: Some("String".to_string()),
            default_value: None,
        }];
        builder.add_symbol(&int_serve, file_id);
        builder.add_symbol(&str_serve, file_id);
        builder.add_symbol(&str_serve, file_id);

        let serves: Vec<_> = builder
            .nodes()
            .iter()
            .filter(|n| n.node_type == NodeType::Function && n.name == "serve")
            .collect();
        assert_eq!(serves.len(), 2, "overload was dropped");
        let qns: Vec<_> = serves
            .iter()
            .map(|n| n.qualified_name.as_deref().unwrap_or(""))
            .collect();
        assert!(qns.contains(&"svc.Service.serve"), "{qns:?}");
        assert!(qns.iter().any(|qn| qn.contains("String")), "{qns:?}");
    }

    #[test]
    fn overloaded_methods_attribute_outbound_calls_by_line_span() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("Service.java"));
        let loc = |s: usize, e: usize| SourceLocation {
            file: "Service.java".to_string(),
            start_line: s,
            end_line: e,
            start_column: 0,
            end_column: 0,
        };

        let mut helper_int = sample_symbol();
        helper_int.name = "helperInt".to_string();
        helper_int.symbol_type = SymbolType::Function;
        helper_int.qualified_name = Some("svc.Service.helperInt".to_string());
        helper_int.location = loc(2, 2);

        let mut helper_str = helper_int.clone();
        helper_str.name = "helperStr".to_string();
        helper_str.qualified_name = Some("svc.Service.helperStr".to_string());
        helper_str.location = loc(3, 3);

        let mut int_serve = helper_int.clone();
        int_serve.name = "serve".to_string();
        int_serve.qualified_name = Some("svc.Service.serve".to_string());
        int_serve.location = loc(5, 7);
        int_serve.signature = Some("int serve(int x)".to_string());
        int_serve.parameters = vec![rgctl_plugin_api::Parameter {
            name: "x".to_string(),
            param_type: Some("int".to_string()),
            default_value: None,
        }];

        let mut str_serve = int_serve.clone();
        str_serve.location = loc(9, 11);
        str_serve.signature = Some("int serve(String s)".to_string());
        str_serve.parameters = vec![rgctl_plugin_api::Parameter {
            name: "s".to_string(),
            param_type: Some("String".to_string()),
            default_value: None,
        }];

        let id_helper_int = builder.add_symbol(&helper_int, file_id);
        let id_helper_str = builder.add_symbol(&helper_str, file_id);
        let id_int_serve = builder.add_symbol(&int_serve, file_id);
        let id_str_serve = builder.add_symbol(&str_serve, file_id);
        builder.build_resolution_indexes();

        builder
            .add_relation(&Relation {
                from: "svc.Service.serve".to_string(),
                to: "svc.Service.helperInt".to_string(),
                relation_type: RelationType::Calls,
                location: loc(6, 6),
                ..Default::default()
            })
            .unwrap();
        builder
            .add_relation(&Relation {
                from: "svc.Service.serve".to_string(),
                to: "svc.Service.helperStr".to_string(),
                relation_type: RelationType::Calls,
                location: loc(10, 10),
                ..Default::default()
            })
            .unwrap();

        let int_callees: Vec<Uuid> = builder
            .edges
            .iter()
            .filter(|e| e.edge_type == EdgeType::Calls && e.from == id_int_serve)
            .map(|e| e.to)
            .collect();
        let str_callees: Vec<Uuid> = builder
            .edges
            .iter()
            .filter(|e| e.edge_type == EdgeType::Calls && e.from == id_str_serve)
            .map(|e| e.to)
            .collect();
        assert_eq!(int_callees, vec![id_helper_int]);
        assert_eq!(str_callees, vec![id_helper_str]);
    }

    #[test]
    fn standalone_field_and_method_coexist_in_both_orders_and_calls_resolve() {
        for field_first in [true, false] {
            let mut builder = GraphBuilder::new();
            let src = b"// Mod.java\nclass Mod { int status; int status() { return 1; } int caller() { return status(); } }\n";
            let file_id = builder.ensure_file_node_with_source(Path::new("Mod.java"), Some(src));
            let file_node = builder
                .nodes()
                .iter()
                .find(|n| n.node_type == NodeType::File)
                .unwrap();
            assert_eq!(file_node.start_byte, Some(0));
            assert_eq!(file_node.end_byte, Some(src.len() as u32));

            let mut field_sym = sample_symbol();
            field_sym.name = "status".to_string();
            field_sym.symbol_type = SymbolType::Variable;
            field_sym.qualified_name = Some("pkg.Mod.status".to_string());
            field_sym.location.file = "Mod.java".to_string();

            let mut method_sym = sample_symbol();
            method_sym.name = "status".to_string();
            method_sym.symbol_type = SymbolType::Method;
            method_sym.qualified_name = Some("pkg.Mod.status".to_string());
            method_sym.location.file = "Mod.java".to_string();

            let mut caller_sym = sample_symbol();
            caller_sym.name = "caller".to_string();
            caller_sym.symbol_type = SymbolType::Method;
            caller_sym.qualified_name = Some("pkg.Mod.caller".to_string());
            caller_sym.location.file = "Mod.java".to_string();

            let (field_id, method_id) = if field_first {
                let f = builder.add_symbol(&field_sym, file_id);
                let m = builder.add_symbol(&method_sym, file_id);
                (f, m)
            } else {
                let m = builder.add_symbol(&method_sym, file_id);
                let f = builder.add_symbol(&field_sym, file_id);
                (f, m)
            };
            let caller_id = builder.add_symbol(&caller_sym, file_id);
            assert_ne!(field_id, method_id, "field_first={field_first}");

            builder.build_resolution_indexes();
            builder
                .add_relation(&Relation {
                    from: "pkg.Mod.caller".to_string(),
                    to: "status".to_string(),
                    relation_type: RelationType::Calls,
                    location: SourceLocation {
                        file: "Mod.java".to_string(),
                        start_line: 2,
                        end_line: 2,
                        start_column: 0,
                        end_column: 0,
                    },
                    metadata: serde_json::json!({}),
                    to_qualified_hint: Some("pkg.Mod.status".to_string()),
                    to_type_hint: Some("Mod".to_string()),
                    ..Default::default()
                })
                .unwrap();

            assert!(
                builder.edges.iter().any(|e| {
                    e.edge_type == EdgeType::Calls && e.from == caller_id && e.to == method_id
                }),
                "Calls must resolve to method even when same-named field exists (field_first={field_first})"
            );
        }
    }

    #[test]
    fn unresolved_markdown_anchor_link_uses_portable_url_not_host_temp_path() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("README.md"));
        let mut heading = sample_symbol();
        heading.name = "Overview".to_string();
        heading.symbol_type = SymbolType::Module;
        heading.qualified_name = Some("README.md#overview".to_string());
        heading.location.file = "README.md".to_string();
        heading.metadata = serde_json::json!({ "kind": "heading" });
        builder.add_symbol(&heading, file_id);
        builder.build_resolution_indexes();

        builder
            .add_relation(&Relation {
                from: "README.md#overview".to_string(),
                to: "/private/var/folders/xx/tmp.12345/README.md#missing-anchor".to_string(),
                relation_type: RelationType::References,
                location: SourceLocation {
                    file: "README.md".to_string(),
                    start_line: 3,
                    end_line: 3,
                    start_column: 0,
                    end_column: 0,
                },
                metadata: serde_json::json!({
                    "kind": "markdown_link",
                    "url": "../README.md#missing-anchor",
                }),
                to_qualified_hint: Some(
                    "/private/var/folders/xx/tmp.12345/README.md#missing-anchor".to_string(),
                ),
                to_type_hint: Some("module".to_string()),
                ..Default::default()
            })
            .unwrap();

        let stub = builder
            .nodes()
            .iter()
            .find(|n| n.properties.get("is_external_stub").map(String::as_str) == Some("true"))
            .expect("portable markdown stub");
        assert_eq!(stub.name.as_str(), "../README.md#missing-anchor");
        assert_eq!(
            stub.qualified_name.as_deref(),
            Some("../README.md#missing-anchor")
        );
        assert!(!stub.name.contains("tmp.12345"));
    }

    #[test]
    fn test_add_config_key() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("config.yaml"));
        let key = ConfigKey {
            key_path: "database.host".to_string(),
            value: "localhost".to_string(),
            value_type: ConfigValueType::String,
            location: SourceLocation {
                file: "config.yaml".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 0,
            },
        };

        builder.add_config_key(&key, file_id);
        assert_eq!(builder.node_count(), 2);
    }

    #[test]
    fn test_link_config_usage_env_var() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("src/main.rs"));
        builder.add_symbol(&sample_symbol(), file_id);

        builder.link_config_usage("src/main.rs", 1, "DB_HOST", ConfigUsageKind::EnvVar);

        assert!(builder.node_count() >= 3);
        assert!(
            builder
                .edges
                .iter()
                .any(|e| e.edge_type == EdgeType::UsesConfig)
        );
    }

    fn function_symbol(file: &str, name: &str, qualified: &str) -> Symbol {
        Symbol {
            name: name.to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some(qualified.to_string()),
            location: SourceLocation {
                file: file.to_string(),
                start_line: 1,
                end_line: 3,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({}),
            ..Default::default()
        }
    }

    /// Ambiguous FQN must not resolve as a single definitive UUID (#27).
    #[test]
    fn qe_duplicate_qualified_name_must_not_collapse_index() {
        let mut builder = GraphBuilder::new();
        let a = builder.ensure_file_node(Path::new("a.rs"));
        let b = builder.ensure_file_node(Path::new("b.rs"));
        builder.add_symbol(&function_symbol("a.rs", "transform", "Helper.transform"), a);
        builder.add_symbol(&function_symbol("b.rs", "transform", "Helper.transform"), b);
        builder.build_resolution_indexes();

        let nodes_with_fqn = builder
            .nodes()
            .iter()
            .filter(|n| n.qualified_name.as_deref() == Some("Helper.transform"))
            .count();
        assert_eq!(nodes_with_fqn, 2, "both nodes must survive ingest");

        let suffix_n = builder
            .symbols_by_suffix
            .get("Helper.transform")
            .map(|v| v.len())
            .unwrap_or(0);
        assert!(
            suffix_n >= 2,
            "suffix index should retain both UUIDs (got {suffix_n})"
        );

        let qn_n = builder
            .symbols_by_qualified
            .get("Helper.transform")
            .map(|v| v.len())
            .unwrap_or(0);
        assert!(
            qn_n >= 2,
            "qualified index should retain both UUIDs (got {qn_n})"
        );

        let resolved = builder.resolve_symbol_tracked(
            "transform",
            "caller.rs",
            Some("Helper.transform"),
            None,
        );
        assert!(
            resolved.is_none(),
            "QE: duplicate FQN must not resolve to a single UUID via qualified hint \
             (got {resolved:?}); see rgctl-tests/correctness/QE.md"
        );
    }

    /// Suffix multi-match must not silently pick `.first()` (#27).
    #[test]
    fn qe_suffix_multimatch_must_not_pick_first_silently() {
        let mut builder = GraphBuilder::new();
        let a = builder.ensure_file_node(Path::new("pkg/a.rs"));
        let b = builder.ensure_file_node(Path::new("pkg/b.rs"));
        builder.add_symbol(&function_symbol("pkg/a.rs", "twin", "alpha::twin"), a);
        builder.add_symbol(&function_symbol("pkg/b.rs", "twin", "beta::twin"), b);
        builder.build_resolution_indexes();

        let candidates = builder
            .symbols_by_suffix
            .get("twin")
            .map(|v| v.len())
            .unwrap_or(0);
        assert!(
            candidates >= 2,
            "expected ≥2 suffix candidates for twin, got {candidates}"
        );

        let resolved = builder.resolve_symbol_tracked("twin", "other.rs", None, None);
        assert!(
            resolved.is_none(),
            "QE: fuzzy suffix multi-match must not return Some(uuid) without signaling ambiguity \
             (got {resolved:?}); see rgctl-tests/correctness/QE.md"
        );
    }

    #[test]
    fn test_c_struct_fields_not_materialized_by_default() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("cart.c"));
        let symbol = Symbol {
            name: "Cart".to_string(),
            symbol_type: SymbolType::Class,
            location: SourceLocation {
                file: "cart.c".to_string(),
                start_line: 1,
                end_line: 5,
                start_column: 0,
                end_column: 0,
            },
            qualified_name: None,
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![rgctl_plugin_api::Field {
                source_span: None,
                name: "total".to_string(),
                field_type: Some("int".to_string()),
                visibility: None,
            }],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({}),
            ..Default::default()
        };
        builder.add_symbol(&symbol, file_id);
        assert!(
            !builder
                .nodes()
                .iter()
                .any(|n| n.name == "total" && n.node_type == NodeType::Variable),
            "default discover must not emit field Variable nodes"
        );
    }

    #[test]
    fn test_field_suffix_not_indexed_for_c_struct_field() {
        let mut builder = GraphBuilder::new();
        builder.set_materialize_fields(true);
        let file_id = builder.ensure_file_node(Path::new("cart.c"));
        let symbol = Symbol {
            name: "Cart".to_string(),
            symbol_type: SymbolType::Class,
            location: SourceLocation {
                file: "cart.c".to_string(),
                start_line: 1,
                end_line: 5,
                start_column: 0,
                end_column: 0,
            },
            qualified_name: None,
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![rgctl_plugin_api::Field {
                source_span: None,
                name: "total".to_string(),
                field_type: Some("int".to_string()),
                visibility: None,
            }],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({}),
            ..Default::default()
        };
        builder.add_symbol(&symbol, file_id);
        builder.build_resolution_indexes();
        let bare = builder.symbols_by_suffix.get("total");
        assert!(
            bare.is_none() || bare.is_some_and(|v| v.is_empty()),
            "bare field suffix must not be indexed for C struct fields"
        );
    }

    #[test]
    fn test_file_lookup_suffix_keys_are_bounded() {
        let mut index = FxHashMap::default();
        let id = Uuid::new_v4();
        let deep = "a/b/c/d/e/f/g/h/i/j/k/l/m.rs";
        register_file_lookup_keys(&mut index, deep, id);

        assert_eq!(index.get(deep), Some(&id));
        assert_eq!(
            index.get("m.rs"),
            Some(&id),
            "shortest suffix should still resolve"
        );
        assert_eq!(
            index.get("l/m.rs"),
            Some(&id),
            "near-tail multi-segment suffix should resolve"
        );
        assert!(
            !index.contains_key("b/c/d/e/f/g/h/i/j/k/l/m.rs"),
            "far-prefix suffix should be skipped when depth exceeds bound"
        );
    }

    fn type_symbol(file: &str, name: &str, st: SymbolType) -> Symbol {
        Symbol {
            name: name.to_string(),
            symbol_type: st,
            location: SourceLocation {
                file: file.to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            },
            qualified_name: Some(name.to_string()),
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({}),
            ..Default::default()
        }
    }

    #[test]
    fn mro_resolves_inherited_call_and_emits_overrides() {
        let mut builder = GraphBuilder::new();
        let base_file = builder.ensure_file_node(Path::new("base.py"));
        let child_file = builder.ensure_file_node(Path::new("child.py"));
        builder.add_symbol(
            &type_symbol("base.py", "Base", SymbolType::Class),
            base_file,
        );
        builder.add_symbol(&function_symbol("base.py", "run", "Base.run"), base_file);
        builder.add_symbol(
            &type_symbol("child.py", "Child", SymbolType::Class),
            child_file,
        );
        // Child overrides run — should emit Overrides → Base.run
        let child_run =
            builder.add_symbol(&function_symbol("child.py", "run", "Child.run"), child_file);
        let caller = builder.add_symbol(&function_symbol("child.py", "main", "main"), child_file);
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "Child".to_string(),
                to: "Base".to_string(),
                relation_type: RelationType::Extends,
                location: SourceLocation {
                    file: "child.py".to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "python" }),
                to_qualified_hint: Some("Base".to_string()),
                to_type_hint: Some("class".to_string()),
                ..Default::default()
            })
            .unwrap();
        builder.emit_mro_overrides();
        let (_, edges) = builder.into_graph();
        assert!(
            edges
                .iter()
                .any(|e| { e.edge_type == EdgeType::Overrides && e.from == child_run }),
            "expected Overrides from Child.run, edges={edges:?}"
        );
        let _ = caller;
    }

    #[test]
    fn mro_inherited_call_targets_ancestor_when_child_has_no_method() {
        let mut builder = GraphBuilder::new();
        let base_file = builder.ensure_file_node(Path::new("base.py"));
        let child_file = builder.ensure_file_node(Path::new("child.py"));
        builder.add_symbol(
            &type_symbol("base.py", "Base", SymbolType::Class),
            base_file,
        );
        let base_run =
            builder.add_symbol(&function_symbol("base.py", "run", "Base.run"), base_file);
        builder.add_symbol(
            &type_symbol("child.py", "Child", SymbolType::Class),
            child_file,
        );
        builder.add_symbol(
            &function_symbol("child.py", "entry", "Child.entry"),
            child_file,
        );
        builder.build_resolution_indexes();
        // Inheritance before Calls (mirrors populate_pass2 ordering).
        builder
            .add_relation(&Relation {
                from: "Child".to_string(),
                to: "Base".to_string(),
                relation_type: RelationType::Extends,
                location: SourceLocation {
                    file: "child.py".to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "python" }),
                to_qualified_hint: Some("Base".to_string()),
                to_type_hint: Some("class".to_string()),
                ..Default::default()
            })
            .unwrap();
        builder
            .add_relation(&Relation {
                from: "Child.entry".to_string(),
                to: "Child.run".to_string(),
                relation_type: RelationType::Calls,
                location: SourceLocation {
                    file: "child.py".to_string(),
                    start_line: 5,
                    end_line: 5,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "python" }),
                to_qualified_hint: Some("Child.run".to_string()),
                to_type_hint: Some("Child".to_string()),
                ..Default::default()
            })
            .unwrap();
        let (_, edges) = builder.into_graph();
        assert!(
            edges
                .iter()
                .any(|e| { e.edge_type == EdgeType::Calls && e.to == base_run }),
            "inherited Child.run call must resolve to Base.run, edges={edges:?}"
        );
    }

    #[test]
    fn mro_ruby_hash_qn_resolves_via_include() {
        let mut builder = GraphBuilder::new();
        let mod_file = builder.ensure_file_node(Path::new("walkable.rb"));
        let dog_file = builder.ensure_file_node(Path::new("dog.rb"));
        builder.add_symbol(
            &type_symbol("walkable.rb", "Walkable", SymbolType::Module),
            mod_file,
        );
        let bark = builder.add_symbol(
            &Symbol {
                name: "bark".to_string(),
                symbol_type: SymbolType::Method,
                location: SourceLocation {
                    file: "walkable.rb".to_string(),
                    start_line: 2,
                    end_line: 2,
                    start_column: 0,
                    end_column: 1,
                },
                qualified_name: Some("Walkable#bark".to_string()),
                signature: None,
                return_type: None,
                parameters: vec![],
                fields: vec![],
                modifiers: vec![],
                documentation: None,
                metadata: serde_json::json!({}),
                ..Default::default()
            },
            mod_file,
        );
        builder.add_symbol(&type_symbol("dog.rb", "Dog", SymbolType::Class), dog_file);
        builder.add_symbol(&function_symbol("dog.rb", "speak", "Dog#speak"), dog_file);
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "Dog".to_string(),
                to: "Walkable".to_string(),
                relation_type: RelationType::IncludesClass,
                location: SourceLocation {
                    file: "dog.rb".to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "ruby" }),
                to_qualified_hint: Some("Walkable".to_string()),
                to_type_hint: Some("module".to_string()),
                ..Default::default()
            })
            .unwrap();
        builder
            .add_relation(&Relation {
                from: "Dog#speak".to_string(),
                to: "Dog#bark".to_string(),
                relation_type: RelationType::Calls,
                location: SourceLocation {
                    file: "dog.rb".to_string(),
                    start_line: 4,
                    end_line: 4,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({ "language": "ruby" }),
                to_qualified_hint: Some("Dog#bark".to_string()),
                to_type_hint: Some("Dog".to_string()),
                ..Default::default()
            })
            .unwrap();
        let (_, edges) = builder.into_graph();
        assert!(
            edges
                .iter()
                .any(|e| e.edge_type == EdgeType::Calls && e.to == bark),
            "Dog#bark via include must resolve to Walkable#bark, edges={edges:?}"
        );
    }

    #[test]
    fn exposes_route_preserves_full_route_name_not_brace_segment() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("users.py"));
        let handler = Symbol {
            name: "get_user".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: Some("get_user".to_string()),
            location: SourceLocation {
                file: "users.py".to_string(),
                start_line: 1,
                end_line: 5,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "python" }),
            ..Default::default()
        };
        builder.add_symbol(&handler, file_id);
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "get_user".to_string(),
                to: "GET /api/users/{id}".to_string(),
                relation_type: RelationType::ExposesRoute,
                location: SourceLocation {
                    file: "users.py".to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({
                    "http_method": "GET",
                    "route_path": "/api/users/{id}",
                    "framework": "fastapi",
                    "rule_id": "fastapi.flask.route_decorator"
                }),
                to_qualified_hint: Some("route::GET /api/users/{id}".to_string()),
                to_type_hint: Some("route".to_string()),
                ..Default::default()
            })
            .unwrap();

        let route = builder
            .nodes()
            .iter()
            .find(|n| n.name == "GET /api/users/{id}")
            .expect("route node must keep full METHOD /path name, not {id}");
        assert_ne!(route.name, "{id}");
        assert!(
            builder
                .edges
                .iter()
                .any(|e| { e.edge_type == EdgeType::ExposesRoute && e.to == route.id }),
            "ExposesRoute edge missing"
        );
    }

    #[test]
    fn injects_links_to_in_repo_class_and_appends_target_vocab() {
        let mut builder = GraphBuilder::new();
        let file_id = builder.ensure_file_node(Path::new("OrderController.java"));
        let controller = Symbol {
            name: "OrderController".to_string(),
            symbol_type: SymbolType::Class,
            qualified_name: Some("OrderController".to_string()),
            location: SourceLocation {
                file: "OrderController.java".to_string(),
                start_line: 1,
                end_line: 20,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        let service = Symbol {
            name: "OrderService".to_string(),
            symbol_type: SymbolType::Class,
            qualified_name: Some("OrderService".to_string()),
            location: SourceLocation {
                file: "OrderController.java".to_string(),
                start_line: 22,
                end_line: 40,
                start_column: 0,
                end_column: 1,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "java" }),
            ..Default::default()
        };
        builder.add_symbol(&controller, file_id);
        builder.add_symbol(&service, file_id);
        builder.build_resolution_indexes();
        builder
            .add_relation(&Relation {
                from: "OrderController".to_string(),
                to: "OrderService".to_string(),
                relation_type: RelationType::Injects,
                location: SourceLocation {
                    file: "OrderController.java".to_string(),
                    start_line: 5,
                    end_line: 5,
                    start_column: 0,
                    end_column: 1,
                },
                metadata: serde_json::json!({
                    "rule_id": "spring.jakarta.field_di",
                    "target_vocab": "dependency injection provider service"
                }),
                to_qualified_hint: None,
                to_type_hint: Some("class".to_string()),
                ..Default::default()
            })
            .unwrap();

        assert!(
            builder
                .edges
                .iter()
                .any(|e| e.edge_type == EdgeType::Injects),
            "Injects edge missing"
        );
        let svc = builder
            .nodes()
            .iter()
            .find(|n| n.name == "OrderService")
            .expect("OrderService");
        assert!(svc.properties.get("is_external_stub").map(String::as_str) != Some("true"));
        let tags = svc
            .properties
            .get("semantic_tags")
            .map(String::as_str)
            .unwrap_or("");
        assert!(
            tags.contains("dependency") && tags.contains("service"),
            "target_vocab should land on in-repo Injects target, got {tags:?}"
        );
    }
    #[test]
    fn materialized_fields_keep_qualified_types_and_byte_spans() {
        let mut builder = GraphBuilder::new();
        builder.set_materialize_fields(true);
        let file = builder.ensure_file_node(Path::new("Order.java"));
        let mut symbol = sample_symbol();
        symbol.name = "Order".into();
        symbol.symbol_type = SymbolType::Class;
        symbol.fields = vec![rgctl_plugin_api::Field {
            source_span: None,
            name: "status".into(),
            field_type: Some("Status".into()),
            visibility: None,
        }];
        symbol.fields[0].source_span = Some(rgctl_plugin_api::FieldSourceSpan {
            start_byte: 100,
            end_byte: 120,
            name_rel_offset: Some(4),
            name_token_len: Some(6),
            name_span_overflow: None,
            start_line: 10,
            end_line: 10,
        });
        symbol.metadata = serde_json::json!({"field_type_fqns":{"status":"demo.Status"}});
        builder.add_symbol(&symbol, file);
        let field = builder
            .nodes()
            .iter()
            .find(|n| n.name == "status")
            .expect("field");
        assert_eq!(field.get_property("field_type_fqn"), Some("demo.Status"));
        assert_eq!(field.start_line, Some(10));
        assert_eq!(field.start_byte, Some(100));
        assert_eq!(field.end_byte, Some(120));
        assert_eq!(field.name_rel_offset, Some(4));
        assert_eq!(field.name_token_len, Some(6));
    }

    #[test]
    fn parked_relation_import_module_hint_binds_php_dart_and_c_headers() {
        let mut builder = GraphBuilder::new();
        for (file, imp_name, _call_target) in [
            ("app.php", r"Vendor\Vuln\Client", r"Client::deserialize"),
            ("app.dart", "package:vuln_pub/client.dart", "client.parse"),
            ("app.c", "openssl/ssl.h", "ssl.read"),
        ] {
            let fid = builder.ensure_file_node(Path::new(file));
            let mut fn_sym = sample_symbol();
            fn_sym.name = "entry".into();
            fn_sym.qualified_name = Some(format!("{file}::entry"));
            fn_sym.location.file = file.into();
            builder.add_symbol(&fn_sym, fid);

            let mut imp_sym = sample_symbol();
            imp_sym.name = imp_name.into();
            imp_sym.qualified_name = Some(imp_name.into());
            imp_sym.symbol_type = SymbolType::Import;
            imp_sym.location.file = file.into();
            imp_sym.signature = None;
            builder.add_symbol(&imp_sym, fid);
        }
        builder.build_resolution_indexes();
        for (file, _, call_target) in [
            ("app.php", r"Vendor\Vuln\Client", r"Client::deserialize"),
            ("app.dart", "package:vuln_pub/client.dart", "client.parse"),
            ("app.c", "openssl/ssl.h", "ssl.read"),
        ] {
            builder
                .add_relation(&Relation {
                    from: format!("{file}::entry"),
                    to: call_target.into(),
                    relation_type: RelationType::Calls,
                    location: SourceLocation {
                        file: file.into(),
                        start_line: 4,
                        end_line: 4,
                        start_column: 0,
                        end_column: 10,
                    },
                    ..Default::default()
                })
                .unwrap();
        }
        let parked = builder.take_parked_relations();
        assert_eq!(parked.len(), 3);
        assert_eq!(
            parked[0].import_module_hint.as_deref(),
            Some(r"Vendor\Vuln\Client")
        );
        assert_eq!(
            parked[1].import_module_hint.as_deref(),
            Some("package:vuln_pub/client.dart")
        );
        assert_eq!(
            parked[2].import_module_hint.as_deref(),
            Some("openssl/ssl.h")
        );
    }

    #[test]
    fn tier1_c_extraction_avoids_json_metadata_and_resolves_header_impl_calls() {
        let registry = std::sync::Arc::new(rgctl_languages::default_registry());
        let extractor = crate::Extractor::new(registry);
        let hdr = extractor
            .extract_file_with_source(
                Path::new("include/helper.h"),
                b"int helper_calc(int x);\n".to_vec(),
            )
            .unwrap();
        let impl_c = extractor
            .extract_file_with_source(
                Path::new("src/helper.c"),
                b"int helper_calc(int x) { if (x > 0) { return x + 1; } return 0; }\n".to_vec(),
            )
            .unwrap();
        let caller_c = extractor
            .extract_file_with_source(
                Path::new("src/main.c"),
                b"int run_main(void) { return helper_calc(42); }\n".to_vec(),
            )
            .unwrap();

        for ext in [&hdr, &impl_c, &caller_c] {
            for sym in &ext.symbols {
                if sym.symbol_type == SymbolType::Function {
                    assert!(
                        sym.metadata.is_null(),
                        "C function symbol should keep metadata == Null (got {:?})",
                        sym.metadata
                    );
                }
            }
            for rel in &ext.relations {
                if rel.relation_type == RelationType::Calls {
                    assert!(
                        rel.metadata.is_null(),
                        "static C call relation should keep metadata == Null (got {:?})",
                        rel.metadata
                    );
                    assert_eq!(rel.language_str(), Some("c"));
                }
            }
        }

        let mut builder = GraphBuilder::new();
        extractor
            .populate_graph(&[hdr, impl_c, caller_c], &mut builder)
            .unwrap();
        let hot = builder.take_hot_functions();
        let (nodes, edges) = builder.into_graph();

        let impl_node = nodes
            .iter()
            .find(|n| n.name == "helper_calc" && n.file_path.as_deref() == Some("src/helper.c"))
            .expect("impl node");
        let caller_node = nodes
            .iter()
            .find(|n| n.name == "run_main")
            .expect("caller node");
        assert!(
            edges.iter().any(|e| {
                e.edge_type == EdgeType::Calls && e.from == caller_node.id && e.to == impl_node.id
            }),
            "cross-file C call with paired .h prototype must bind to .c implementation"
        );
        let impl_hot = hot
            .iter()
            .find(|h| h.id == impl_node.id)
            .expect("hot summary for impl");
        assert!(impl_hot.cyclomatic >= 2);
    }

    #[test]
    fn parallel_pass2_matches_single_thread_snapshot_digest_bit_for_bit() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        // Generate > 1,024 relations across multiple files including cross-file calls & external stubs
        std::fs::write(
            src_dir.join("Base.java"),
            "package demo;\npublic class Base { public int compute(int v) { return v + 1; } }\n",
        )
        .unwrap();
        for f_idx in 0..16 {
            let mut body =
                String::from("package demo;\nimport ext.ExternalClient;\npublic class Worker");
            body.push_str(&format!("{f_idx} extends Base {{\n"));
            body.push_str(
                "  public void run(int x) {\n    ExternalClient c = new ExternalClient();\n",
            );
            for c_idx in 0..80 {
                body.push_str(&format!("    compute({c_idx});\n"));
            }
            body.push_str("  }\n}\n");
            std::fs::write(src_dir.join(format!("Worker{f_idx}.java")), body).unwrap();
        }

        let run_with_threads = |threads: usize| -> String {
            let out_dir = tempfile::tempdir().unwrap();
            let snap = out_dir.path().join("graph.snapshot.bin");
            let mut cfg = rgctl_pipeline::PipelineConfig::default();
            cfg.show_progress = false;
            cfg.thread_count = Some(threads);
            let pipeline = rgctl_pipeline::ProcessingPipeline::with_config(
                std::sync::Arc::new(rgctl_languages::default_registry()),
                cfg,
            );
            let (_stats, digest) = pipeline
                .process_repository_to_snapshot(&src_dir, &snap, Some(out_dir.path()))
                .unwrap();
            digest
        };

        let single_digest = run_with_threads(1);
        let multi_digest = run_with_threads(4);
        assert_eq!(
            single_digest, multi_digest,
            "1-thread and 4-thread Pass-2 snapshot digests must match bit-for-bit"
        );
    }
}
