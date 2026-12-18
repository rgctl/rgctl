//! Structured query primitives over mmap snapshots (no `MemoryBackend` hydrate).
//!
//! # Index complexity (honest)
//! - Exact name: O(1) hash via shared Arc `name_index` ([`ColumnarGraphMmap::indexes_shared`]).
//! - Prefix / suffix / contains name patterns: O(|name keys|) scan of the HashMap keys.
//! - `--scope` on `qualified_name`: per-candidate node filter (no dedicated prefix index yet).
//! - Seedless edge scan: sequential typed-edge walk via [`SnapshotNodeStore::for_each_edge`].
//! - Seeded `callers` / `callees` / `relations`: O(log N + visited neighborhood) via zero-copy
//!   bidirectional CSR slices on v5+ snapshots (fallback O(E_type) on legacy stores).

use crate::csr::edge_type_to_u8;
use crate::schema::{EdgeType, Node, NodeType, SharedStr};
use crate::snapshot::SnapshotNodeStore;
use rgctl_error::{Error, Result};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use uuid::Uuid;

/// JSON schema version for structured-query envelopes.
///
/// v2: relations rows carry `occurrences`; `total` is distinct `(source,target,edge)` count.
pub const STRUCTURED_QUERY_SCHEMA_VERSION: u32 = 2;

/// All [`NodeType`] variants for inventory zero-count emission.
pub const ALL_NODE_TYPES: &[NodeType] = &[
    NodeType::Function,
    NodeType::Class,
    NodeType::Struct,
    NodeType::Enum,
    NodeType::Interface,
    NodeType::Annotation,
    NodeType::Module,
    NodeType::Variable,
    NodeType::File,
    NodeType::ConfigKey,
    NodeType::TypeAlias,
    NodeType::Macro,
    NodeType::Import,
    NodeType::Table,
    NodeType::Dependency,
    NodeType::Job,
    NodeType::BuildStep,
    NodeType::AnsiblePlaybook,
    NodeType::AnsiblePlay,
    NodeType::AnsibleTask,
    NodeType::AnsibleRole,
    NodeType::AnsibleHandler,
    NodeType::AnsibleVariable,
    NodeType::AnsibleTemplate,
    NodeType::ChefCookbook,
    NodeType::ChefRecipe,
    NodeType::ChefResource,
    NodeType::ChefAttribute,
    NodeType::ChefTemplate,
    NodeType::ChefCustomResource,
    NodeType::PuppetModule,
    NodeType::PuppetClass,
    NodeType::PuppetDefinedType,
    NodeType::PuppetResource,
    NodeType::PuppetVariable,
    NodeType::PuppetFact,
    NodeType::PuppetNode,
];

/// All [`EdgeType`] variants except [`EdgeType::Unknown`] for inventory zeros.
pub const ALL_EDGE_TYPES: &[EdgeType] = &[
    EdgeType::Calls,
    EdgeType::Contains,
    EdgeType::Uses,
    EdgeType::Implements,
    EdgeType::Extends,
    EdgeType::References,
    EdgeType::Instantiates,
    EdgeType::Modifies,
    EdgeType::UsesConfig,
    EdgeType::DefinedIn,
    EdgeType::DependsOn,
    EdgeType::IncludesRole,
    EdgeType::DependsOnRole,
    EdgeType::ExecutesTask,
    EdgeType::NotifiesHandler,
    EdgeType::IncludesPlaybook,
    EdgeType::RendersTemplate,
    EdgeType::DependsOnCookbook,
    EdgeType::IncludesRecipe,
    EdgeType::DeclaresResource,
    EdgeType::UsesTemplate,
    EdgeType::DefinesAttribute,
    EdgeType::NotifiesResource,
    EdgeType::DependsOnModule,
    EdgeType::IncludesClass,
    EdgeType::InheritsClass,
    EdgeType::RequiresResource,
    EdgeType::UsesFact,
    EdgeType::AnnotatedWith,
    EdgeType::Permits,
    EdgeType::Overrides,
    EdgeType::ExposesRoute,
    EdgeType::Injects,
    EdgeType::CoChangesWith,
];

/// How `--scope` filters `qualified_name` prefixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScopeMode {
    /// Keep nodes/endpoints whose FQN starts with the prefix.
    #[default]
    Inside,
    /// Keep nodes/endpoints whose FQN does not start with the prefix.
    Outside,
    /// For edges: keep pairs that straddle the prefix boundary.
    Crossing,
}

impl ScopeMode {
    /// Parse CLI token.
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "inside" | "in" => Ok(Self::Inside),
            "outside" | "out" => Ok(Self::Outside),
            "crossing" | "cross" => Ok(Self::Crossing),
            other => Err(Error::InvalidQuery(format!(
                "unknown scope-mode '{other}' (expected inside|outside|crossing)"
            ))),
        }
    }
}

/// Lean entity row for JSON.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EntityRow {
    /// Bare name
    pub name: String,
    /// Fully qualified name when present
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qualified_name: Option<String>,
    /// Declaration signature when present
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Node type (lowercase CLI form)
    #[serde(rename = "type")]
    pub node_type: String,
    /// Source file path
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Definition line
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Declaration start byte (Red-Green), when known
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_byte: Option<u32>,
    /// Declaration exclusive end byte, when known
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_byte: Option<u32>,
    /// Identifier token start byte, when known
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_start_byte: Option<u32>,
    /// Identifier token exclusive end byte, when known
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_end_byte: Option<u32>,
    /// Node UUID (string)
    pub id: String,
    /// Annotation argument text when `--show-attributes` and args are indexed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attributes: Option<String>,
}

/// Normalized manifest dependency scope filter for `rgctl relations --edge dependson --dep-scope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepScopeFilter {
    /// Normal / runtime / compile dependencies
    Runtime,
    /// Dev / test dependencies
    Dev,
    /// Build-time dependencies
    Build,
    /// Peer dependencies
    Peer,
}

impl DepScopeFilter {
    /// Parse CLI `--dep-scope` token.
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "runtime" | "normal" | "compile" => Ok(Self::Runtime),
            "dev" | "test" => Ok(Self::Dev),
            "build" => Ok(Self::Build),
            "peer" => Ok(Self::Peer),
            other => Err(Error::InvalidQuery(format!(
                "unknown dep-scope '{other}' (expected runtime|dev|build|peer)"
            ))),
        }
    }

    /// Corresponding `pad[4]` bitflag in [`crate::columnar_snapshot`].
    pub fn bit(self) -> u8 {
        match self {
            Self::Runtime => crate::columnar_snapshot::DEP_SCOPE_RUNTIME_BIT,
            Self::Dev => crate::columnar_snapshot::DEP_SCOPE_DEV_BIT,
            Self::Build => crate::columnar_snapshot::DEP_SCOPE_BUILD_BIT,
            Self::Peer => crate::columnar_snapshot::DEP_SCOPE_PEER_BIT,
        }
    }
}

/// Keyed edge row (direction-stable; never positional).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EdgeRow {
    /// Edge origin
    pub source: EntityRow,
    /// Edge type (lowercase CLI form)
    pub edge: String,
    /// Traversal direction for this emission
    pub direction: String,
    /// Edge destination
    pub target: EntityRow,
    /// Hop distance from seed (1 for seedless scans)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hops: Option<usize>,
    /// How many stored edges collapsed into this distinct relationship
    pub occurrences: usize,
    /// Normalized dependency scope (`runtime`, `dev`, `build`, `peer`) when present on `DependsOn` edges
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dep_scope: Option<String>,
}

/// Find / list result envelope.
#[derive(Debug, Clone, Serialize)]
pub struct FindResult {
    /// Schema version
    pub schema_version: u32,
    /// Emitted row count
    pub returned: usize,
    /// Matches before limit when known
    pub total: usize,
    /// Entity rows (empty when count_only)
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<EntityRow>,
}

/// Callers / callees envelope.
#[derive(Debug, Clone, Serialize)]
pub struct CallNeighborsResult {
    /// Schema version
    pub schema_version: u32,
    /// Resolved seed
    pub target: EntityRow,
    /// Neighbor rows
    pub neighbors: Vec<EntityRow>,
    /// Hop labels aligned with neighbors
    pub hops: Vec<usize>,
    /// Emitted neighbor count
    pub returned: usize,
    /// Total neighbors before limit
    pub total: usize,
    /// Requested depth
    pub depth: usize,
    /// `callers` or `callees`
    pub direction: String,
    /// Additional conservative same-name / untyped callers when `--include-untyped-method-matches` is set
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untyped_method_matches: Option<Vec<EntityRow>>,
    /// Non-breaking diagnostic hint (e.g. when a module seed has no direct callers)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Edge filter for `rgctl refs <SYMBOL>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RefsEdgeFilter {
    /// Default incoming reference edges (`References`, `Uses`, `Instantiates`, `Implements`, `Extends`, `AnnotatedWith`, `Injects`, plus `Calls` for callable targets)
    #[default]
    Default,
    /// Only `EdgeType::References`
    References,
    /// Only `EdgeType::Uses`
    Uses,
    /// Only incoming `NodeType::Import` consumers (`Uses` / `References`)
    Imports,
    /// Only `EdgeType::Calls`
    Calls,
    /// All incoming usage edges including `Calls`
    All,
}

impl RefsEdgeFilter {
    /// Parse CLI `--edge` token for `rgctl refs`.
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "references" | "reference" | "refs" => Ok(Self::References),
            "uses" | "use" => Ok(Self::Uses),
            "imports" | "import" => Ok(Self::Imports),
            "calls" | "call" => Ok(Self::Calls),
            "all" => Ok(Self::All),
            other => Err(Error::InvalidQuery(format!(
                "unknown refs --edge '{other}' (expected references|uses|imports|calls|all)"
            ))),
        }
    }
}

/// One incoming reference entry returned by `rgctl refs`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ReferenceRow {
    /// Referencing symbol / import node
    pub node: EntityRow,
    /// Edge type connecting `node -> target` (lowercase CLI form)
    pub edge: String,
    /// Source file path of the referencing entity
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Definition/usage line of the referencing entity
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

/// `rgctl refs` result envelope.
#[derive(Debug, Clone, Serialize)]
pub struct RefsResult {
    /// Schema version
    pub schema_version: u32,
    /// Resolved target symbol
    pub target: EntityRow,
    /// Emitted reference count
    pub returned: usize,
    /// Total references before limit
    pub total: usize,
    /// Deterministic reference rows
    pub references: Vec<ReferenceRow>,
}

/// Grouping dimension for `rgctl relations --group-by`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationGroupBy {
    /// Group by repo-relative file path
    File,
    /// Group by module path (extension and trailing `/mod`, `/lib`, `/index` stripped)
    Module,
    /// Group by parent directory
    Dir,
}

impl RelationGroupBy {
    /// Parse CLI `--group-by` token.
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "file" | "files" => Ok(Self::File),
            "module" | "mod" | "modules" => Ok(Self::Module),
            "dir" | "directory" | "dirs" => Ok(Self::Dir),
            other => Err(Error::InvalidQuery(format!(
                "unknown relations --group-by '{other}' (expected file|module|dir)"
            ))),
        }
    }

    /// Canonical CLI string for JSON envelopes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Module => "module",
            Self::Dir => "dir",
        }
    }
}

/// Aggregated bucket-to-bucket dependency row (`rgctl relations --group-by`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GroupedRelationRow {
    /// Source bucket key
    pub source: String,
    /// Target bucket key
    pub target: String,
    /// Distinct symbol-level edges aggregated into this bucket pair
    pub count: usize,
    /// Sum of raw edge occurrences aggregated into this bucket pair
    pub occurrences: usize,
}

/// Bidirectional dependency cycle pair (`A <-> B`) detected in grouped relations.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GroupedCyclePair {
    /// Lexicographically first bucket key
    pub a: String,
    /// Lexicographically second bucket key
    pub b: String,
    /// Distinct edges from `a` to `b`
    pub a_to_b: usize,
    /// Distinct edges from `b` to `a`
    pub b_to_a: usize,
}

/// Relations envelope.
#[derive(Debug, Clone, Serialize)]
pub struct RelationsResult {
    /// Schema version
    pub schema_version: u32,
    /// Optional resolved seed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<EntityRow>,
    /// Keyed edges (empty when `--group-by` is used)
    pub edges: Vec<EdgeRow>,
    /// Emitted count
    pub returned: usize,
    /// Total before limit
    pub total: usize,
    /// Grouping dimension when `--group-by` is set
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_by: Option<String>,
    /// Aggregated bucket-to-bucket edges when `--group-by` is set (self-loops excluded)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<GroupedRelationRow>>,
    /// Bidirectional cycle pairs (`A <-> B`) when `--group-by` is set
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycles: Option<Vec<GroupedCyclePair>>,
}

/// Inventory envelope.
#[derive(Debug, Clone, Serialize)]
pub struct InventoryResult {
    /// Schema version
    pub schema_version: u32,
    /// Aggregation dimension
    pub by: String,
    /// Counts (includes zeros for type/edge)
    pub counts: Vec<InventoryCount>,
}

/// One inventory bucket.
#[derive(Debug, Clone, Serialize)]
pub struct InventoryCount {
    /// Bucket key (type/edge/lang/file/community/crate/dir)
    pub key: String,
    /// Primary count. For `--by edge`: distinct `(source,target)` relationships
    /// (aligned with `relations.total`). For `--by crate|dir`: file count. For other dimensions: entity count.
    pub count: usize,
    /// Raw stored edge instances when `count` is distinct (`--by edge` only).
    /// Omitted for non-edge inventories.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurrences: Option<usize>,
    /// File count in this bucket (`--by crate|dir` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<usize>,
    /// Total lines of code across files in this bucket (`--by crate|dir` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loc: Option<usize>,
    /// Production (non-test) lines of code (`--by crate|dir` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prod_loc: Option<usize>,
    /// Test/benchmark lines of code (`--by crate|dir` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_loc: Option<usize>,
}

impl InventoryCount {
    fn simple(key: String, count: usize) -> Self {
        Self {
            key,
            count,
            occurrences: None,
            files: None,
            loc: None,
            prod_loc: None,
            test_loc: None,
        }
    }

    fn with_occurrences(key: String, count: usize, occurrences: usize) -> Self {
        Self {
            key,
            count,
            occurrences: Some(occurrences),
            files: None,
            loc: None,
            prod_loc: None,
            test_loc: None,
        }
    }
}

/// Filters shared by find / resolve.
#[derive(Debug, Clone, Default)]
pub struct QueryFilters {
    /// Node type filter
    pub node_type: Option<NodeType>,
    /// Path glob (`*` wildcards; `?` single char)
    pub file_glob: Option<String>,
    /// Language id (property `language` or file extension heuristic)
    pub lang: Option<String>,
    /// qualified_name prefix
    pub scope: Option<String>,
    /// Scope mode
    pub scope_mode: ScopeMode,
    /// Enclosing class/type name filter
    pub class: Option<String>,
    /// Definition start line (disambiguates same-class overloads)
    pub line: Option<usize>,
    /// Max rows (None = unbounded)
    pub limit: Option<usize>,
    /// Count only
    pub count_only: bool,
    /// Exact name match (no glob)
    pub exact: bool,
    /// Annotation invert: simple names / `@Name` / FQNs (OR). When set, `find` returns
    /// AnnotatedWith **sources** matching any listed annotation.
    pub annotation_names: Option<Vec<String>>,
    /// Request annotation argument payloads when indexed (`--show-attributes`).
    pub show_attributes: bool,
    /// Optional map `source_id\0annotation_simple` → arguments (from sidecar).
    pub annotation_arg_index: Option<HashMap<String, String>>,
    /// Conservative refactoring audit flag: include same-name / untyped method callers.
    pub include_untyped_method_matches: bool,
    /// Optional dependency scope filter for `relations --edge dependson`.
    pub dep_scope: Option<DepScopeFilter>,
    /// Optional grouping dimension for `relations --group-by file|module|dir`.
    pub group_by: Option<RelationGroupBy>,
}

/// Session over an open snapshot store.
pub struct StructuredQuery<'a> {
    store: &'a SnapshotNodeStore,
}

impl<'a> StructuredQuery<'a> {
    /// Borrow a snapshot store (must already be open; no hydrate).
    pub fn new(store: &'a SnapshotNodeStore) -> Self {
        Self { store }
    }

    /// Documented serve offload contract: call heavy methods from `spawn_blocking`.
    pub fn serve_offload_note() -> &'static str {
        "When invoking StructuredQuery from rgctl serve, run find/callers/relations/inventory on spawn_blocking"
    }

    fn project(node: &Node) -> EntityRow {
        let (name_start_byte, name_end_byte) = match (node.start_byte, node.name_rel_offset) {
            (Some(start), Some(rel)) => {
                let ns = start.saturating_add(u32::from(rel));
                let len = node
                    .name_token_len
                    .map(u32::from)
                    .unwrap_or_else(|| node.name.len() as u32);
                (Some(ns), Some(ns.saturating_add(len)))
            }
            (Some(start), None) => {
                if let Some((rel, len)) = node.name_span_overflow {
                    let ns = start.saturating_add(rel);
                    (Some(ns), Some(ns.saturating_add(len)))
                } else {
                    (None, None)
                }
            }
            _ => (None, None),
        };
        EntityRow {
            name: node.name.to_string(),
            qualified_name: node.qualified_name.as_ref().map(|s| s.to_string()),
            signature: node.signature_text().map(str::to_string),
            node_type: node_type_cli(node.node_type),
            file: node.file_path.as_ref().map(|s| s.to_string()),
            line: node.start_line,
            start_byte: node.start_byte,
            end_byte: node.end_byte,
            name_start_byte,
            name_end_byte,
            id: node.id.to_string(),
            attributes: None,
        }
    }

    fn project_with_annotation_attrs(
        node: &Node,
        annots: &[String],
        arg_index: Option<&HashMap<String, String>>,
        matched_annots: Option<&Vec<String>>,
    ) -> EntityRow {
        let mut row = Self::project(node);
        let mut parts = Vec::new();
        for a in annots {
            let simple = normalize_annotation_name(a);
            let simple_tail = annotation_simple_tail(simple.as_str());
            let mut found_args = None;
            if let Some(idx) = arg_index {
                let key = format!("{}\0{a}", node.id);
                if let Some(args) = idx.get(&key) {
                    found_args = Some((a.as_str(), args.as_str()));
                } else {
                    let key2 = format!("{}\0{simple}", node.id);
                    if let Some(args) = idx.get(&key2) {
                        found_args = Some((simple.as_str(), args.as_str()));
                    } else {
                        let key3 = format!("{}\0{simple_tail}", node.id);
                        if let Some(args) = idx.get(&key3) {
                            found_args = Some((simple_tail, args.as_str()));
                        }
                    }
                }
            }
            if let Some((label, args)) = found_args {
                parts.push(format!("@{label}{args}"));
            } else if matched_annots.is_some_and(|m| {
                m.iter().any(|ma| {
                    ma == &simple
                        || ma == simple_tail
                        || ma == a
                        || annotation_simple_tail(ma) == simple_tail
                })
            }) {
                parts.push(format!("@{simple_tail}"));
            }
        }
        if !parts.is_empty() {
            row.attributes = Some(parts.join("; "));
        }
        row
    }

    fn matches_scope(node: &Node, scope: Option<&str>, mode: ScopeMode) -> bool {
        let Some(prefix) = scope else {
            return mode != ScopeMode::Crossing;
        };
        let inside = node_in_scope(node, prefix);
        match mode {
            ScopeMode::Inside => inside,
            ScopeMode::Outside => !inside,
            // Node-level crossing is meaningless; treat as inside for node filters.
            ScopeMode::Crossing => inside,
        }
    }

    fn edge_scope_ok(src: &Node, dst: &Node, scope: Option<&str>, mode: ScopeMode) -> bool {
        let Some(prefix) = scope else {
            return true;
        };
        let s = node_in_scope(src, prefix);
        let d = node_in_scope(dst, prefix);
        match mode {
            // Migration-friendly: keep edges whose *source* is in-scope (annotations /
            // base types are often external). Use Crossing for true boundary edges.
            ScopeMode::Inside => s,
            ScopeMode::Outside => !s,
            ScopeMode::Crossing => s != d,
        }
    }

    fn matches_file(node: &Node, glob: Option<&str>) -> bool {
        let Some(raw) = glob else {
            return true;
        };
        let path = node.file_path.as_deref().unwrap_or("");
        file_path_matches_glob(path, raw)
    }

    fn matches_lang(node: &Node, lang: Option<&str>) -> bool {
        let Some(want) = lang else {
            return true;
        };
        let want = want.to_ascii_lowercase();
        if let Some(v) = node.get_property("language") {
            return v.eq_ignore_ascii_case(&want);
        }
        let ext = node
            .file_path
            .as_deref()
            .and_then(|p| p.rsplit('.').next())
            .unwrap_or("");
        lang_from_ext(ext).eq_ignore_ascii_case(&want)
    }

    fn matches_class(node: &Node, class: Option<&str>) -> bool {
        let Some(c) = class else {
            return true;
        };
        if let Some(qn) = node.qualified_name.as_deref()
            && qn.contains(c)
        {
            return true;
        }
        if let Some(v) = node.get_property("class") {
            return v == c;
        }
        if let Some(v) = node.get_property("enclosing_type") {
            return v == c;
        }
        false
    }

    fn node_passes(&self, node: &Node, f: &QueryFilters) -> bool {
        if let Some(t) = f.node_type
            && node.node_type != t
        {
            return false;
        }
        if !Self::matches_file(node, f.file_glob.as_deref()) {
            return false;
        }
        if !Self::matches_lang(node, f.lang.as_deref()) {
            return false;
        }
        if !Self::matches_scope(node, f.scope.as_deref(), f.scope_mode) {
            return false;
        }
        if !Self::matches_class(node, f.class.as_deref()) {
            return false;
        }
        if let Some(want_line) = f.line
            && node.start_line != Some(want_line)
        {
            return false;
        }
        true
    }

    #[allow(clippy::type_complexity)]
    fn indexes(
        &self,
    ) -> Result<Option<Arc<(HashMap<String, Vec<Uuid>>, HashMap<NodeType, Vec<Uuid>>)>>> {
        self.store
            .columnar()
            .map(|c| c.indexes_shared())
            .transpose()
    }

    /// Resolve a unique symbol or return ambiguity / not-found errors.
    ///
    /// Note: `--scope` / `--scope-mode` on `callers`, `callees`, and seeded
    /// `relations` filter the neighbor/edge side (not the seed itself), except
    /// as a tiebreaker when `ScopeMode::Inside` narrows an otherwise-ambiguous seed.
    pub fn resolve_symbol(&self, symbol: &str, filters: &QueryFilters) -> Result<Node> {
        self.resolve_symbol_inner(symbol, filters, false)
    }

    fn resolve_symbol_inner(
        &self,
        symbol: &str,
        filters: &QueryFilters,
        exclude_imports: bool,
    ) -> Result<Node> {
        let mut seed_filters = filters.clone();
        seed_filters.scope = None;
        let need_cold = Self::filters_need_cold_ext(&seed_filters);
        let mut matches = self.lookup_name_candidates(symbol, filters.exact, need_cold)?;
        matches.retain(|n| {
            if exclude_imports && filters.node_type.is_none() && n.node_type == NodeType::Import {
                return false;
            }
            self.node_passes(n, &seed_filters)
        });
        if matches.len() > 1 && filters.scope.is_some() && filters.scope_mode == ScopeMode::Inside {
            let scoped: Vec<Node> = matches
                .iter()
                .filter(|n| Self::matches_scope(n, filters.scope.as_deref(), ScopeMode::Inside))
                .cloned()
                .collect();
            if !scoped.is_empty() {
                matches = scoped;
            }
        }
        if matches.len() > 1 && filters.node_type.is_none() {
            // Collapse same-type constructor (`<init>`) collision: when a single
            // Class/Interface/Struct shares its simple name with its `<init>`
            // constructor Function(s), resolve to the enclosing type declaration.
            let non_ctor_types: Vec<usize> = matches
                .iter()
                .enumerate()
                .filter(|(_, n)| is_aggregate_container_type(n.node_type))
                .map(|(i, _)| i)
                .collect();
            if non_ctor_types.len() == 1 {
                let mut all_others_are_ctors = matches.iter().all(|n| {
                    is_aggregate_container_type(n.node_type) || is_same_name_constructor_node(n)
                });
                if !all_others_are_ctors && !need_cold {
                    // Hydrate cold properties only on the rare Function candidates that
                    // could carry `is_constructor` / `kind=constructor` without a QN match.
                    all_others_are_ctors = true;
                    for n in &matches {
                        if !is_aggregate_container_type(n.node_type)
                            && !is_same_name_constructor_node(n)
                        {
                            let cold_ctor = self
                                .store
                                .get_node(n.id)?
                                .is_some_and(|cn| is_same_name_constructor_node(&cn));
                            if !cold_ctor {
                                all_others_are_ctors = false;
                                break;
                            }
                        }
                    }
                }
                if all_others_are_ctors {
                    return Ok(matches.swap_remove(non_ctor_types[0]));
                }
            }
        }
        match matches.len() {
            0 => Err(Error::NodeNotFound(symbol.to_string())),
            1 => Ok(matches.remove(0)),
            n => {
                let candidates = matches
                    .into_iter()
                    .take(50)
                    .map(|node| rgctl_error::SymbolCandidate {
                        id: node.id.to_string(),
                        name: node.name.to_string(),
                        qualified_name: node.qualified_name.as_ref().map(|s| s.to_string()),
                        node_type: node_type_cli(node.node_type),
                        file: node.file_path.as_ref().map(|s| s.to_string()),
                        line: node.start_line,
                    })
                    .collect();
                Err(Error::AmbiguousSymbol {
                    name: symbol.to_string(),
                    count: n,
                    candidates,
                })
            }
        }
    }

    fn load_node_by_id(&self, id: Uuid, need_cold: bool) -> Result<Option<Node>> {
        if !need_cold && let Some(col) = self.store.columnar() {
            let Some(idx) = col.find_node_index(id) else {
                return Ok(None);
            };
            let mut n = col.materialize_node_hot_at(idx)?;
            if let Some(qn) = col.node_qualified_name_str(idx)? {
                n.qualified_name = Some(SharedStr::from(qn.to_string()));
            }
            return Ok(Some(n));
        }
        self.store.get_node(id)
    }

    fn lookup_name_candidates(
        &self,
        symbol: &str,
        exact: bool,
        need_cold: bool,
    ) -> Result<Vec<Node>> {
        if let Ok(uuid) = Uuid::parse_str(symbol)
            && let Some(n) = self.load_node_by_id(uuid, need_cold)?
        {
            return Ok(vec![n]);
        }
        if exact || !is_glob_pattern(symbol) {
            if let Some(indexes) = self.indexes()? {
                if let Some(ids) = indexes.0.get(symbol) {
                    let mut out = Vec::with_capacity(ids.len());
                    for id in ids {
                        if let Some(n) = self.load_node_by_id(*id, need_cold)? {
                            out.push(n);
                        }
                    }
                    if !out.is_empty() {
                        return Ok(out);
                    }
                }
            } else {
                return self.store.find_nodes_by_name(symbol);
            }
            // Fall through: also try qualified_name exact via type scan is expensive; return empty.
            return Ok(Vec::new());
        }
        // Glob over name keys (O(|keys|)).
        let Some(indexes) = self.indexes()? else {
            return Err(Error::GraphError(
                "name glob requires columnar snapshot indexes".into(),
            ));
        };
        let mut out = Vec::new();
        for (name, ids) in indexes.0.iter() {
            if glob_match(symbol, name) {
                for id in ids {
                    if let Some(n) = self.load_node_by_id(*id, need_cold)? {
                        out.push(n);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Entity search (`rgctl find`).
    pub fn find(&self, pattern: Option<&str>, filters: &QueryFilters) -> Result<FindResult> {
        if filters.show_attributes {
            let has_annots = filters
                .annotation_names
                .as_ref()
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            if !has_annots {
                return Err(Error::InvalidQuery(
                    "--show-attributes requires --annotation".into(),
                ));
            }
            // Marker-only annotations still project as `@<simple_name>` when the
            // arg index is absent/empty — do not hard-fail.
        }

        if let Some(annots) = filters.annotation_names.as_ref()
            && !annots.is_empty()
        {
            return self.find_by_annotation(annots, pattern, filters);
        }

        let candidates = if let Some(pat) = pattern {
            if filters.node_type == Some(NodeType::Import) {
                self.find_import_candidates(pat, filters)?
            } else {
                let need_cold = Self::filters_need_cold_ext(filters);
                let mut c = self.lookup_name_candidates(pat, filters.exact, need_cold)?;
                c.retain(|n| self.node_passes(n, filters));
                c
            }
        } else {
            // Linear hot-column scan: filter on type/path/line/scope without N× cold_ext
            // deserializations; materialize cold only when class/property filters require it.
            self.collect_nodes_hot_scan(filters.node_type, filters)?
        };

        Self::finish_find(candidates, filters)
    }

    /// Hot-column import search matching `pat` against both `name` and `qualified_name`
    /// (exact, glob, and namespace boundary prefixes such as `pkg::`, `pkg.`, `pkg/`).
    fn find_import_candidates(&self, pat: &str, filters: &QueryFilters) -> Result<Vec<Node>> {
        let need_cold = Self::filters_need_cold_ext(filters);
        if let Ok(uuid) = Uuid::parse_str(pat)
            && let Some(n) = self.load_node_by_id(uuid, need_cold)?
        {
            if self.node_passes(&n, filters) {
                return Ok(vec![n]);
            }
            return Ok(Vec::new());
        }
        let scope_want = filters.scope.as_deref().map(normalize_scope_want);
        if let Some(col) = self.store.columnar() {
            if filters.scope.is_none() && filters.scope_mode == ScopeMode::Crossing {
                return Ok(Vec::new());
            }
            let mut out = Vec::new();
            for idx in 0..col.node_count() {
                if col.node_type_at(idx)? != NodeType::Import {
                    continue;
                }
                if let Some(want_line) = filters.line {
                    let row = col.node_row_at(idx)?;
                    if row.start_line == 0 || row.start_line as usize != want_line {
                        continue;
                    }
                }
                let file_path = col.node_file_path_str(idx)?;
                if let Some(glob) = filters.file_glob.as_deref()
                    && !file_path_matches_glob(file_path.unwrap_or(""), glob)
                {
                    continue;
                }
                let qn = col.node_qualified_name_str(idx)?;
                if let Some(want) = scope_want.as_deref() {
                    let inside = scope_matches_hot(qn, file_path, want);
                    let keep = match filters.scope_mode {
                        ScopeMode::Inside | ScopeMode::Crossing => inside,
                        ScopeMode::Outside => !inside,
                    };
                    if !keep {
                        continue;
                    }
                }
                let name = col.node_name_str(idx)?;
                if !import_target_matches(name, qn, pat, filters.exact) {
                    continue;
                }
                let node = if need_cold {
                    col.materialize_node_at(idx)?
                } else {
                    let mut n = col.materialize_node_hot_at(idx)?;
                    if let Some(q) = qn {
                        n.qualified_name = Some(SharedStr::from(q.to_string()));
                    }
                    n
                };
                if self.node_passes(&node, filters) {
                    out.push(node);
                }
            }
            return Ok(out);
        }

        let mut out = Vec::new();
        for id in self.store.all_node_ids() {
            let Some(n) = self.store.get_node(id)? else {
                continue;
            };
            if n.node_type != NodeType::Import {
                continue;
            }
            if !import_target_matches(&n.name, n.qualified_name.as_deref(), pat, filters.exact) {
                continue;
            }
            if self.node_passes(&n, filters) {
                out.push(n);
            }
        }
        Ok(out)
    }

    /// Whether query filters require cold `properties` / labels (not hot columns + qn).
    fn filters_need_cold_ext(filters: &QueryFilters) -> bool {
        filters.class.is_some()
    }

    /// Sequential columnar scan with hot-column pre-filter; cold_ext only when needed.
    fn collect_nodes_hot_scan(
        &self,
        type_filter: Option<NodeType>,
        filters: &QueryFilters,
    ) -> Result<Vec<Node>> {
        if let Some(col) = self.store.columnar() {
            if filters.scope.is_none() && filters.scope_mode == ScopeMode::Crossing {
                return Ok(Vec::new());
            }
            let need_cold = Self::filters_need_cold_ext(filters);
            let scope_want = filters.scope.as_deref().map(normalize_scope_want);
            let mut out = Vec::new();
            for idx in 0..col.node_count() {
                if let Some(want) = type_filter
                    && col.node_type_at(idx)? != want
                {
                    continue;
                }
                if let Some(want_line) = filters.line {
                    let row = col.node_row_at(idx)?;
                    if row.start_line == 0 || row.start_line as usize != want_line {
                        continue;
                    }
                }
                let file_path = col.node_file_path_str(idx)?;
                if let Some(glob) = filters.file_glob.as_deref()
                    && !file_path_matches_glob(file_path.unwrap_or(""), glob)
                {
                    continue;
                }
                let qn = col.node_qualified_name_str(idx)?;
                if let Some(want) = scope_want.as_deref() {
                    let inside = scope_matches_hot(qn, file_path, want);
                    let keep = match filters.scope_mode {
                        ScopeMode::Inside | ScopeMode::Crossing => inside,
                        ScopeMode::Outside => !inside,
                    };
                    if !keep {
                        continue;
                    }
                }
                let node = if need_cold {
                    col.materialize_node_at(idx)?
                } else {
                    let mut n = col.materialize_node_hot_at(idx)?;
                    if let Some(q) = qn {
                        n.qualified_name = Some(SharedStr::from(q.to_string()));
                    }
                    n
                };
                if self.node_passes(&node, filters) {
                    out.push(node);
                }
            }
            return Ok(out);
        }

        let mut out = Vec::new();
        for id in self.store.all_node_ids() {
            let Some(n) = self.store.get_node(id)? else {
                continue;
            };
            if let Some(t) = type_filter
                && n.node_type != t
            {
                continue;
            }
            if self.node_passes(&n, filters) {
                out.push(n);
            }
        }
        Ok(out)
    }

    /// Invert AnnotatedWith: return sources carrying any of the listed annotations (OR).
    fn find_by_annotation(
        &self,
        annots: &[String],
        pattern: Option<&str>,
        filters: &QueryFilters,
    ) -> Result<FindResult> {
        let normalized: Vec<String> = annots
            .iter()
            .map(|a| normalize_annotation_name(a))
            .filter(|a| !a.is_empty())
            .collect();
        if normalized.is_empty() {
            return Err(Error::InvalidQuery(
                "--annotation requires at least one name (e.g. @MessageDriven)".into(),
            ));
        }

        let mut seen = HashSet::new();
        let mut matched_annots: HashMap<Uuid, Vec<String>> = HashMap::new();
        let mut candidates: Vec<Node> = Vec::new();
        if let Some((col, csr)) = self
            .store
            .columnar()
            .and_then(|c| c.csr().map(|csr| (c, csr)))
        {
            let need_cold = Self::filters_need_cold_ext(filters) || filters.show_attributes;
            for dst_idx in 0..col.node_count() {
                let srcs = csr.in_neighbors_of_type(dst_idx as u32, EdgeType::AnnotatedWith);
                if srcs.is_empty() {
                    continue;
                }
                let mut ann = col.materialize_node_hot_at(dst_idx)?;
                if let Some(qn) = col.node_qualified_name_str(dst_idx)? {
                    ann.qualified_name = Some(SharedStr::from(qn.to_string()));
                }
                if !normalized
                    .iter()
                    .any(|want| annotation_name_matches(&ann, want))
                {
                    continue;
                }
                let simple = annotation_simple_tail(ann.name.as_str()).to_string();
                for &src_u32 in srcs {
                    let src_idx = src_u32 as usize;
                    let from = col.node_id_at(src_idx)?;
                    let list = matched_annots.entry(from).or_default();
                    if !list.contains(&simple) {
                        list.push(simple.clone());
                    }
                    if !seen.insert(from) {
                        continue;
                    }
                    let src = if need_cold {
                        col.materialize_node_at(src_idx)?
                    } else {
                        let mut n = col.materialize_node_hot_at(src_idx)?;
                        if let Some(qn) = col.node_qualified_name_str(src_idx)? {
                            n.qualified_name = Some(SharedStr::from(qn.to_string()));
                        }
                        n
                    };
                    if let Some(pat) = pattern {
                        let ok = if filters.exact || !is_glob_pattern(pat) {
                            src.name == pat
                        } else {
                            glob_match(pat, &src.name)
                        };
                        if !ok {
                            continue;
                        }
                    }
                    if self.node_passes(&src, filters) {
                        candidates.push(src);
                    }
                }
            }
            return Self::finish_find_annotated(candidates, filters, &normalized, &matched_annots);
        }
        self.store.for_each_edge(|from, to, et| {
            if et != EdgeType::AnnotatedWith {
                return Ok(());
            }
            let Some(ann) = self.store.get_node(to)? else {
                return Ok(());
            };
            if !normalized
                .iter()
                .any(|want| annotation_name_matches(&ann, want))
            {
                return Ok(());
            }
            let simple = annotation_simple_tail(ann.name.as_str()).to_string();
            let list = matched_annots.entry(from).or_default();
            if !list.contains(&simple) {
                list.push(simple);
            }
            if !seen.insert(from) {
                return Ok(());
            }
            let Some(src) = self.store.get_node(from)? else {
                return Ok(());
            };
            if let Some(pat) = pattern {
                let ok = if filters.exact || !is_glob_pattern(pat) {
                    src.name == pat
                } else {
                    glob_match(pat, &src.name)
                };
                if !ok {
                    return Ok(());
                }
            }
            if self.node_passes(&src, filters) {
                candidates.push(src);
            }
            Ok(())
        })?;

        Self::finish_find_annotated(candidates, filters, &normalized, &matched_annots)
    }

    fn sort_find_candidates(candidates: &mut [Node]) {
        candidates.sort_unstable_by(|a, b| {
            a.file_path
                .as_deref()
                .cmp(&b.file_path.as_deref())
                .then_with(|| a.start_line.cmp(&b.start_line))
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| {
                    a.qualified_name
                        .as_deref()
                        .cmp(&b.qualified_name.as_deref())
                })
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    fn finish_find_annotated(
        mut candidates: Vec<Node>,
        filters: &QueryFilters,
        annots: &[String],
        matched_annots: &HashMap<Uuid, Vec<String>>,
    ) -> Result<FindResult> {
        let total = candidates.len();
        let limit = filters.limit.unwrap_or(total);
        let arg_index = filters.annotation_arg_index.as_ref();
        let entities: Vec<EntityRow> = if filters.count_only {
            Vec::new()
        } else {
            Self::sort_find_candidates(&mut candidates);
            candidates
                .into_iter()
                .take(limit)
                .map(|n| {
                    if filters.show_attributes {
                        let matched = matched_annots.get(&n.id);
                        Self::project_with_annotation_attrs(&n, annots, arg_index, matched)
                    } else {
                        Self::project(&n)
                    }
                })
                .collect()
        };
        let returned = if filters.count_only {
            total.min(limit)
        } else {
            entities.len()
        };
        Ok(FindResult {
            schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
            returned,
            total,
            entities,
        })
    }

    fn finish_find(mut candidates: Vec<Node>, filters: &QueryFilters) -> Result<FindResult> {
        let total = candidates.len();
        let limit = filters.limit.unwrap_or(total);
        let entities: Vec<EntityRow> = if filters.count_only {
            Vec::new()
        } else {
            Self::sort_find_candidates(&mut candidates);
            candidates
                .into_iter()
                .take(limit)
                .map(|n| Self::project(&n))
                .collect()
        };
        let returned = if filters.count_only {
            total.min(limit)
        } else {
            entities.len()
        };
        Ok(FindResult {
            schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
            returned,
            total,
            entities,
        })
    }

    /// Collect member `Function` node IDs belonging to a container type node.
    ///
    /// For `NodeType::Module`, restricts members to functions genuinely owned by that module's
    /// file / subdirectory or multi-segment qualified path (eliminating bare-name cross-crate collisions).
    pub fn collect_member_functions_of_type(&self, type_node: &Node) -> Result<Vec<Uuid>> {
        if type_node.node_type == NodeType::Module {
            return self.collect_member_functions_of_module(type_node);
        }
        let qn = type_node
            .qualified_name
            .as_deref()
            .unwrap_or(type_node.name.as_str());
        let prefixes = member_qn_prefixes(qn);
        let simple_prefixes = member_qn_prefixes(&type_node.name);
        let type_fp = type_node.file_path.as_deref();
        let mut out = Vec::new();
        if let Some(col) = self.store.columnar() {
            for idx in 0..col.node_count() {
                if col.node_type_at(idx)? != NodeType::Function {
                    continue;
                }
                let Some(fqn) = col.node_qualified_name_str(idx)? else {
                    continue;
                };
                if prefixes.iter().any(|p| fqn.starts_with(p.as_str())) {
                    out.push(Uuid::from_bytes(col.node_row_at(idx)?.id));
                    continue;
                }
                if let Some(tfp) = type_fp
                    && col.node_file_path_str(idx)? == Some(tfp)
                    && simple_prefixes.iter().any(|p| fqn.starts_with(p.as_str()))
                {
                    out.push(Uuid::from_bytes(col.node_row_at(idx)?.id));
                }
            }
            return Ok(out);
        }
        for fn_node in
            self.collect_nodes_hot_scan(Some(NodeType::Function), &QueryFilters::default())?
        {
            if let Some(fqn) = fn_node.qualified_name.as_deref()
                && prefixes.iter().any(|p| fqn.starts_with(p))
            {
                out.push(fn_node.id);
                continue;
            }
            if type_node.file_path.is_some()
                && fn_node.file_path == type_node.file_path
                && fn_node
                    .qualified_name
                    .as_deref()
                    .is_some_and(|fqn| simple_prefixes.iter().any(|p| fqn.starts_with(p)))
            {
                out.push(fn_node.id);
            }
        }
        Ok(out)
    }

    /// Strict module member collection: requires file ownership (same file for inline modules,
    /// sibling `<dir>/<mod>.<ext>` or `<dir>/<mod>/...` for file-backed modules) or a multi-segment
    /// qualified module prefix when no `file_path` is recorded.
    fn collect_member_functions_of_module(&self, mod_node: &Node) -> Result<Vec<Uuid>> {
        let qn = mod_node
            .qualified_name
            .as_deref()
            .unwrap_or(mod_node.name.as_str());
        let prefixes = member_qn_prefixes(qn);
        let qn_is_multi_segment = qn.contains("::") || qn.contains('.') || qn.contains('\\');
        let mod_fp_norm = mod_node
            .file_path
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "<external>")
            .map(|p| p.replace('\\', "/"));
        let mod_name = mod_node.name.as_str();
        let parent_dir = mod_fp_norm.as_deref().and_then(|p| {
            p.rsplit_once('/')
                .map(|(dir, _)| dir.to_string())
                .or_else(|| Some(String::new()))
        });

        let fn_belongs_to_module = |fn_fp: Option<&str>, fn_qn: Option<&str>| -> bool {
            if let Some(ref mfp) = mod_fp_norm {
                let Some(raw_ffp) = fn_fp.filter(|s| !s.is_empty()) else {
                    return false;
                };
                let ffp = raw_ffp.replace('\\', "/");
                // Inline module in the exact same file: require QN prefix match.
                if ffp == *mfp {
                    return fn_qn
                        .is_some_and(|fqn| prefixes.iter().any(|p| fqn.starts_with(p.as_str())));
                }
                // Out-of-line child module file: `<parent_dir>/<mod_name>.<ext>` or `<parent_dir>/<mod_name>/...`
                if let Some(ref pdir) = parent_dir {
                    let subdir = if pdir.is_empty() {
                        format!("{mod_name}/")
                    } else {
                        format!("{pdir}/{mod_name}/")
                    };
                    if ffp.starts_with(&subdir) {
                        return true;
                    }
                    let file_stem_prefix = if pdir.is_empty() {
                        format!("{mod_name}.")
                    } else {
                        format!("{pdir}/{mod_name}.")
                    };
                    if let Some(rest) = ffp.strip_prefix(&file_stem_prefix)
                        && !rest.contains('/')
                    {
                        return true;
                    }
                }
                return false;
            }
            // Synthetic / non-file-backed module: require multi-segment QN prefix (never bare simple name).
            qn_is_multi_segment
                && fn_qn.is_some_and(|fqn| prefixes.iter().any(|p| fqn.starts_with(p.as_str())))
        };

        let mut out = Vec::new();
        if let Some(col) = self.store.columnar() {
            for idx in 0..col.node_count() {
                if col.node_type_at(idx)? != NodeType::Function {
                    continue;
                }
                let fn_fp = col.node_file_path_str(idx)?;
                let fn_qn = col.node_qualified_name_str(idx)?;
                if fn_belongs_to_module(fn_fp, fn_qn) {
                    out.push(Uuid::from_bytes(col.node_row_at(idx)?.id));
                }
            }
            return Ok(out);
        }
        for fn_node in
            self.collect_nodes_hot_scan(Some(NodeType::Function), &QueryFilters::default())?
        {
            if fn_belongs_to_module(
                fn_node.file_path.as_deref(),
                fn_node.qualified_name.as_deref(),
            ) {
                out.push(fn_node.id);
            }
        }
        Ok(out)
    }

    /// Incoming (`callers`) or outgoing (`callees`) CALLS.
    pub fn call_neighbors(
        &self,
        symbol: &str,
        incoming: bool,
        depth: usize,
        filters: &QueryFilters,
    ) -> Result<CallNeighborsResult> {
        let seed = self.resolve_symbol_inner(symbol, filters, true)?;
        let depth = depth.max(1);
        let mut found: Vec<(Uuid, usize)> = Vec::new();
        if let Some((col, csr)) = self
            .store
            .columnar()
            .and_then(|c| c.csr().map(|csr| (c, csr)))
        {
            if let Some(seed_idx) = col.find_node_index(seed.id) {
                let mut seen_idx = HashSet::from([seed_idx as u32]);
                let mut q = VecDeque::from([(seed_idx as u32, 0usize)]);
                if is_aggregate_container_type(seed.node_type) {
                    for member_id in self.collect_member_functions_of_type(&seed)? {
                        if let Some(m_idx) = col.find_node_index(member_id)
                            && seen_idx.insert(m_idx as u32)
                        {
                            q.push_back((m_idx as u32, 0usize));
                        }
                    }
                }
                while let Some((u, d)) = q.pop_front() {
                    if d >= depth {
                        continue;
                    }
                    let nexts = if incoming {
                        csr.in_neighbors_of_type(u, EdgeType::Calls)
                    } else {
                        csr.out_neighbors_of_type(u, EdgeType::Calls)
                    };
                    for &v in nexts {
                        if !seen_idx.insert(v) {
                            continue;
                        }
                        let hop = d + 1;
                        found.push((col.node_id_at(v as usize)?, hop));
                        if hop < depth {
                            q.push_back((v, hop));
                        }
                    }
                }
                if incoming && is_aggregate_container_type(seed.node_type) {
                    for &v in csr.in_neighbors_of_type(seed_idx as u32, EdgeType::Injects) {
                        if seen_idx.insert(v) {
                            found.push((col.node_id_at(v as usize)?, 1));
                        }
                    }
                    if seed.node_type == NodeType::Module {
                        for edge_ty in [EdgeType::Uses, EdgeType::References] {
                            for &v in csr.in_neighbors_of_type(seed_idx as u32, edge_ty) {
                                if seen_idx.insert(v) {
                                    found.push((col.node_id_at(v as usize)?, 1));
                                }
                            }
                        }
                    }
                }
            }
        } else {
            let adj = self.build_typed_adjacency(EdgeType::Calls)?;
            let mut seen = HashSet::from([seed.id]);
            let mut q = VecDeque::from([(seed.id, 0usize)]);
            if is_aggregate_container_type(seed.node_type) {
                for member_id in self.collect_member_functions_of_type(&seed)? {
                    if seen.insert(member_id) {
                        q.push_back((member_id, 0usize));
                    }
                }
            }
            while let Some((id, d)) = q.pop_front() {
                if d >= depth {
                    continue;
                }
                let nexts = if incoming {
                    adj.incoming.get(&id)
                } else {
                    adj.outgoing.get(&id)
                };
                let Some(nexts) = nexts else { continue };
                for &nid in nexts {
                    if !seen.insert(nid) {
                        continue;
                    }
                    let hop = d + 1;
                    found.push((nid, hop));
                    if hop < depth {
                        q.push_back((nid, hop));
                    }
                }
            }
            if incoming && is_aggregate_container_type(seed.node_type) {
                let inj = self.build_typed_adjacency(EdgeType::Injects)?;
                if let Some(injectors) = inj.incoming.get(&seed.id) {
                    for &nid in injectors {
                        if seen.insert(nid) {
                            found.push((nid, 1));
                        }
                    }
                }
                if seed.node_type == NodeType::Module {
                    for edge_ty in [EdgeType::Uses, EdgeType::References] {
                        let extra = self.build_typed_adjacency(edge_ty)?;
                        if let Some(consumers) = extra.incoming.get(&seed.id) {
                            for &nid in consumers {
                                if seen.insert(nid) {
                                    found.push((nid, 1));
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut neighbors = Vec::new();
        let mut hops = Vec::new();
        let mut emitted_ids: HashSet<Uuid> = HashSet::from([seed.id]);
        let col_hot = self
            .store
            .columnar()
            .filter(|_| !Self::filters_need_cold_ext(filters));
        for (id, hop) in &found {
            let n = if let Some(col) = col_hot {
                let Some(idx) = col.find_node_index(*id) else {
                    continue;
                };
                let mut node = col.materialize_node_hot_at(idx)?;
                if let Some(qn) = col.node_qualified_name_str(idx)? {
                    node.qualified_name = Some(SharedStr::from(qn.to_string()));
                }
                node
            } else {
                let Some(node) = self.store.get_node(*id)? else {
                    continue;
                };
                node
            };
            if let Some(prefix) = filters.scope.as_deref() {
                let keep = match filters.scope_mode {
                    ScopeMode::Inside => node_in_scope(&n, prefix),
                    ScopeMode::Outside => !node_in_scope(&n, prefix),
                    ScopeMode::Crossing => {
                        node_in_scope(&n, prefix) != node_in_scope(&seed, prefix)
                    }
                };
                if !keep {
                    continue;
                }
            }
            emitted_ids.insert(*id);
            neighbors.push(Self::project(&n));
            hops.push(*hop);
        }
        let untyped_method_matches = if incoming && filters.include_untyped_method_matches {
            Some(self.collect_untyped_method_matches(&seed, &emitted_ids, filters)?)
        } else {
            None
        };
        let hint = if incoming && seed.node_type == NodeType::Module && neighbors.is_empty() {
            Some(format!(
                "No direct callers found for module '{}'. Try: rgctl relations {} --edge uses --direction in",
                seed.name, seed.name
            ))
        } else {
            None
        };
        let total = neighbors.len();
        let limit = filters.limit.unwrap_or(total);
        if neighbors.len() > limit {
            neighbors.truncate(limit);
            hops.truncate(limit);
        }
        Ok(CallNeighborsResult {
            schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
            target: Self::project(&seed),
            returned: neighbors.len(),
            total,
            neighbors,
            hops,
            depth,
            direction: if incoming {
                "callers".into()
            } else {
                "callees".into()
            },
            untyped_method_matches,
            hint,
        })
    }

    /// Opt-in conservative audit: collect incoming callers targeting sibling/stub functions
    /// sharing `seed.name` (plus incoming `References` to `seed`) not already in `already_emitted`.
    fn collect_untyped_method_matches(
        &self,
        seed: &Node,
        already_emitted: &HashSet<Uuid>,
        filters: &QueryFilters,
    ) -> Result<Vec<EntityRow>> {
        let mut extra_ids: Vec<Uuid> = Vec::new();
        let mut seen: HashSet<Uuid> = already_emitted.clone();
        let need_cold = Self::filters_need_cold_ext(filters);
        let same_name = self.lookup_name_candidates(&seed.name, true, false)?;
        let sibling_ids: Vec<Uuid> = same_name
            .into_iter()
            .filter(|n| n.node_type == NodeType::Function && n.id != seed.id)
            .map(|n| n.id)
            .collect();

        if let Some((col, csr)) = self
            .store
            .columnar()
            .and_then(|c| c.csr().map(|csr| (c, csr)))
        {
            if let Some(seed_idx) = col.find_node_index(seed.id) {
                for &v in csr.in_neighbors_of_type(seed_idx as u32, EdgeType::References) {
                    let id = col.node_id_at(v as usize)?;
                    if seen.insert(id) {
                        extra_ids.push(id);
                    }
                }
            }
            for sib_id in sibling_ids {
                if let Some(sib_idx) = col.find_node_index(sib_id) {
                    for &v in csr.in_neighbors_of_type(sib_idx as u32, EdgeType::Calls) {
                        let id = col.node_id_at(v as usize)?;
                        if seen.insert(id) {
                            extra_ids.push(id);
                        }
                    }
                }
            }
        } else {
            let calls_adj = self.build_typed_adjacency(EdgeType::Calls)?;
            for sib_id in sibling_ids {
                if let Some(callers) = calls_adj.incoming.get(&sib_id) {
                    for &id in callers {
                        if seen.insert(id) {
                            extra_ids.push(id);
                        }
                    }
                }
            }
            let refs_adj = self.build_typed_adjacency(EdgeType::References)?;
            if let Some(refers) = refs_adj.incoming.get(&seed.id) {
                for &id in refers {
                    if seen.insert(id) {
                        extra_ids.push(id);
                    }
                }
            }
        }

        let mut rows = Vec::new();
        for id in extra_ids {
            let Some(n) = self.load_node_by_id(id, need_cold)? else {
                continue;
            };
            if let Some(prefix) = filters.scope.as_deref() {
                let keep = match filters.scope_mode {
                    ScopeMode::Inside => node_in_scope(&n, prefix),
                    ScopeMode::Outside => !node_in_scope(&n, prefix),
                    ScopeMode::Crossing => node_in_scope(&n, prefix) != node_in_scope(seed, prefix),
                };
                if !keep {
                    continue;
                }
            }
            rows.push(Self::project(&n));
        }
        rows.sort_by(|a, b| {
            (&a.file, &a.line, &a.name, &a.id).cmp(&(&b.file, &b.line, &b.name, &b.id))
        });
        if let Some(limit) = filters.limit
            && rows.len() > limit
        {
            rows.truncate(limit);
        }
        Ok(rows)
    }

    /// First-class incoming references/usages query (`rgctl refs <SYMBOL>`).
    ///
    /// Queries columnar CSR incoming edges (`References`, `Uses`, `Instantiates`, `Implements`,
    /// `Extends`, `AnnotatedWith`, `Injects`, and optionally `Calls`) in deterministic sorted order.
    pub fn refs(
        &self,
        symbol: &str,
        edge_filter: RefsEdgeFilter,
        filters: &QueryFilters,
    ) -> Result<RefsResult> {
        let seed = self.resolve_symbol_inner(symbol, filters, true)?;
        let edge_types: &[EdgeType] = match edge_filter {
            RefsEdgeFilter::Default => {
                if seed.node_type == NodeType::Function {
                    &[
                        EdgeType::References,
                        EdgeType::Uses,
                        EdgeType::Instantiates,
                        EdgeType::AnnotatedWith,
                        EdgeType::Injects,
                        EdgeType::Calls,
                    ]
                } else {
                    &[
                        EdgeType::References,
                        EdgeType::Uses,
                        EdgeType::Instantiates,
                        EdgeType::Implements,
                        EdgeType::Extends,
                        EdgeType::AnnotatedWith,
                        EdgeType::Injects,
                    ]
                }
            }
            RefsEdgeFilter::References => &[EdgeType::References],
            RefsEdgeFilter::Uses => &[EdgeType::Uses],
            RefsEdgeFilter::Imports => &[EdgeType::Uses, EdgeType::References],
            RefsEdgeFilter::Calls => &[EdgeType::Calls],
            RefsEdgeFilter::All => &[
                EdgeType::References,
                EdgeType::Uses,
                EdgeType::Instantiates,
                EdgeType::Implements,
                EdgeType::Extends,
                EdgeType::AnnotatedWith,
                EdgeType::Injects,
                EdgeType::Calls,
            ],
        };

        let mut pairs: Vec<(Uuid, EdgeType)> = Vec::new();
        let mut seen: FxHashSet<(Uuid, EdgeType)> = FxHashSet::default();

        if let Some((col, csr)) = self
            .store
            .columnar()
            .and_then(|c| c.csr().map(|csr| (c, csr)))
        {
            if let Some(seed_idx) = col.find_node_index(seed.id) {
                for &et in edge_types {
                    for &src_u32 in csr.in_neighbors_of_type(seed_idx as u32, et) {
                        let src_id = col.node_id_at(src_u32 as usize)?;
                        if seen.insert((src_id, et)) {
                            pairs.push((src_id, et));
                        }
                    }
                }
            }
        } else {
            self.store.for_each_edge(|from, to, et| {
                if to == seed.id && edge_types.contains(&et) && seen.insert((from, et)) {
                    pairs.push((from, et));
                }
                Ok(())
            })?;
        }

        let need_cold = Self::filters_need_cold_ext(filters);
        let mut references: Vec<ReferenceRow> = Vec::with_capacity(pairs.len());
        for (src_id, et) in pairs {
            let Some(n) = self.load_node_by_id(src_id, need_cold)? else {
                continue;
            };
            if edge_filter == RefsEdgeFilter::Imports && n.node_type != NodeType::Import {
                continue;
            }
            if let Some(prefix) = filters.scope.as_deref() {
                let keep = match filters.scope_mode {
                    ScopeMode::Inside => node_in_scope(&n, prefix),
                    ScopeMode::Outside => !node_in_scope(&n, prefix),
                    ScopeMode::Crossing => {
                        node_in_scope(&n, prefix) != node_in_scope(&seed, prefix)
                    }
                };
                if !keep {
                    continue;
                }
            }
            let row = Self::project(&n);
            let file = row.file.clone();
            let line = row.line;
            references.push(ReferenceRow {
                node: row,
                edge: edge_type_cli(et),
                file,
                line,
            });
        }

        references.sort_by(|a, b| {
            (&a.file, &a.line, &a.node.name, &a.edge, &a.node.id).cmp(&(
                &b.file,
                &b.line,
                &b.node.name,
                &b.edge,
                &b.node.id,
            ))
        });

        let total = references.len();
        if let Some(limit) = filters.limit
            && references.len() > limit
        {
            references.truncate(limit);
        }

        Ok(RefsResult {
            schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
            target: Self::project(&seed),
            returned: references.len(),
            total,
            references,
        })
    }

    /// Seeded or seedless relations.
    #[allow(clippy::too_many_arguments)]
    pub fn relations(
        &self,
        symbol: Option<&str>,
        edge: EdgeType,
        direction: RelationDirection,
        from_type: Option<NodeType>,
        to_type: Option<NodeType>,
        depth: usize,
        filters: &QueryFilters,
    ) -> Result<RelationsResult> {
        if let Some(sym) = symbol {
            return self.relations_seeded(sym, edge, direction, from_type, to_type, depth, filters);
        }
        self.relations_seedless(edge, direction, from_type, to_type, filters)
    }

    fn relations_seedless(
        &self,
        edge: EdgeType,
        direction: RelationDirection,
        from_type: Option<NodeType>,
        to_type: Option<NodeType>,
        filters: &QueryFilters,
    ) -> Result<RelationsResult> {
        let scope_want = filters.scope.as_deref().map(normalize_scope_want);
        if let Some(col) = self.store.columnar() {
            if let Some(group_by) = filters.group_by {
                return self.relations_seedless_grouped_columnar(
                    col,
                    edge,
                    direction,
                    from_type,
                    to_type,
                    scope_want.as_deref(),
                    filters,
                    group_by,
                );
            }
            // Columnar hot-only path (P8): filter types/scope on hot `NodeRow` + string slices
            // before materializing any `Node` or `EntityRow`, never touching cold `NodeExtension`
            // except for legacy snapshots missing `DependsOn` pad bits.
            let mut agg: FxHashMap<(Uuid, Uuid), EdgeRow> = FxHashMap::default();
            let load_hot = |idx: usize| -> Result<Node> {
                let mut n = col.materialize_node_hot_at(idx)?;
                if let Some(qn) = col.node_qualified_name_str(idx)? {
                    n.qualified_name = Some(SharedStr::from(qn.to_string()));
                }
                Ok(n)
            };
            self.store.for_each_edge_with_pad(|from, to, et, pad| {
                if et != edge {
                    return Ok(());
                }
                let scope_bits = if et == EdgeType::DependsOn {
                    pad[4] & 0xF0
                } else {
                    0
                };
                if let Some(want) = filters.dep_scope
                    && et == EdgeType::DependsOn
                    && scope_bits != 0
                    && (scope_bits & want.bit()) == 0
                {
                    return Ok(());
                }
                let key = match direction {
                    RelationDirection::In => (to, from),
                    RelationDirection::Out | RelationDirection::Both => (from, to),
                };
                if let Some(row) = agg.get_mut(&key) {
                    row.occurrences = row.occurrences.saturating_add(1);
                    return Ok(());
                }
                let Some(src_idx) = col.find_node_index(from) else {
                    return Ok(());
                };
                let Some(dst_idx) = col.find_node_index(to) else {
                    return Ok(());
                };
                if let Some(ft) = from_type
                    && col.node_type_at(src_idx)? != ft
                {
                    return Ok(());
                }
                if let Some(tt) = to_type
                    && col.node_type_at(dst_idx)? != tt
                {
                    return Ok(());
                }
                if let Some(want) = scope_want.as_deref() {
                    let s_in = scope_matches_hot(
                        col.node_qualified_name_str(src_idx)?,
                        col.node_file_path_str(src_idx)?,
                        want,
                    );
                    let keep = match filters.scope_mode {
                        ScopeMode::Inside => s_in,
                        ScopeMode::Outside => !s_in,
                        ScopeMode::Crossing => {
                            let d_in = scope_matches_hot(
                                col.node_qualified_name_str(dst_idx)?,
                                col.node_file_path_str(dst_idx)?,
                                want,
                            );
                            s_in != d_in
                        }
                    };
                    if !keep {
                        return Ok(());
                    }
                }
                if let Some(want) = filters.dep_scope
                    && et == EdgeType::DependsOn
                    && scope_bits == 0
                {
                    let dst_cold = col.materialize_node_at(dst_idx)?;
                    let prop_bits = dst_cold
                        .get_property("scope")
                        .map(crate::columnar_snapshot::dep_scope_bits_from_str)
                        .unwrap_or(0);
                    if (prop_bits & want.bit()) == 0 {
                        return Ok(());
                    }
                }
                let src = load_hot(src_idx)?;
                let dst = load_hot(dst_idx)?;
                let dep_scope = if et == EdgeType::DependsOn {
                    crate::columnar_snapshot::dep_scope_str_from_bits(scope_bits)
                } else {
                    None
                };
                let (source, target, dir_label) = match direction {
                    RelationDirection::In => (Self::project(&dst), Self::project(&src), "in"),
                    RelationDirection::Out | RelationDirection::Both => {
                        (Self::project(&src), Self::project(&dst), "out")
                    }
                };
                agg.insert(
                    key,
                    EdgeRow {
                        source,
                        edge: edge_type_cli(edge),
                        direction: dir_label.into(),
                        target,
                        hops: Some(1),
                        occurrences: 1,
                        dep_scope,
                    },
                );
                Ok(())
            })?;
            let total = agg.len();
            let mut edges: Vec<EdgeRow> = agg.into_values().collect();
            let limit = filters.limit.unwrap_or(usize::MAX);
            edges.sort_by(|a, b| {
                (&a.source.name, &a.target.name, &a.source.id, &a.target.id).cmp(&(
                    &b.source.name,
                    &b.target.name,
                    &b.source.id,
                    &b.target.id,
                ))
            });
            edges.truncate(limit);
            return Ok(RelationsResult {
                schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
                target: None,
                returned: edges.len(),
                total,
                edges,
                group_by: None,
                groups: None,
                cycles: None,
            });
        }

        // Legacy non-columnar fallback: aggregate distinct (source,target) with occurrences.
        let mut agg: FxHashMap<(Uuid, Uuid), EdgeRow> = FxHashMap::default();
        self.store.for_each_edge_with_pad(|from, to, et, pad| {
            if et != edge {
                return Ok(());
            }
            let scope_bits = if et == EdgeType::DependsOn {
                pad[4] & 0xF0
            } else {
                0
            };
            if let Some(want) = filters.dep_scope
                && et == EdgeType::DependsOn
                && scope_bits != 0
                && (scope_bits & want.bit()) == 0
            {
                return Ok(());
            }
            let Some(src) = self.store.get_node(from)? else {
                return Ok(());
            };
            let Some(dst) = self.store.get_node(to)? else {
                return Ok(());
            };
            if let Some(ft) = from_type
                && src.node_type != ft
            {
                return Ok(());
            }
            if let Some(tt) = to_type
                && dst.node_type != tt
            {
                return Ok(());
            }
            if let Some(want) = filters.dep_scope
                && et == EdgeType::DependsOn
                && scope_bits == 0
            {
                let prop_bits = dst
                    .get_property("scope")
                    .map(crate::columnar_snapshot::dep_scope_bits_from_str)
                    .unwrap_or(0);
                if (prop_bits & want.bit()) == 0 {
                    return Ok(());
                }
            }
            if !Self::edge_scope_ok(&src, &dst, filters.scope.as_deref(), filters.scope_mode) {
                return Ok(());
            }
            let dep_scope = if et == EdgeType::DependsOn {
                crate::columnar_snapshot::dep_scope_str_from_bits(scope_bits)
            } else {
                None
            };
            let (source, target, dir_label, key) = match direction {
                RelationDirection::In => {
                    (Self::project(&dst), Self::project(&src), "in", (to, from))
                }
                RelationDirection::Out | RelationDirection::Both => {
                    (Self::project(&src), Self::project(&dst), "out", (from, to))
                }
            };
            agg.entry(key)
                .and_modify(|row| row.occurrences = row.occurrences.saturating_add(1))
                .or_insert(EdgeRow {
                    source,
                    edge: edge_type_cli(edge),
                    direction: dir_label.into(),
                    target,
                    hops: Some(1),
                    occurrences: 1,
                    dep_scope,
                });
            Ok(())
        })?;
        let total = agg.len();
        let mut edges: Vec<EdgeRow> = agg.into_values().collect();
        if let Some(group_by) = filters.group_by {
            return Ok(build_grouped_relations_result(
                None,
                edges,
                group_by,
                filters.limit,
            ));
        }
        let limit = filters.limit.unwrap_or(usize::MAX);
        // Stable order for agents / goldens: source name, then target name.
        edges.sort_by(|a, b| {
            (&a.source.name, &a.target.name, &a.source.id, &a.target.id).cmp(&(
                &b.source.name,
                &b.target.name,
                &b.source.id,
                &b.target.id,
            ))
        });
        edges.truncate(limit);
        Ok(RelationsResult {
            schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
            target: None,
            returned: edges.len(),
            total,
            edges,
            group_by: None,
            groups: None,
            cycles: None,
        })
    }

    /// Zero-`EntityRow` hot-column streaming aggregation for `relations --group-by file|module|dir`.
    #[allow(clippy::too_many_arguments)]
    fn relations_seedless_grouped_columnar(
        &self,
        col: &crate::columnar_snapshot::ColumnarGraphMmap,
        edge: EdgeType,
        direction: RelationDirection,
        from_type: Option<NodeType>,
        to_type: Option<NodeType>,
        scope_want: Option<&str>,
        filters: &QueryFilters,
        group_by: RelationGroupBy,
    ) -> Result<RelationsResult> {
        let mut common_prefix = CommonAbsPrefix::default();
        for idx in 0..col.node_count() {
            if col.node_type_at(idx)? == NodeType::File
                && let Some(fp) = col.node_file_path_str(idx)?
            {
                common_prefix.observe(fp);
            }
        }
        if common_prefix.prefix.is_none() {
            for idx in 0..col.node_count() {
                if let Some(fp) = col
                    .node_file_path_str(idx)?
                    .filter(|s| !s.is_empty() && *s != "<external>")
                {
                    common_prefix.observe(fp);
                }
            }
        }
        let common_root = common_prefix.finish();

        // Track distinct `(src_idx, dst_idx)` symbol pairs with compact 8-byte keys so
        // `count` matches ungrouped distinct edges while `occurrences` sums raw occurrences.
        let mut seen_pairs: FxHashSet<(u32, u32)> = FxHashSet::default();
        let mut agg: FxHashMap<(String, String), (usize, usize)> = FxHashMap::default();

        self.store.for_each_edge_with_pad(|from, to, et, pad| {
            if et != edge {
                return Ok(());
            }
            let scope_bits = if et == EdgeType::DependsOn {
                pad[4] & 0xF0
            } else {
                0
            };
            if let Some(want) = filters.dep_scope
                && et == EdgeType::DependsOn
                && scope_bits != 0
                && (scope_bits & want.bit()) == 0
            {
                return Ok(());
            }
            let Some(src_idx) = col.find_node_index(from) else {
                return Ok(());
            };
            let Some(dst_idx) = col.find_node_index(to) else {
                return Ok(());
            };
            if let Some(ft) = from_type
                && col.node_type_at(src_idx)? != ft
            {
                return Ok(());
            }
            if let Some(tt) = to_type
                && col.node_type_at(dst_idx)? != tt
            {
                return Ok(());
            }
            let src_fp = col.node_file_path_str(src_idx)?;
            let dst_fp = col.node_file_path_str(dst_idx)?;
            if let Some(want) = scope_want {
                let s_in = scope_matches_hot(col.node_qualified_name_str(src_idx)?, src_fp, want);
                let keep = match filters.scope_mode {
                    ScopeMode::Inside => s_in,
                    ScopeMode::Outside => !s_in,
                    ScopeMode::Crossing => {
                        let d_in =
                            scope_matches_hot(col.node_qualified_name_str(dst_idx)?, dst_fp, want);
                        s_in != d_in
                    }
                };
                if !keep {
                    return Ok(());
                }
            }
            if let Some(want) = filters.dep_scope
                && et == EdgeType::DependsOn
                && scope_bits == 0
            {
                let dst_cold = col.materialize_node_at(dst_idx)?;
                let prop_bits = dst_cold
                    .get_property("scope")
                    .map(crate::columnar_snapshot::dep_scope_bits_from_str)
                    .unwrap_or(0);
                if (prop_bits & want.bit()) == 0 {
                    return Ok(());
                }
            }
            let (raw_src, raw_dst, pair_key) = match direction {
                RelationDirection::In => (dst_fp, src_fp, (dst_idx as u32, src_idx as u32)),
                RelationDirection::Out | RelationDirection::Both => {
                    (src_fp, dst_fp, (src_idx as u32, dst_idx as u32))
                }
            };
            let Some(src_b) = file_group_bucket(raw_src, group_by, common_root.as_deref()) else {
                return Ok(());
            };
            let Some(dst_b) = file_group_bucket(raw_dst, group_by, common_root.as_deref()) else {
                return Ok(());
            };
            if src_b == dst_b {
                return Ok(());
            }
            let is_new_pair = seen_pairs.insert(pair_key);
            let entry = agg.entry((src_b, dst_b)).or_insert((0, 0));
            if is_new_pair {
                entry.0 += 1;
            }
            entry.1 = entry.1.saturating_add(1);
            Ok(())
        })?;

        Ok(finalize_grouped_relations(
            None,
            agg,
            group_by,
            filters.limit,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn relations_seeded(
        &self,
        symbol: &str,
        edge: EdgeType,
        direction: RelationDirection,
        from_type: Option<NodeType>,
        to_type: Option<NodeType>,
        depth: usize,
        filters: &QueryFilters,
    ) -> Result<RelationsResult> {
        let seed = self.resolve_symbol(symbol, filters)?;
        let depth = depth.max(1);
        let dep_scope_map: Option<FxHashMap<(Uuid, Uuid), u8>> =
            if edge == EdgeType::DependsOn && filters.dep_scope.is_some() {
                let mut m = FxHashMap::default();
                self.store.for_each_edge_with_pad(|from, to, et, pad| {
                    if et == EdgeType::DependsOn {
                        let bits = pad[4] & 0xF0;
                        if bits != 0 {
                            *m.entry((from, to)).or_insert(0) |= bits;
                        }
                    }
                    Ok(())
                })?;
                Some(m)
            } else {
                None
            };
        let dep_scope_ok =
            |src_id: Uuid, dst_id: Uuid, dst_node: &Node| -> (bool, Option<String>) {
                let bits = dep_scope_map
                    .as_ref()
                    .and_then(|m| m.get(&(src_id, dst_id)).copied())
                    .unwrap_or(0);
                if let Some(want) = filters.dep_scope
                    && edge == EdgeType::DependsOn
                {
                    let effective = if bits != 0 {
                        bits
                    } else {
                        dst_node
                            .get_property("scope")
                            .map(crate::columnar_snapshot::dep_scope_bits_from_str)
                            .unwrap_or(0)
                    };
                    if (effective & want.bit()) == 0 {
                        return (false, None);
                    }
                    return (
                        true,
                        crate::columnar_snapshot::dep_scope_str_from_bits(effective),
                    );
                }
                (
                    true,
                    if edge == EdgeType::DependsOn {
                        crate::columnar_snapshot::dep_scope_str_from_bits(bits)
                    } else {
                        None
                    },
                )
            };
        let mut agg: HashMap<(Uuid, Uuid, bool), EdgeRow> = HashMap::new();

        if let Some((col, csr)) = self
            .store
            .columnar()
            .and_then(|c| c.csr().map(|csr| (c, csr)))
        {
            let need_cold = Self::filters_need_cold_ext(filters);
            let load_at = |idx: usize| -> Result<Node> {
                if need_cold {
                    col.materialize_node_at(idx)
                } else {
                    let mut n = col.materialize_node_hot_at(idx)?;
                    if let Some(qn) = col.node_qualified_name_str(idx)? {
                        n.qualified_name = Some(SharedStr::from(qn.to_string()));
                    }
                    Ok(n)
                }
            };
            if let Some(seed_idx) = col.find_node_index(seed.id) {
                let walk_csr = |incoming: bool,
                                agg: &mut HashMap<(Uuid, Uuid, bool), EdgeRow>|
                 -> Result<()> {
                    let mut seen = HashSet::from([seed_idx as u32]);
                    let mut q = VecDeque::from([(seed_idx as u32, 0usize)]);
                    while let Some((u, d)) = q.pop_front() {
                        if d >= depth {
                            continue;
                        }
                        let nexts = if incoming {
                            csr.in_neighbors_of_type(u, edge)
                        } else {
                            csr.out_neighbors_of_type(u, edge)
                        };
                        for &v in nexts {
                            let hop = d + 1;
                            let (src_idx, dst_idx) = if incoming {
                                (v as usize, u as usize)
                            } else {
                                (u as usize, v as usize)
                            };
                            let src = load_at(src_idx)?;
                            let dst = load_at(dst_idx)?;
                            if let Some(ft) = from_type
                                && src.node_type != ft
                            {
                                continue;
                            }
                            if let Some(tt) = to_type
                                && dst.node_type != tt
                            {
                                continue;
                            }
                            if !Self::edge_scope_ok(
                                &src,
                                &dst,
                                filters.scope.as_deref(),
                                filters.scope_mode,
                            ) {
                                continue;
                            }
                            let (scope_ok, dep_scope) = dep_scope_ok(src.id, dst.id, &dst);
                            if !scope_ok {
                                continue;
                            }
                            let key = (src.id, dst.id, incoming);
                            agg.entry(key)
                                .and_modify(|row| {
                                    row.occurrences = row.occurrences.saturating_add(1);
                                    if let (Some(h), Some(prev)) = (Some(hop), row.hops)
                                        && h < prev
                                    {
                                        row.hops = Some(h);
                                    }
                                })
                                .or_insert(EdgeRow {
                                    source: Self::project(&src),
                                    edge: edge_type_cli(edge),
                                    direction: if incoming { "in" } else { "out" }.into(),
                                    target: Self::project(&dst),
                                    hops: Some(hop),
                                    occurrences: 1,
                                    dep_scope,
                                });
                            if seen.insert(v) && hop < depth {
                                q.push_back((v, hop));
                            }
                        }
                    }
                    Ok(())
                };
                match direction {
                    RelationDirection::Out => walk_csr(false, &mut agg)?,
                    RelationDirection::In => walk_csr(true, &mut agg)?,
                    RelationDirection::Both => {
                        walk_csr(false, &mut agg)?;
                        walk_csr(true, &mut agg)?;
                    }
                }
            }
        } else {
            let adj = self.build_typed_adjacency(edge)?;
            let walk =
                |incoming: bool, agg: &mut HashMap<(Uuid, Uuid, bool), EdgeRow>| -> Result<()> {
                    let mut seen = HashSet::from([seed.id]);
                    let mut q = VecDeque::from([(seed.id, 0usize)]);
                    while let Some((id, d)) = q.pop_front() {
                        if d >= depth {
                            continue;
                        }
                        let nexts = if incoming {
                            adj.incoming.get(&id)
                        } else {
                            adj.outgoing.get(&id)
                        };
                        let Some(nexts) = nexts else { continue };
                        for &nid in nexts {
                            let hop = d + 1;
                            let (src_id, dst_id) = if incoming { (nid, id) } else { (id, nid) };
                            let Some(src) = self.store.get_node(src_id)? else {
                                continue;
                            };
                            let Some(dst) = self.store.get_node(dst_id)? else {
                                continue;
                            };
                            if let Some(ft) = from_type
                                && src.node_type != ft
                            {
                                continue;
                            }
                            if let Some(tt) = to_type
                                && dst.node_type != tt
                            {
                                continue;
                            }
                            if !Self::edge_scope_ok(
                                &src,
                                &dst,
                                filters.scope.as_deref(),
                                filters.scope_mode,
                            ) {
                                continue;
                            }
                            let (scope_ok, dep_scope) = dep_scope_ok(src_id, dst_id, &dst);
                            if !scope_ok {
                                continue;
                            }
                            let key = (src_id, dst_id, incoming);
                            agg.entry(key)
                                .and_modify(|row| {
                                    row.occurrences = row.occurrences.saturating_add(1);
                                    // Keep the shortest hop when collapsing duplicates.
                                    if let (Some(h), Some(prev)) = (Some(hop), row.hops)
                                        && h < prev
                                    {
                                        row.hops = Some(h);
                                    }
                                })
                                .or_insert(EdgeRow {
                                    source: Self::project(&src),
                                    edge: edge_type_cli(edge),
                                    direction: if incoming { "in" } else { "out" }.into(),
                                    target: Self::project(&dst),
                                    hops: Some(hop),
                                    occurrences: 1,
                                    dep_scope,
                                });
                            if seen.insert(nid) && hop < depth {
                                q.push_back((nid, hop));
                            }
                        }
                    }
                    Ok(())
                };

            match direction {
                RelationDirection::Out => walk(false, &mut agg)?,
                RelationDirection::In => walk(true, &mut agg)?,
                RelationDirection::Both => {
                    walk(false, &mut agg)?;
                    walk(true, &mut agg)?;
                }
            }
        }

        let total = agg.len();
        let mut rows: Vec<EdgeRow> = agg.into_values().collect();
        if let Some(group_by) = filters.group_by {
            return Ok(build_grouped_relations_result(
                Some(Self::project(&seed)),
                rows,
                group_by,
                filters.limit,
            ));
        }
        let limit = filters.limit.unwrap_or(usize::MAX);
        rows.sort_by(|a, b| {
            (&a.source.name, &a.target.name, &a.source.id, &a.target.id).cmp(&(
                &b.source.name,
                &b.target.name,
                &b.source.id,
                &b.target.id,
            ))
        });
        rows.truncate(limit);

        Ok(RelationsResult {
            schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
            target: Some(Self::project(&seed)),
            returned: rows.len(),
            total,
            edges: rows,
            group_by: None,
            groups: None,
            cycles: None,
        })
    }

    /// Inventory with zero-count enums for type/edge.
    pub fn inventory(&self, by: InventoryBy, filters: &QueryFilters) -> Result<InventoryResult> {
        match by {
            InventoryBy::Type => {
                let mut map: HashMap<NodeType, usize> =
                    ALL_NODE_TYPES.iter().map(|t| (*t, 0usize)).collect();
                for n in self.collect_nodes_hot_scan(None, filters)? {
                    *map.entry(n.node_type).or_insert(0) += 1;
                }
                let mut counts: Vec<InventoryCount> = ALL_NODE_TYPES
                    .iter()
                    .map(|t| InventoryCount::simple(node_type_cli(*t), *map.get(t).unwrap_or(&0)))
                    .collect();
                // Include any unexpected types not in ALL_NODE_TYPES.
                for (t, c) in map {
                    if !ALL_NODE_TYPES.contains(&t) {
                        counts.push(InventoryCount::simple(node_type_cli(t), c));
                    }
                }
                Ok(InventoryResult {
                    schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
                    by: "type".into(),
                    counts,
                })
            }
            InventoryBy::Edge => {
                if filters.scope.is_none()
                    && let Some(csr) = self.store.columnar().and_then(|c| c.csr())
                {
                    let mut hist = [0usize; 256];
                    for &code in csr.edge_types() {
                        hist[code as usize] += 1;
                    }
                    let counts = ALL_EDGE_TYPES
                        .iter()
                        .map(|t| {
                            let c = hist[edge_type_to_u8(*t) as usize];
                            InventoryCount::with_occurrences(edge_type_cli(*t), c, c)
                        })
                        .collect();
                    return Ok(InventoryResult {
                        schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
                        by: "edge".into(),
                        counts,
                    });
                }
                // `count` = distinct (from,to) pairs; `occurrences` = raw stored edges.
                let mut distinct: HashMap<EdgeType, HashSet<(Uuid, Uuid)>> = ALL_EDGE_TYPES
                    .iter()
                    .map(|t| (*t, HashSet::new()))
                    .collect();
                let mut occurrences: HashMap<EdgeType, usize> =
                    ALL_EDGE_TYPES.iter().map(|t| (*t, 0usize)).collect();
                self.store.for_each_edge(|from, to, et| {
                    if et == EdgeType::Unknown {
                        return Ok(());
                    }
                    if filters.scope.is_some() {
                        let Some(src) = self.store.get_node(from)? else {
                            return Ok(());
                        };
                        let Some(dst) = self.store.get_node(to)? else {
                            return Ok(());
                        };
                        if !Self::edge_scope_ok(
                            &src,
                            &dst,
                            filters.scope.as_deref(),
                            filters.scope_mode,
                        ) {
                            return Ok(());
                        }
                    }
                    *occurrences.entry(et).or_insert(0) += 1;
                    distinct.entry(et).or_default().insert((from, to));
                    Ok(())
                })?;
                let counts = ALL_EDGE_TYPES
                    .iter()
                    .map(|t| {
                        let occ = *occurrences.get(t).unwrap_or(&0);
                        let dist = distinct.get(t).map(|s| s.len()).unwrap_or(0);
                        InventoryCount::with_occurrences(edge_type_cli(*t), dist, occ)
                    })
                    .collect();
                Ok(InventoryResult {
                    schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
                    by: "edge".into(),
                    counts,
                })
            }
            InventoryBy::Lang => {
                let mut map: HashMap<String, usize> = HashMap::new();
                // Prefer hot file-extension heuristic (0 cold_ext). Property
                // `language` is only consulted when class filters already force cold.
                for n in self.collect_nodes_hot_scan(None, filters)? {
                    let lang = n
                        .get_property("language")
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| {
                            let ext = n
                                .file_path
                                .as_deref()
                                .and_then(|p| p.rsplit('.').next())
                                .unwrap_or("");
                            lang_from_ext(ext)
                        });
                    *map.entry(lang).or_insert(0) += 1;
                }
                let mut counts: Vec<_> = map
                    .into_iter()
                    .map(|(key, count)| InventoryCount::simple(key, count))
                    .collect();
                counts.sort_by(|a, b| a.key.cmp(&b.key));
                Ok(InventoryResult {
                    schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
                    by: "lang".into(),
                    counts,
                })
            }
            InventoryBy::File => {
                let mut map: HashMap<String, usize> = HashMap::new();
                for n in self.collect_nodes_hot_scan(None, filters)? {
                    let key = n.file_path.as_deref().unwrap_or("<unknown>").to_string();
                    *map.entry(key).or_insert(0) += 1;
                }
                let mut counts: Vec<_> = map
                    .into_iter()
                    .map(|(key, count)| InventoryCount::simple(key, count))
                    .collect();
                counts.sort_by(|a, b| a.key.cmp(&b.key));
                Ok(InventoryResult {
                    schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
                    by: "file".into(),
                    counts,
                })
            }
            InventoryBy::Community => {
                // `community_id` lives in cold properties — full materialize required.
                let mut map: HashMap<String, usize> = HashMap::new();
                for id in self.store.all_node_ids() {
                    let Some(n) = self.store.get_node(id)? else {
                        continue;
                    };
                    if !self.node_passes(&n, filters) {
                        continue;
                    }
                    let key = n
                        .get_property("community_id")
                        .unwrap_or("<none>")
                        .to_string();
                    *map.entry(key).or_insert(0) += 1;
                }
                let mut counts: Vec<_> = map
                    .into_iter()
                    .map(|(key, count)| InventoryCount::simple(key, count))
                    .collect();
                counts.sort_by(|a, b| a.key.cmp(&b.key));
                Ok(InventoryResult {
                    schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
                    by: "community".into(),
                    counts,
                })
            }
            InventoryBy::ImportPrefix => {
                // Observed prefixes only (no zero-fill). Default depth = 2 segments.
                const DEPTH: usize = 2;
                let mut map: HashMap<String, usize> = HashMap::new();
                let can_zero_copy = !Self::filters_need_cold_ext(filters)
                    && filters.scope.is_none()
                    && filters.line.is_none()
                    && filters.file_glob.is_none()
                    && filters.lang.is_none();
                if let Some(col) = self.store.columnar().filter(|_| can_zero_copy) {
                    for idx in 0..col.node_count() {
                        if col.node_type_at(idx)? != NodeType::Import {
                            continue;
                        }
                        if let Some(fp) = col.node_file_path_str(idx)? {
                            let lower = fp.to_ascii_lowercase();
                            if lower.ends_with(".md")
                                || lower.ends_with(".markdown")
                                || lower.ends_with(".mdx")
                            {
                                continue;
                            }
                        }
                        let raw = match col.node_qualified_name_str(idx)? {
                            Some(q) if !q.is_empty() => q,
                            _ => col.node_name_str(idx)?,
                        };
                        let key = import_package_prefix(raw, DEPTH);
                        if key == "<unknown>"
                            || key.starts_with('/')
                            || key.chars().any(char::is_whitespace)
                        {
                            continue;
                        }
                        *map.entry(key).or_insert(0) += 1;
                    }
                } else {
                    for n in self.collect_nodes_hot_scan(Some(NodeType::Import), filters)? {
                        if let Some(fp) = n.file_path.as_deref() {
                            let lower = fp.to_ascii_lowercase();
                            if lower.ends_with(".md")
                                || lower.ends_with(".markdown")
                                || lower.ends_with(".mdx")
                            {
                                continue;
                            }
                        }
                        // Prefer qualified_name when present (Kotlin/Rust/Go/PHP short local name).
                        let raw = n
                            .qualified_name
                            .as_deref()
                            .filter(|q| !q.is_empty())
                            .unwrap_or(n.name.as_str());
                        let key = import_package_prefix(raw, DEPTH);
                        if key == "<unknown>"
                            || key.starts_with('/')
                            || key.chars().any(char::is_whitespace)
                        {
                            continue;
                        }
                        *map.entry(key).or_insert(0) += 1;
                    }
                }
                let mut counts: Vec<_> = map
                    .into_iter()
                    .map(|(key, count)| InventoryCount::simple(key, count))
                    .collect();
                counts.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
                Ok(InventoryResult {
                    schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
                    by: "import-prefix".into(),
                    counts,
                })
            }
            InventoryBy::Crate | InventoryBy::Dir => self.inventory_loc_rollup(by, filters),
        }
    }

    /// Hot-column per-crate or per-directory production vs test LOC rollup over `NodeType::File` nodes.
    fn inventory_loc_rollup(
        &self,
        by: InventoryBy,
        filters: &QueryFilters,
    ) -> Result<InventoryResult> {
        let mut file_rows: Vec<(String, usize)> = Vec::new();
        for n in self.collect_nodes_hot_scan(Some(NodeType::File), filters)? {
            let Some(fp) = n
                .file_path
                .as_deref()
                .filter(|s| !s.is_empty() && *s != "<external>")
            else {
                continue;
            };
            let loc = n.end_line.unwrap_or(0);
            file_rows.push((fp.to_string(), loc));
        }

        let common_root = infer_common_abs_prefix(file_rows.iter().map(|(p, _)| p.as_str()));
        // (files, total_loc, prod_loc, test_loc)
        let mut buckets: FxHashMap<String, (usize, usize, usize, usize)> = FxHashMap::default();
        for (raw_fp, loc) in file_rows {
            let rel = repo_relative_path(&raw_fp, common_root.as_deref());
            let key = match by {
                InventoryBy::Crate => crate_bucket_key(&rel),
                InventoryBy::Dir => dir_bucket_key(&rel),
                _ => unreachable!(),
            };
            let is_test = is_test_file_path(&rel);
            let entry = buckets.entry(key).or_insert((0, 0, 0, 0));
            entry.0 += 1;
            entry.1 += loc;
            if is_test {
                entry.3 += loc;
            } else {
                entry.2 += loc;
            }
        }

        let mut counts: Vec<InventoryCount> = buckets
            .into_iter()
            .map(|(key, (files, loc, prod_loc, test_loc))| InventoryCount {
                key,
                count: files,
                occurrences: None,
                files: Some(files),
                loc: Some(loc),
                prod_loc: Some(prod_loc),
                test_loc: Some(test_loc),
            })
            .collect();
        counts.sort_by(|a, b| {
            b.loc
                .unwrap_or(0)
                .cmp(&a.loc.unwrap_or(0))
                .then_with(|| a.key.cmp(&b.key))
        });

        Ok(InventoryResult {
            schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
            by: match by {
                InventoryBy::Crate => "crate".into(),
                InventoryBy::Dir => "dir".into(),
                _ => unreachable!(),
            },
            counts,
        })
    }

    fn build_typed_adjacency(&self, edge: EdgeType) -> Result<TypedAdj> {
        let mut outgoing: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        let mut incoming: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        self.store.for_each_edge(|from, to, et| {
            if et != edge {
                return Ok(());
            }
            outgoing.entry(from).or_default().push(to);
            incoming.entry(to).or_default().push(from);
            Ok(())
        })?;
        Ok(TypedAdj { outgoing, incoming })
    }
}

struct TypedAdj {
    outgoing: HashMap<Uuid, Vec<Uuid>>,
    incoming: HashMap<Uuid, Vec<Uuid>>,
}

/// Relation walk direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationDirection {
    /// Follow edge as stored (from → to)
    Out,
    /// Reverse (to → from)
    In,
    /// Both
    Both,
}

impl RelationDirection {
    /// Parse CLI token.
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "out" | "outgoing" => Ok(Self::Out),
            "in" | "incoming" => Ok(Self::In),
            "both" => Ok(Self::Both),
            other => Err(Error::InvalidQuery(format!(
                "unknown direction '{other}' (expected in|out|both)"
            ))),
        }
    }
}

/// Inventory dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InventoryBy {
    /// Node types
    Type,
    /// Edge types
    Edge,
    /// Language
    Lang,
    /// File path
    File,
    /// Community id property
    Community,
    /// Import package prefix (first N dotted segments; observed only)
    ImportPrefix,
    /// Workspace crate / package production vs test LOC rollup
    Crate,
    /// Repo-relative directory production vs test LOC rollup
    Dir,
}

impl InventoryBy {
    /// Parse CLI token.
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "type" => Ok(Self::Type),
            "edge" => Ok(Self::Edge),
            "lang" | "language" => Ok(Self::Lang),
            "file" => Ok(Self::File),
            "community" => Ok(Self::Community),
            "import-prefix" | "importprefix" | "import_prefix" => Ok(Self::ImportPrefix),
            "crate" | "crates" | "package" | "packages" => Ok(Self::Crate),
            "dir" | "dirs" | "directory" => Ok(Self::Dir),
            other => Err(Error::InvalidQuery(format!(
                "unknown inventory --by '{other}' (expected type|edge|lang|file|community|import-prefix|crate|dir)"
            ))),
        }
    }
}

/// Parse CLI node type string.
pub fn parse_node_type(s: &str) -> Result<NodeType> {
    let key = s.to_ascii_lowercase().replace(['-', '_'], "");
    for t in ALL_NODE_TYPES {
        if node_type_cli(*t).replace('_', "") == key {
            return Ok(*t);
        }
    }
    // Common aliases
    match key.as_str() {
        "config" => Ok(NodeType::ConfigKey),
        "fn" | "method" => Ok(NodeType::Function),
        "trait" => Ok(NodeType::Interface),
        _ => Err(Error::InvalidQuery(format!(
            "unknown node type '{s}' (e.g. function, class, import, annotation)"
        ))),
    }
}

/// Parse CLI edge type string.
pub fn parse_edge_type(s: &str) -> Result<EdgeType> {
    let key = s.to_ascii_lowercase().replace(['-', '_'], "");
    if matches!(key.as_str(), "cochange" | "cochangeswith" | "cochanges") {
        return Ok(EdgeType::CoChangesWith);
    }
    for t in ALL_EDGE_TYPES {
        if edge_type_cli(*t).replace('_', "") == key {
            return Ok(*t);
        }
    }
    Err(Error::InvalidQuery(format!(
        "unknown edge type '{s}' (e.g. calls, uses, extends, implements, annotatedwith)"
    )))
}

fn node_type_cli(t: NodeType) -> String {
    format!("{t:?}").to_ascii_lowercase()
}

fn edge_type_cli(t: EdgeType) -> String {
    format!("{t:?}").to_ascii_lowercase()
}

fn is_glob_pattern(s: &str) -> bool {
    s.contains('*') || s.contains('?')
}

/// Normalize scope keys so `/`, `\`, and `.` compare equivalently (PHP vs POSIX).
pub fn normalize_scope_key(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\\' | '/' | '.' => '/',
            other => other,
        })
        .collect()
}

/// Normalize a user-supplied scope prefix (strip leading `./` and trailing `/`).
fn normalize_scope_want(scope_prefix: &str) -> String {
    let trimmed = scope_prefix.trim();
    let trimmed = trimmed.strip_prefix("./").unwrap_or(trimmed);
    let norm = normalize_scope_key(trimmed);
    norm.trim_end_matches('/').to_string()
}

/// Shared hot-column scope predicate: matches when either `qualified_name` starts with `want`
/// or `file_path` contains `want` as a normalized path segment.
fn scope_matches_hot(qn: Option<&str>, file_path: Option<&str>, want: &str) -> bool {
    if want.is_empty() {
        return true;
    }
    if let Some(qn) = qn.filter(|s| !s.is_empty()) {
        let hay = normalize_scope_key(qn);
        if hay.starts_with(want) {
            return true;
        }
    }
    let Some(path) = file_path.filter(|s| !s.is_empty()) else {
        return false;
    };
    let hay = normalize_scope_key(path);
    path_contains_scope_segment(&hay, want)
}

/// True when node's FQN or file_path matches the scope prefix.
fn node_in_scope(node: &Node, scope_prefix: &str) -> bool {
    let want = normalize_scope_want(scope_prefix);
    scope_matches_hot(
        node.qualified_name.as_deref(),
        node.file_path.as_deref(),
        &want,
    )
}

/// Match `file_path` against `--file` glob, repo-relative segment suffix/glob, or basename glob.
fn file_path_matches_glob(path: &str, raw: &str) -> bool {
    let pat = normalize_file_glob(raw);
    if glob_match(&pat, path) {
        return true;
    }
    let norm_raw_owned: std::borrow::Cow<'_, str> = if raw.contains('\\') {
        std::borrow::Cow::Owned(raw.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(raw)
    };
    let norm_raw = norm_raw_owned.trim_start_matches("./");
    if norm_raw.contains('/') {
        let norm_path: std::borrow::Cow<'_, str> = if path.contains('\\') {
            std::borrow::Cow::Owned(path.replace('\\', "/"))
        } else {
            std::borrow::Cow::Borrowed(path)
        };
        if !is_glob_pattern(norm_raw) {
            if norm_path.as_ref() == norm_raw
                || norm_path
                    .strip_suffix(norm_raw)
                    .is_some_and(|prefix| prefix.ends_with('/'))
            {
                return true;
            }
        } else {
            // Repo-relative glob containing `/` (e.g. `crates/rgctl-lang-*`, `src/*.rs`)
            // matches stored absolute paths on a `/` segment boundary (`*/<pattern>`).
            let is_abs =
                norm_raw.starts_with('/') || norm_raw.as_bytes().get(1).is_some_and(|b| *b == b':');
            if !is_abs && !norm_raw.starts_with('*') {
                let anchored = format!("*/{norm_raw}");
                if glob_match(&anchored, norm_path.as_ref()) {
                    return true;
                }
            }
        }
    }
    if !raw.contains('/') && !raw.contains('\\') {
        let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
        return glob_match(&pat, base) || glob_match(raw, base);
    }
    false
}

/// Match an `Import` node's hot-column `name` / `qualified_name` against a query pattern.
fn import_target_matches(name: &str, qn: Option<&str>, pat: &str, exact: bool) -> bool {
    if exact {
        return name == pat || qn.is_some_and(|q| q == pat);
    }
    if is_glob_pattern(pat) {
        return glob_match(pat, name) || qn.is_some_and(|q| glob_match(pat, q));
    }
    if name == pat || qn.is_some_and(|q| q == pat) {
        return true;
    }
    if let Some(q) = qn
        && matches_import_namespace_prefix(q, pat)
    {
        return true;
    }
    matches_import_namespace_prefix(name, pat)
}

fn matches_import_namespace_prefix(raw: &str, pat: &str) -> bool {
    if pat.is_empty() {
        return false;
    }
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("global ") {
        s = rest.trim();
    }
    for kw in [
        "import static ",
        "import ",
        "use ",
        "using ",
        "from ",
        "require_relative ",
        "require ",
        "#include ",
    ] {
        if let Some(rest) = s.strip_prefix(kw) {
            s = rest.trim();
            break;
        }
    }
    s = s.trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>' | ';'));
    if s == pat {
        return true;
    }
    if let Some(rest) = s.strip_prefix(pat)
        && (rest.starts_with("::")
            || rest.starts_with('.')
            || rest.starts_with('/')
            || rest.starts_with('\\')
            || rest.starts_with(':')
            || rest.starts_with(' '))
    {
        return true;
    }
    false
}

/// Match `want` as a path segment / prefix inside a normalized file path.
fn path_contains_scope_segment(hay: &str, want: &str) -> bool {
    if hay == want || hay.starts_with(&format!("{want}/")) || hay.ends_with(&format!("/{want}")) {
        return true;
    }
    hay.contains(&format!("/{want}/"))
}

/// If `--file` has no directory separator and no leading `*`, treat as basename glob.
pub fn normalize_file_glob(raw: &str) -> String {
    if raw.is_empty() {
        return raw.to_string();
    }
    if raw.contains('/') || raw.contains('\\') || raw.starts_with('*') {
        return raw.to_string();
    }
    format!("*{raw}")
}

/// Glob match with `*` and `?` (not full regex).
pub fn glob_match(pattern: &str, value: &str) -> bool {
    glob_match_rec(pattern.as_bytes(), value.as_bytes())
}

fn glob_match_rec(pat: &[u8], val: &[u8]) -> bool {
    let mut pi = 0usize;
    let mut vi = 0usize;
    let mut star_p = None;
    let mut star_v = 0usize;
    while vi < val.len() {
        if pi < pat.len() && (pat[pi] == b'?' || pat[pi] == val[vi]) {
            pi += 1;
            vi += 1;
        } else if pi < pat.len() && pat[pi] == b'*' {
            star_p = Some(pi);
            star_v = vi;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_v += 1;
            vi = star_v;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

fn lang_from_ext(ext: &str) -> String {
    match ext.to_ascii_lowercase().as_str() {
        "rs" => "rust".into(),
        "java" => "java".into(),
        "c" | "h" => "c".into(),
        "cc" | "cpp" | "cxx" | "hpp" => "cpp".into(),
        "py" => "python".into(),
        "go" => "go".into(),
        "js" | "mjs" | "cjs" => "javascript".into(),
        "ts" | "tsx" => "typescript".into(),
        "cs" => "csharp".into(),
        "rb" => "ruby".into(),
        "php" => "php".into(),
        "kt" | "kts" => "kotlin".into(),
        "groovy" => "groovy".into(),
        "pp" => "puppet".into(),
        "erb" => "erb".into(),
        other => other.into(),
    }
}

/// Container types whose member functions are aggregated for `callers` / blast-radius.
pub fn is_aggregate_container_type(nt: NodeType) -> bool {
    matches!(
        nt,
        NodeType::Class
            | NodeType::Interface
            | NodeType::Struct
            | NodeType::Enum
            | NodeType::Module
    )
}

/// True when `n` is a constructor `Function` sharing its enclosing type's simple name
/// (`.<init>` / `::<init>` / `\<init>`, `is_constructor == "true"`, or C++/C# `Owner::Owner` / `Owner.Owner`).
pub fn is_same_name_constructor_node(n: &Node) -> bool {
    if n.node_type != NodeType::Function {
        return false;
    }
    if n.get_property("is_constructor") == Some("true")
        || matches!(
            n.get_property("kind"),
            Some("constructor" | "constructor_declaration")
        )
    {
        return true;
    }
    let Some(qn) = n.qualified_name.as_deref() else {
        return false;
    };
    let base_qn = qn.split('(').next().unwrap_or(qn);
    if base_qn.ends_with(".<init>")
        || base_qn.ends_with("::<init>")
        || base_qn.ends_with("\\<init>")
    {
        return true;
    }
    let name = n.name.as_str();
    if name.is_empty() {
        return false;
    }
    let owner = base_qn
        .strip_suffix(&format!("::{name}"))
        .or_else(|| base_qn.strip_suffix(&format!(".{name}")))
        .or_else(|| base_qn.strip_suffix(&format!("\\{name}")));
    owner.is_some_and(|prefix| {
        prefix
            .rsplit(['.', ':', '\\'])
            .find(|seg| !seg.is_empty())
            .is_some_and(|enclosing| enclosing == name)
    })
}

/// Qualified-name prefixes for member matching across `.`, `::`, and `\`.
fn member_qn_prefixes(qn: &str) -> [String; 3] {
    [format!("{qn}."), format!("{qn}::"), format!("{qn}\\")]
}

/// Last simple segment of an annotation/attribute name (`.` / `:` / `\` separators).
fn annotation_simple_tail(name: &str) -> &str {
    name.rsplit(['.', ':', '\\'])
        .find(|p| !p.is_empty())
        .unwrap_or(name)
}

/// Strip `@` / `#[...]` / `[...]` / `@file:` wrappers and any trailing `(...)` args.
pub fn normalize_annotation_name(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("#[") {
        s = rest.trim_end_matches(']');
    } else if let Some(rest) = s.strip_prefix('[') {
        s = rest.trim_end_matches(']');
    } else if let Some(rest) = s.strip_prefix("@file:") {
        s = rest;
    } else if let Some(rest) = s.strip_prefix('@') {
        s = rest;
    }
    s = s.trim();
    if let Some(idx) = s.find('(') {
        s = s[..idx].trim();
    }
    s.to_string()
}

/// Parse `--annotation @A,@B` into normalized names (empty tokens dropped).
pub fn parse_annotation_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(normalize_annotation_name)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Find the byte index of the first single `:` (not part of `::`).
fn find_single_colon(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b':' {
            let prev_colon = i > 0 && bytes[i - 1] == b':';
            let next_colon = i + 1 < bytes.len() && bytes[i + 1] == b':';
            if !prev_colon && !next_colon {
                return Some(i);
            }
        }
    }
    None
}

/// True when an Annotation node matches a normalized want (simple name or FQN).
fn annotation_name_matches(node: &Node, want: &str) -> bool {
    if want.is_empty() {
        return false;
    }
    let want_tail = annotation_simple_tail(want);
    let want_is_qualified = want != want_tail;
    if !want_is_qualified {
        if node.name == want || annotation_simple_tail(node.name.as_str()) == want {
            return true;
        }
        if let Some(qn) = node.qualified_name.as_deref()
            && (qn == want || annotation_simple_tail(qn) == want)
        {
            return true;
        }
        return false;
    }
    // `want` is qualified (e.g. `javax.ws.rs.Path`, `tokio::main`, `App\Attr\Route`).
    if node.name == want {
        return true;
    }
    if let Some(qn) = node.qualified_name.as_deref()
        && !qn.is_empty()
    {
        if qn == want {
            return true;
        }
        // If `qn` is itself qualified and does not equal `want`, do NOT match by tail
        // (prevents `javax.ws.rs.Path` from matching `jakarta.ws.rs.Path`).
        if qn != annotation_simple_tail(qn) {
            return false;
        }
    }
    // Node has no conflicting qualified FQN recorded; allow matching an unqualified node name by tail.
    node.name == want_tail
}

/// Derive import package/module prefix across Tier-1 languages.
///
/// Supports `.` (JVM/Python/C#), `::` (Rust/C++), `/` (Go/JS/TS/Ruby/C), and `\` (PHP).
/// Filters relative paths (`./`, `../`, bare `self`/`super`).
pub fn import_package_prefix(import_name: &str, depth: usize) -> String {
    let mut s = import_name.trim();
    if let Some(rest) = s.strip_prefix("global ") {
        s = rest.trim();
    }

    if let Some(rest) = s.strip_prefix("from ") {
        // Python: `from a.b.c import d`
        if let Some(idx) = rest.find(" import ") {
            s = rest[..idx].trim();
        } else {
            s = rest.trim();
        }
    } else if let Some(idx) = s.find(" from ") {
        // ECMAScript: `import { x } from '@scope/pkg/sub'`
        s = s[idx + " from ".len()..].trim();
    } else {
        for kw in [
            "import ",
            "use ",
            "using ",
            "require_relative ",
            "require ",
            "#include ",
        ] {
            if let Some(rest) = s.strip_prefix(kw) {
                s = rest.trim();
                break;
            }
        }
        if let Some(rest) = s.strip_prefix("static ") {
            s = rest.trim();
        }
        // C# alias directive: `using Alias = Microsoft.AspNetCore.Mvc;`
        if let Some((_, rhs)) = s.split_once('=') {
            s = rhs.trim();
        }
    }

    s = s.trim_end_matches(';').trim();
    if s == "<unknown>" || s.is_empty() {
        return "<unknown>".into();
    }
    s = s.trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>'));
    if let Some(rest) = s.strip_prefix("package:") {
        s = rest.trim();
    }
    // Strip single-colon `:<binding>` suffix used by Python (`fastapi.routing:APIRouter`)
    // and ECMAScript (`@nestjs/common:Controller`, `path:* as path`) Import symbols.
    if let Some(colon_idx) = find_single_colon(s) {
        s = s[..colon_idx].trim();
    }
    if let Some(rest) = s.strip_suffix(".*") {
        s = rest.trim();
    }
    if let Some(rest) = s.strip_suffix("::*") {
        s = rest.trim();
    }
    // Drop ECMAScript / Rust brace-import leftovers: `{ Foo }` / `std::{io, fs}`
    if s.contains('{') {
        if let Some(before) = s.split('{').next() {
            let before = before.trim().trim_end_matches("::").trim();
            if !before.is_empty() {
                s = before;
            }
        }
    }

    if s.starts_with("./")
        || s.starts_with("../")
        || s == "."
        || s == ".."
        || s.starts_with('.')
        || s == "self"
        || s == "super"
        || s.starts_with("self::")
        || s.starts_with("super::")
    {
        return "<unknown>".into();
    }

    let (sep, parts): (&str, Vec<&str>) = if s.contains("::") {
        ("::", s.split("::").filter(|p| !p.is_empty()).collect())
    } else if s.contains('\\') {
        ("\\", s.split('\\').filter(|p| !p.is_empty()).collect())
    } else if s.contains('/') {
        ("/", s.split('/').filter(|p| !p.is_empty()).collect())
    } else {
        (".", s.split('.').filter(|p| !p.is_empty()).collect())
    };

    if parts.is_empty() {
        return "<unknown>".into();
    }
    let take = depth.max(1).min(parts.len());
    parts[..take].join(sep)
}

/// Aggregate symbol-level relation rows into bucket-to-bucket counts and bidirectional cycle pairs.
fn build_grouped_relations_result(
    target: Option<EntityRow>,
    edges: Vec<EdgeRow>,
    group_by: RelationGroupBy,
    limit: Option<usize>,
) -> RelationsResult {
    let common_root = infer_common_abs_prefix(
        edges
            .iter()
            .flat_map(|e| [e.source.file.as_deref(), e.target.file.as_deref()])
            .flatten(),
    );
    let mut agg: FxHashMap<(String, String), (usize, usize)> = FxHashMap::default();
    for edge in &edges {
        let Some(src_b) = file_group_bucket(
            edge.source.file.as_deref(),
            group_by,
            common_root.as_deref(),
        ) else {
            continue;
        };
        let Some(dst_b) = file_group_bucket(
            edge.target.file.as_deref(),
            group_by,
            common_root.as_deref(),
        ) else {
            continue;
        };
        if src_b == dst_b {
            continue;
        }
        let entry = agg.entry((src_b, dst_b)).or_insert((0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(edge.occurrences);
    }

    finalize_grouped_relations(target, agg, group_by, limit)
}

fn finalize_grouped_relations(
    target: Option<EntityRow>,
    agg: FxHashMap<(String, String), (usize, usize)>,
    group_by: RelationGroupBy,
    limit: Option<usize>,
) -> RelationsResult {
    // Borrowed lookup map avoids cloning `(dst, src)` strings during bidirectional cycle detection.
    let counts_by_ref: FxHashMap<(&str, &str), usize> = agg
        .iter()
        .map(|((s, d), &(count, _))| ((s.as_str(), d.as_str()), count))
        .collect();
    let mut cycles: Vec<GroupedCyclePair> = Vec::new();
    for (&(src, dst), &a_to_b) in &counts_by_ref {
        if src < dst
            && let Some(&b_to_a) = counts_by_ref.get(&(dst, src))
        {
            cycles.push(GroupedCyclePair {
                a: src.to_string(),
                b: dst.to_string(),
                a_to_b,
                b_to_a,
            });
        }
    }
    drop(counts_by_ref);
    cycles.sort_by(|x, y| {
        x.a_to_b
            .min(x.b_to_a)
            .cmp(&y.a_to_b.min(y.b_to_a))
            .then_with(|| (&x.a, &x.b).cmp(&(&y.a, &y.b)))
    });

    let mut groups: Vec<GroupedRelationRow> = agg
        .into_iter()
        .map(
            |((source, target), (count, occurrences))| GroupedRelationRow {
                source,
                target,
                count,
                occurrences,
            },
        )
        .collect();
    groups.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| (&a.source, &a.target).cmp(&(&b.source, &b.target)))
    });

    let total = groups.len();
    if let Some(lim) = limit
        && groups.len() > lim
    {
        groups.truncate(lim);
    }

    RelationsResult {
        schema_version: STRUCTURED_QUERY_SCHEMA_VERSION,
        target,
        edges: Vec::new(),
        returned: groups.len(),
        total,
        group_by: Some(group_by.as_str().to_string()),
        groups: Some(groups),
        cycles: Some(cycles),
    }
}

fn file_group_bucket(
    file: Option<&str>,
    group_by: RelationGroupBy,
    common_root: Option<&str>,
) -> Option<String> {
    let raw_fp = file.filter(|s| !s.is_empty() && *s != "<external>")?;
    let rel = repo_relative_path(raw_fp, common_root);
    match group_by {
        RelationGroupBy::File => Some(rel),
        RelationGroupBy::Dir => Some(dir_bucket_key(&rel)),
        RelationGroupBy::Module => Some(module_bucket_key(&rel)),
    }
}

/// O(1)-memory incremental common absolute directory prefix calculator.
#[derive(Default)]
struct CommonAbsPrefix {
    prefix: Option<String>,
}

impl CommonAbsPrefix {
    fn observe(&mut self, raw: &str) {
        let norm: Cow<'_, str> = if raw.contains('\\') {
            Cow::Owned(raw.replace('\\', "/"))
        } else {
            Cow::Borrowed(raw)
        };
        if !norm.starts_with('/') {
            return;
        }
        let dir = norm.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        match &mut self.prefix {
            None => self.prefix = Some(dir.to_string()),
            Some(cur) => {
                if cur.is_empty() {
                    return;
                }
                let max_len = cur.len().min(dir.len());
                let cur_b = cur.as_bytes();
                let dir_b = dir.as_bytes();
                let mut lcp = 0;
                while lcp < max_len && cur_b[lcp] == dir_b[lcp] {
                    lcp += 1;
                }
                // Snap down to a `/` segment boundary unless one directory is an exact segment prefix of the other.
                let exact_boundary = (lcp == cur_b.len() || cur_b[lcp] == b'/')
                    && (lcp == dir_b.len() || dir_b[lcp] == b'/');
                if !exact_boundary {
                    while lcp > 0 && cur_b[lcp - 1] != b'/' {
                        lcp -= 1;
                    }
                    lcp = lcp.saturating_sub(1);
                }
                cur.truncate(lcp);
            }
        }
    }

    fn finish(self) -> Option<String> {
        let p = self.prefix?;
        let trimmed = p.trim_matches('/');
        if trimmed.is_empty() {
            None
        } else {
            Some(format!("/{trimmed}/"))
        }
    }
}

fn infer_common_abs_prefix<'a>(paths: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut acc = CommonAbsPrefix::default();
    for raw in paths {
        acc.observe(raw);
    }
    acc.finish()
}

fn repo_relative_path(raw: &str, common_root: Option<&str>) -> String {
    let norm: Cow<'_, str> = if raw.contains('\\') {
        Cow::Owned(raw.replace('\\', "/"))
    } else {
        Cow::Borrowed(raw)
    };
    let norm = norm.trim_start_matches("./");
    if !norm.starts_with('/') {
        return norm.to_string();
    }
    if let Some(root) = common_root {
        // When `common_root` itself descended into a single workspace container or
        // source directory (e.g., `/repo/crates/foo/src/`), keep from the anchor
        // onward so single-crate repos still retain their `crates/<name>/` or `src/`
        // prefix. Otherwise strip `common_root` directly so nested fixture directories
        // like `rgctl-tests/ecommerce-c/src/services/foo.c` are never truncated at an
        // inner `/services/` segment.
        for anchor in [
            "/crates/",
            "/packages/",
            "/services/",
            "/libs/",
            "/apps/",
            "/src/",
            "/tests/",
            "/benches/",
            "/examples/",
        ] {
            if let Some(idx) = root.find(anchor) {
                let effective_root = &root[..idx + 1];
                if let Some(stripped) = norm.strip_prefix(effective_root)
                    && !stripped.is_empty()
                {
                    return stripped.to_string();
                }
            }
        }
        if let Some(stripped) = norm.strip_prefix(root)
            && !stripped.is_empty()
        {
            return stripped.to_string();
        }
    }
    for anchor in ["/crates/", "/packages/", "/services/", "/libs/", "/apps/"] {
        if let Some(idx) = norm.find(anchor) {
            return norm[idx + 1..].to_string();
        }
    }
    for anchor in ["/src/", "/tests/", "/benches/", "/examples/"] {
        if let Some(idx) = norm.find(anchor) {
            return norm[idx + 1..].to_string();
        }
    }
    norm.trim_start_matches('/').to_string()
}

fn module_bucket_key(rel: &str) -> String {
    let without_ext = match rel.rsplit_once('.') {
        Some((stem, ext)) if !ext.contains('/') => stem,
        _ => rel,
    };
    for suffix in ["/mod", "/lib", "/index", "/__init__"] {
        if let Some(parent) = without_ext.strip_suffix(suffix)
            && !parent.is_empty()
        {
            return parent.to_string();
        }
    }
    without_ext.to_string()
}

fn dir_bucket_key(rel: &str) -> String {
    match rel.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => dir.to_string(),
        _ => ".".to_string(),
    }
}

fn crate_bucket_key(rel: &str) -> String {
    for prefix in ["crates/", "packages/", "services/", "libs/", "apps/"] {
        if let Some(rest) = rel.strip_prefix(prefix)
            && let Some((name, _subpath)) = rest.split_once('/')
            && !name.is_empty()
        {
            return name.to_string();
        }
    }
    if let Some((top, rest)) = rel.split_once('/')
        && (rest.starts_with("src/") || rest == "Cargo.toml" || rest == "package.json")
    {
        return top.to_string();
    }
    "<root>".to_string()
}

/// Language-agnostic heuristic classifying whether a repo-relative file path is test/bench code.
pub fn is_test_file_path(rel_path: &str) -> bool {
    let norm: Cow<'_, str> = if rel_path.contains('\\') {
        Cow::Owned(rel_path.replace('\\', "/"))
    } else {
        Cow::Borrowed(rel_path)
    };
    let mut parts = norm.split('/').filter(|s| !s.is_empty());
    let Some(mut prev) = parts.next() else {
        return false;
    };
    for next in parts {
        if prev.eq_ignore_ascii_case("tests")
            || prev.eq_ignore_ascii_case("test")
            || prev.eq_ignore_ascii_case("__tests__")
            || prev.eq_ignore_ascii_case("spec")
            || prev.eq_ignore_ascii_case("specs")
            || prev.eq_ignore_ascii_case("benches")
            || prev.eq_ignore_ascii_case("bench")
            || prev.eq_ignore_ascii_case("testdata")
            || prev.eq_ignore_ascii_case("fixtures")
        {
            return true;
        }
        prev = next;
    }
    let file = prev;
    let lower = file.to_ascii_lowercase();
    if lower.starts_with("test_")
        || lower.ends_with("_tests.rs")
        || lower.ends_with("_test.rs")
        || lower.ends_with("_test.go")
        || lower.ends_with("_test.py")
        || lower.ends_with("_spec.rb")
        || lower.ends_with("_test.rb")
        || lower.contains(".test.")
        || lower.contains(".spec.")
    {
        return true;
    }
    file.ends_with("Test.java")
        || file.ends_with("Tests.java")
        || file.ends_with("IT.java")
        || file.ends_with("Test.cs")
        || file.ends_with("Tests.cs")
        || file.ends_with("Test.kt")
        || file.ends_with("Tests.kt")
        || file.ends_with("Test.php")
}

#[cfg(test)]
#[path = "tests/structured_query_tests.rs"]
mod tests;
