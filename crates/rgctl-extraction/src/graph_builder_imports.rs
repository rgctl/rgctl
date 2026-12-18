//! Indexed import resolution shared by serial and parallel graph construction.
use super::*;
use rgctl_plugin_api::{DeferredBinding, ImportBinding};

#[derive(Default)]
pub(super) struct GoFileImports {
    names: FxHashMap<Box<str>, Option<u32>>,
    unknown_defaults: bool,
    has_dot_imports: bool,
}

#[derive(Clone)]
pub(super) struct RegisteredImport {
    pub(super) default_go_name: bool,
    id: Uuid,
    fact: ImportBinding,
    language: Option<Box<str>>,
}

#[derive(Clone, PartialEq, Eq)]
struct RustModuleOwner {
    file: u32,
    namespace: Box<str>,
    inline_depth: u16,
}

struct RustModuleDeclaration {
    file: u32,
    qualified: Box<str>,
    target: rgctl_plugin_api::ModuleTarget,
}

#[derive(Default)]
pub(super) struct RustModuleIndex {
    declarations: Vec<RustModuleDeclaration>,
    parents: FxHashMap<u32, SmallVec<[RustModuleOwner; 2]>>,
    children: FxHashMap<u32, FxHashMap<Box<str>, SmallVec<[u32; 2]>>>,
    enum_variants: FxHashMap<Uuid, FxHashSet<Box<str>>>,
    members: FxHashMap<u32, FxHashMap<Box<str>, SmallVec<[Uuid; 1]>>>,
    /// Workspace crate identifier (e.g. `rgctl_service`) → crate root file id (`lib.rs` preferred over `main.rs`).
    crate_roots: FxHashMap<Box<str>, SmallVec<[u32; 1]>>,
    /// Normalized `<crate>/src` directory key → crate root file id (for `crate::...` re-export resolution).
    crate_src_dirs: FxHashMap<Box<str>, u32>,
    /// Optional Cargo `[package] name` keyed by normalized manifest directory.
    cargo_package_names: FxHashMap<Box<str>, Box<str>>,
}

#[derive(Clone, Copy)]
struct ImportTargetQuery<'a> {
    language: Option<&'a str>,
    callable: bool,
    proof: Option<&'a Relation>,
    bare: bool,
    source: &'a str,
    arity: Option<u16>,
}

impl GraphBuilder {
    pub(super) fn index_import_file(&mut self, path: &str) {
        let file = self.intern_file(path);
        let normalized = normalize_file_key(path);
        self.import_paths
            .entry(normalized.clone())
            .or_default()
            .push(file);
        if let Some(parent) = Path::new(&normalized).parent() {
            self.import_paths
                .entry(format!("{}/", parent.display()))
                .or_default()
                .push(file);
        }
    }

    pub(super) fn index_source_import_binding(&mut self, symbol: &Symbol, id: Uuid) {
        if symbol.language_str() == Some("cpp")
            && symbol.symbol_type == SymbolType::Import
            && let Some(include) = symbol
                .name
                .trim()
                .strip_prefix('#')
                .and_then(|text| text.trim_start().strip_prefix("include"))
        {
            let include = include.trim();
            // Only quoted includes prove a current-directory search. Angle
            // includes require compiler include-path configuration.
            let literal = include
                .strip_prefix('"')
                .and_then(|text| text.split_once('"').map(|(path, _)| path));
            if let Some(path) = literal {
                let file = self.intern_file(&symbol.location.file);
                self.cpp_include_paths
                    .entry(file)
                    .or_default()
                    .insert(path.to_owned());
            }
        }

        if let Some(binding) = &symbol.import_binding
            && let Some(start) = symbol.start_byte
        {
            self.import_binding_nodes.insert(id);
            let file = self.intern_file(&symbol.location.file);
            self.source_imports.entry(file).or_default().insert(
                start,
                RegisteredImport {
                    default_go_name: symbol.language_str() == Some("go") && !binding.aliased,
                    id,
                    fact: binding.as_ref().clone(),
                    language: symbol.language_str().map(Into::into),
                },
            );
            if binding.exported {
                let exports = self
                    .export_imports
                    .entry(file)
                    .or_default()
                    .entry(binding.local.clone())
                    .or_default();
                if !exports.contains(&start) {
                    exports.push(start);
                }
            } else if matches!(symbol.language_str(), Some("javascript" | "typescript")) {
                self.ecmascript_local_imports
                    .entry(file)
                    .or_default()
                    .entry(binding.local.clone())
                    .or_default()
                    .push(start);
            }
        }
    }

    pub(super) fn index_native_import_facts(&mut self, symbol: &Symbol, node: SymbolNodeParts<'_>) {
        let file = self.intern_file(&symbol.location.file);
        self.index_source_import_binding(symbol, node.id);
        if symbol.symbol_type == SymbolType::Module
            && symbol
                .qualified_name
                .as_deref()
                .is_some_and(|qn| qn.starts_with("pkg:cargo:"))
        {
            self.register_rust_cargo_package(&symbol.location.file, &symbol.name);
        }
        if symbol.language_str() == Some("rust") {
            if let Some(target) = &symbol.module_target {
                self.rust_modules.declarations.push(RustModuleDeclaration {
                    file,
                    qualified: symbol
                        .qualified_name
                        .as_deref()
                        .unwrap_or(&symbol.name)
                        .into(),
                    target: target.as_ref().clone(),
                });
            }
            if node.node_type == NodeType::Enum {
                self.rust_modules.enum_variants.insert(
                    node.id,
                    symbol
                        .fields
                        .iter()
                        .map(|field| field.name.as_str().into())
                        .collect(),
                );
            }
        }
        if symbol.language_str() == Some("cpp")
            && node.node_type == NodeType::Function
            && node.visibility == rgctl_plugin_api::SymbolVisibility::Private
        {
            self.import_private_cpp_ids.insert(node.id);
        }
        if symbol.is_superseded_definition() {
            self.import_superseded_ids.insert(node.id);
        }
        if matches!(
            symbol.language_str(),
            Some("javascript" | "typescript" | "python" | "dart" | "go")
        ) && let Some(namespace) = &symbol.resolution_namespace
        {
            self.import_file_modules
                .entry(file)
                .or_insert_with(|| namespace.clone());
        }
        // Go QNames are already indexed by the package naming pass. Its namespace here
        // identifies the declaring package of unexported interface methods.
        if symbol.language_str() != Some("go")
            && let (Some(namespace), Some(qn)) = (&symbol.resolution_namespace, node.qualified_name)
        {
            let prefix = format!("{namespace}.");
            let qualified = if qn.starts_with(&prefix) {
                qn.to_string()
            } else {
                format!("{prefix}{qn}")
            };
            self.symbols_by_qualified
                .entry(qualified)
                .or_default()
                .push(node.id);
        }
        let is_rust_var =
            symbol.language_str() == Some("rust") && node.node_type == NodeType::Variable;
        if symbol.import_binding.is_some()
            || (!is_rust_var
                && !matches!(
                    node.node_type,
                    NodeType::Function
                        | NodeType::Class
                        | NodeType::Struct
                        | NodeType::Enum
                        | NodeType::Interface
                        | NodeType::Module
                        | NodeType::TypeAlias
                ))
        {
            return;
        }
        if let Some(language) = symbol.language_str() {
            self.import_file_languages
                .entry(file)
                .or_insert_with(|| language.into());
        }
        if symbol.qualified_name_origin == rgctl_plugin_api::QualifiedNameOrigin::Lexical
            || symbol.symbol_type == SymbolType::Method
        {
            self.import_lexical_ids.insert(node.id);
        }
        if symbol.language_str() == Some("rust") {
            self.rust_modules
                .members
                .entry(file)
                .or_default()
                .entry(node.qualified_name.unwrap_or(node.name).into())
                .or_default()
                .push(node.id);
        }
        // Go type declarations can omit the per-symbol language tag. Import
        // aliases still need those types in the declaring file's name index.
        let language = symbol
            .language_str()
            .or_else(|| symbol.location.file.ends_with(".go").then_some("go"));
        if !matches!(
            language,
            Some("javascript" | "typescript" | "python" | "dart" | "go" | "rust" | "cpp")
        ) {
            return;
        }
        let names = self.import_callable_names.entry(file).or_default();
        let mut insert_suffix = |suffix: &str| {
            if suffix.is_empty() {
                return;
            }
            if let Some(bucket) = names.get_mut(suffix) {
                if bucket.last() != Some(&node.id) {
                    bucket.push(node.id);
                }
            } else {
                names.insert(suffix.to_owned(), vec![node.id]);
            }
        };
        let mut push_all_suffixes = |name: &str| {
            insert_suffix(name);
            let bytes = name.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                let b = bytes[i];
                if b == b'.' || b == b'\\' {
                    insert_suffix(&name[i + 1..]);
                    i += 1;
                } else if b == b':' && i + 1 < bytes.len() && bytes[i + 1] == b':' {
                    insert_suffix(&name[i + 2..]);
                    i += 2;
                } else {
                    i += 1;
                }
            }
        };
        push_all_suffixes(node.name);
        if let Some(qn) = node.qualified_name
            && qn != node.name
        {
            push_all_suffixes(qn);
        }
    }

    pub(super) fn puppet_class_owns(&self, id: Uuid, relation: &Relation) -> bool {
        self.puppet_class_spans.get(&id).is_some_and(|span| {
            self.lookup_file_id(&relation.location.file) == Some(span.file)
                && span.start <= (relation.location.start_line, relation.location.start_column)
                && (relation.location.end_line, relation.location.end_column) <= span.end
        })
    }

    pub(super) fn resolve_import_plan(&self, relation: &Relation) -> NonInheritancePlan {
        let from_id = self.resolve_from_endpoint_readonly(
            relation,
            relation.relation_type == RelationType::Calls,
        );
        let go = relation.language_str() == Some("go");
        let binding_pair = relation.import_call.as_deref().and_then(|call| {
            if call.unresolved {
                return None;
            }
            let file = self.lookup_file_id(&relation.location.file)?;
            let imports = self.source_imports.get(&file)?;
            let anchor = imports.get(&call.binding_start)?;
            if !go {
                return (anchor.fact.local == call.local).then_some((call.binding_start, anchor));
            }
            if let Some(index) = self.go_file_imports.get(&file) {
                let start = index.names.get(call.local.as_ref()).and_then(|s| *s)?;
                return imports.get(&start).map(|b| (start, b));
            }
            self.go_import_name_matches(anchor, &call.local)
                .then_some((call.binding_start, anchor))
        });
        let binding_start = binding_pair.map(|(start, _)| start);
        let binding = binding_pair.map(|(_, b)| b);
        let constructing = relation.language_str() == Some("rust")
            && relation.relation_type == RelationType::Instantiates;
        let terminal_call = relation.relation_type == RelationType::Calls
            && (relation.indirect_call
                || relation.call_binding == rgctl_plugin_api::CallBinding::Unresolved);
        let receiver_call = relation.relation_type == RelationType::Calls
            && (relation.call_binding == rgctl_plugin_api::CallBinding::Receiver
                || relation.receiver_type_lookup.is_some()
                || relation.receiver_type_constraints.is_some());
        let member_target = relation
            .extension_receiver_type
            .as_ref()
            .and_then(|_| self.resolve_dispatch_call(relation));
        let to_id = if terminal_call {
            None
        } else if receiver_call && !(go && binding.is_some()) {
            self.resolve_bound_call_target(relation)
        } else if let Some(member) = member_target {
            member.filter(|id| self.dispatch_candidate_eligible(id, relation))
        } else {
            binding.and_then(|binding| {
                let member = relation
                    .import_call
                    .as_ref()
                    .and_then(|call| call.member.as_deref());
                let destination = self.resolve_import_destination(
                    &relation.location.file,
                    binding,
                    if constructing { None } else { member },
                    relation.relation_type == RelationType::Calls,
                    Some(relation),
                )?;
                if constructing
                    && member.is_some_and(|member| {
                        !matches!(member, "new" | "default")
                            && !self
                                .rust_modules
                                .enum_variants
                                .get(&destination)
                                .is_some_and(|variants| variants.contains(member))
                    })
                {
                    return None;
                }
                Some(destination)
            })
        };
        NonInheritancePlan::Imported {
            from_id,
            // A real member shadows the provisional extension import. Keep
            // the declaration searchable without recording a use of that import.
            binding_id: binding.filter(|_| member_target.is_none()).map(|b| b.id),
            binding_start: binding_start.filter(|_| member_target.is_none()),
            to_id,
        }
    }

    pub(super) fn apply_import_plan(
        &mut self,
        relation: &Relation,
        from_id: Option<Uuid>,
        binding_id: Option<Uuid>,
        binding_start: Option<u32>,
        to_id: Option<Uuid>,
    ) {
        let Some(from) = from_id else {
            return;
        };
        if relation.indirect_call {
            return;
        }
        if relation
            .import_call
            .as_ref()
            .is_some_and(|call| call.unresolved)
        {
            return;
        }
        if let Some(binding) = binding_id {
            self.add_edge(from, binding, EdgeType::Uses);
        }
        if let Some(to) = to_id {
            let edge_type = relation_type_to_edge_type(relation.relation_type);
            let spilling = self.spill.is_some();
            let mut edge = Edge::new(from, to, edge_type);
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
            }
            self.commit_edge_with_spill_pad(edge, spill_pad);
            if is_inheritance_relation(relation.relation_type) {
                self.record_dispatch_base(from, to, relation);
            }
        }
        if to_id.is_none()
            && relation.relation_type == RelationType::Calls
            && let Some(file) = self.lookup_file_id(&relation.location.file)
            && let Some(policy) = self.deferred_binding_policies.get(&file)
            && let Some(call) = relation.import_call.as_deref()
            && let Some(member) = call
                .member
                .as_deref()
                .filter(|member| policy.exported_member(member))
        {
            let binding = binding_start
                .and_then(|start| self.source_imports.get(&file)?.get(&start))
                .or_else(|| {
                    binding_id.and_then(|id| {
                        self.source_imports
                            .get(&file)?
                            .values()
                            .find(|b| b.id == id)
                    })
                });
            let deferred = self
                .go_file_imports
                .get(&file)
                .is_some_and(|index| index.unknown_defaults);
            // Record one invocation. When the qualifier cannot be bound until
            // merge, its source file's default import declarations carry the
            // possible module paths. An explicit alias carries one exact path.
            let import = binding
                .and_then(|b| {
                    b.fact
                        .module
                        .as_deref()
                        .map(|module| (module, b.default_go_name, DeferredBinding::PackageCallable))
                })
                .or_else(|| {
                    deferred.then_some((
                        call.local.as_ref(),
                        true,
                        DeferredBinding::DefaultPackageCallable,
                    ))
                });
            if let Some((module, verify_qualifier, binding)) = import {
                self.parked_relations
                    .push(crate::parked_relations::ParkedRelationRecord {
                        binding,
                        from_node_id: from,
                        from_qualified_name: relation.from.clone(),
                        from_file: relation.location.file.clone(),
                        to_name: member.to_owned(),
                        to_qualified_hint: Some(format!("{module}.{member}")),
                        to_type_hint: verify_qualifier.then(|| call.local.to_string()),
                        import_module_hint: Some(module.to_owned()),
                        relation_type: RelationType::Calls,
                        call_site_line: relation.location.start_line as u32,
                        stub_node_id: None,
                    });
            }
        }
        // Missing typed imports remain bound to their searchable source import.
        // Legacy parked-call merge lacks this binding's authoritative protocol
        // and must not guess a declaration from an unrelated suffix.
    }

    fn index_cpp_import_visibility(&mut self) {
        let files: Vec<_> = self
            .source_imports
            .iter()
            .filter(|(_, bindings)| {
                bindings
                    .values()
                    .any(|binding| binding.language.as_deref() == Some("cpp"))
            })
            .map(|(file, _)| *file)
            .collect();
        for source in files {
            let mut visible = FxHashSet::default();
            let mut pending = vec![source];
            while let Some(file) = pending.pop() {
                if !visible.insert(file) {
                    continue;
                }
                let Some(includes) = self.cpp_include_paths.get(&file) else {
                    continue;
                };
                let parent = Path::new(self.interned_files[file as usize].as_ref())
                    .parent()
                    .unwrap_or(Path::new(""));
                for include in includes {
                    let path = join_path_normalized(parent, include);
                    if let Some(targets) = self.import_paths.get(&normalize_file_key(&path)) {
                        pending.extend(targets.iter().copied());
                    }
                }
            }
            self.cpp_visible_headers.insert(source, visible);
        }
    }

    pub(super) fn link_import_declarations(&mut self) {
        // Resolve each source import once, after package clauses from the
        // admitted inventory are available. Selector sites then use an O(1)
        // file-local lookup regardless of the number of imports.
        if self.has_go_types || !self.go_import_package_names.is_empty() {
            for (&file, imports) in &self.source_imports {
                if self
                    .import_file_languages
                    .get(&file)
                    .is_none_or(|l| l.as_ref() != "go")
                {
                    continue;
                }
                let mut index = GoFileImports::default();
                for (&start, binding) in imports {
                    let mut add = |name: &str| {
                        if let Some(slot) = index.names.get_mut(name) {
                            *slot = None;
                        } else {
                            index.names.insert(name.into(), Some(start));
                        }
                    };
                    if binding.default_go_name {
                        if let Some(names) = self.go_import_declared_names(binding) {
                            for name in names {
                                add(name);
                            }
                        } else {
                            index.unknown_defaults = true;
                        }
                    } else {
                        if binding.fact.local.as_ref() == "." {
                            index.has_dot_imports = true;
                        }
                        add(&binding.fact.local);
                    }
                }
                self.go_file_imports.insert(file, index);
            }
        }
        self.index_cpp_import_visibility();
        self.index_rust_module_owners();
        let mut files: Vec<_> = self.source_imports.keys().copied().collect();
        files.sort_by(|a, b| {
            self.interned_files[*a as usize].cmp(&self.interned_files[*b as usize])
        });
        type DirectImportCacheKey<'a> = (
            Option<&'a str>,
            &'a str,
            Option<&'a str>,
            Option<&'a str>,
            Option<u16>,
        );
        // Parallel read-only import destination resolution across sorted file keys,
        // preserving exact per-file deterministic order before sequential edge commit (`P11`).
        let links_by_file: Vec<Vec<(Uuid, Uuid)>> = if files.len() >= 64 {
            use rayon::prelude::*;
            files
                .par_iter()
                .map(|&file| {
                    let mut direct_cache: FxHashMap<DirectImportCacheKey<'_>, Option<Uuid>> =
                        FxHashMap::default();
                    let mut file_links = Vec::new();
                    let mut starts: Vec<_> = self.source_imports[&file].keys().copied().collect();
                    starts.sort_unstable();
                    let anchor = self.interned_files[file as usize].as_ref();
                    for start in starts {
                        let binding = &self.source_imports[&file][&start];
                        let id = binding.id;
                        let fact = &binding.fact;
                        let cacheable = !matches!(
                            binding.language.as_deref(),
                            Some("rust" | "cpp" | "c" | "javascript" | "typescript")
                        ) && fact.target_file.is_none()
                            && !fact.target.starts_with('.')
                            && fact.module.as_deref().is_none_or(|m| !m.starts_with('.'));
                        let destination = if cacheable {
                            let key = (
                                binding.language.as_deref(),
                                fact.target.as_ref(),
                                fact.module.as_deref(),
                                fact.imported.as_deref(),
                                fact.arity,
                            );
                            if let Some(&cached) = direct_cache.get(&key) {
                                cached
                            } else {
                                let resolved = self
                                    .resolve_import_destination(anchor, binding, None, false, None);
                                direct_cache.insert(key, resolved);
                                resolved
                            }
                        } else {
                            self.resolve_import_destination(anchor, binding, None, false, None)
                        };
                        if let Some(destination) = destination
                            && destination != id
                        {
                            file_links.push((id, destination));
                        }
                    }
                    file_links
                })
                .collect()
        } else {
            let mut direct_cache: FxHashMap<DirectImportCacheKey<'_>, Option<Uuid>> =
                FxHashMap::default();
            files
                .iter()
                .map(|&file| {
                    let mut file_links = Vec::new();
                    let mut starts: Vec<_> = self.source_imports[&file].keys().copied().collect();
                    starts.sort_unstable();
                    let anchor = self.interned_files[file as usize].as_ref();
                    for start in starts {
                        let binding = &self.source_imports[&file][&start];
                        let id = binding.id;
                        let fact = &binding.fact;
                        let cacheable = !matches!(
                            binding.language.as_deref(),
                            Some("rust" | "cpp" | "c" | "javascript" | "typescript")
                        ) && fact.target_file.is_none()
                            && !fact.target.starts_with('.')
                            && fact.module.as_deref().is_none_or(|m| !m.starts_with('.'));
                        let destination = if cacheable {
                            let key = (
                                binding.language.as_deref(),
                                fact.target.as_ref(),
                                fact.module.as_deref(),
                                fact.imported.as_deref(),
                                fact.arity,
                            );
                            if let Some(&cached) = direct_cache.get(&key) {
                                cached
                            } else {
                                let resolved = self
                                    .resolve_import_destination(anchor, binding, None, false, None);
                                direct_cache.insert(key, resolved);
                                resolved
                            }
                        } else {
                            self.resolve_import_destination(anchor, binding, None, false, None)
                        };
                        if let Some(destination) = destination
                            && destination != id
                        {
                            file_links.push((id, destination));
                        }
                    }
                    file_links
                })
                .collect()
        };
        for file_links in links_by_file {
            for (id, destination) in file_links {
                if self.import_declaration_links.insert((id, destination)) {
                    self.add_edge(id, destination, EdgeType::Uses);
                }
            }
        }
    }

    fn resolve_import_destination(
        &self,
        anchor: &str,
        initial: &RegisteredImport,
        member: Option<&str>,
        callable: bool,
        proof: Option<&Relation>,
    ) -> Option<Uuid> {
        const MAX_IMPORT_CHAIN_STEPS: usize = 2048;
        let mut pending = vec![(anchor.to_owned(), initial, member.map(str::to_owned))];
        let mut visited = FxHashSet::default();
        let mut resolved = None;
        let mut steps = 0usize;
        while let Some((anchor, binding, member)) = pending.pop() {
            steps += 1;
            if steps > MAX_IMPORT_CHAIN_STEPS {
                return None;
            }
            if !visited.insert((binding.id, member.clone())) {
                continue;
            }
            let fact = &binding.fact;
            if callable && fact.type_only {
                continue;
            }
            let query = ImportTargetQuery {
                language: binding.language.as_deref(),
                callable,
                proof,
                bare: false,
                source: &anchor,
                arity: fact.arity,
            };
            if binding.language.as_deref() == Some("rust") && fact.target.starts_with("super::") {
                let destination =
                    self.resolve_rust_parent_import(&anchor, binding, member.as_deref(), query);
                if let Some(id) = destination {
                    if resolved.is_some_and(|old| old != id) {
                        return None;
                    }
                    resolved = Some(id);
                }
                continue;
            }
            let qualified =
                append_import_member(&fact.target, member.as_deref(), binding.language.as_deref());
            // An ECMAScript package specifier is not a repository file module.
            // Relative specifiers resolve through the exact source path below;
            // bare packages stay unresolved until package resolution proves them.
            let direct_allowed = !(matches!(
                binding.language.as_deref(),
                Some("javascript" | "typescript")
            ) && (fact.module.is_some() || fact.target_file.is_some()));
            let direct = direct_allowed
                .then(|| {
                    self.symbols_by_qualified
                        .get(&qualified)
                        .and_then(|ids| self.unique_import_target(ids, query))
                })
                .flatten();
            let canonical =
                fact.module
                    .as_deref()
                    .zip(fact.imported.as_deref())
                    .map(|(module, name)| {
                        append_import_member(
                            &append_import_member(module, Some(name), binding.language.as_deref()),
                            member.as_deref(),
                            binding.language.as_deref(),
                        )
                    });
            let direct = direct.or_else(|| {
                if !direct_allowed {
                    return None;
                }
                canonical
                    .as_deref()
                    .filter(|name| *name != qualified.as_str())
                    .and_then(|name| self.symbols_by_qualified.get(name))
                    .and_then(|ids| self.unique_import_target(ids, query))
            });
            if let Some(id) = direct {
                if resolved.is_some_and(|old| old != id) {
                    return None;
                }
                resolved = Some(id);
                continue;
            }
            if binding.language.as_deref() == Some("rust") {
                let rust_resolved = if let Some(rest) = qualified.strip_prefix("crate::") {
                    self.resolve_rust_enclosing_crate_path(&anchor, rest, query)
                } else {
                    self.resolve_rust_crate_path_with_query(&qualified, query)
                };
                if let Some(id) = rust_resolved {
                    if resolved.is_some_and(|old| old != id) {
                        return None;
                    }
                    resolved = Some(id);
                    continue;
                }
            }
            let files = self.import_target_files(&anchor, binding);
            let imported = match (fact.imported.as_deref(), member.as_deref()) {
                (Some(name), suffix) => {
                    append_import_member(name, suffix, binding.language.as_deref())
                }
                (None, Some(suffix)) => suffix.to_owned(),
                (None, None) => {
                    if !callable && files.len() == 1 {
                        let path = self.interned_files[files[0] as usize].as_ref();
                        if let Some(id) = self.file_nodes.get(path) {
                            if resolved.is_some_and(|old| old != *id) {
                                return None;
                            }
                            resolved = Some(*id);
                        }
                    }
                    continue;
                }
            };
            for file in files {
                let module = self.import_file_modules.get(&file);
                let bare = !imported.contains(['.', ':', char::from(92)]);
                let canonical = module.map(|module| format!("{module}.{imported}"));
                let ids = if bare && module.is_some() {
                    canonical
                        .as_deref()
                        .and_then(|qualified| self.symbols_by_qualified.get(qualified))
                        .map(SmallVec::as_slice)
                } else {
                    self.import_callable_names
                        .get(&file)
                        .and_then(|names| names.get(&imported))
                        .map(Vec::as_slice)
                };
                if let Some(ids) = ids
                    && let Some(id) = self.unique_import_target(
                        ids,
                        ImportTargetQuery {
                            bare: !imported.contains(['.', ':', char::from(92)]),
                            ..query
                        },
                    )
                {
                    if resolved.is_some_and(|old| old != id) {
                        return None;
                    }
                    resolved = Some(id);
                    continue;
                }
                let (exported, suffix) = imported
                    .split_once('.')
                    .map_or((imported.as_str(), None), |(name, rest)| (name, Some(rest)));
                let exports = self
                    .export_imports
                    .get(&file)
                    .and_then(|names| names.get(exported));
                // A local export may name an ordinary imported binding. Only
                // follow it inside that export's proven source file; importing
                // a module must never expose its unexported input bindings.
                let local = (fact.module.is_none() && self.lookup_file_id(&anchor) == Some(file))
                    .then(|| {
                        self.ecmascript_local_imports
                            .get(&file)
                            .and_then(|names| names.get(exported))
                    })
                    .flatten();
                for start in exports
                    .into_iter()
                    .flatten()
                    .chain(local.into_iter().flatten())
                {
                    if let Some(next) = self
                        .source_imports
                        .get(&file)
                        .and_then(|items| items.get(start))
                    {
                        pending.push((
                            self.interned_files[file as usize].to_string(),
                            next,
                            suffix.map(str::to_owned),
                        ));
                    }
                }
            }
        }
        resolved
    }

    pub(super) fn resolve_exact_fallback(&self, name: &str, relation: &Relation) -> Option<Uuid> {
        let ids = self.symbols_by_qualified.get(name)?;
        self.unique_import_target(
            ids,
            ImportTargetQuery {
                language: relation.language_str(),
                callable: true,
                proof: Some(relation),
                bare: true,
                source: &relation.location.file,
                arity: None,
            },
        )
    }

    fn unique_import_target(&self, ids: &[Uuid], query: ImportTargetQuery<'_>) -> Option<Uuid> {
        let ImportTargetQuery {
            language,
            callable,
            proof,
            bare,
            source,
            arity,
        } = query;
        let eligible = |id: &Uuid| {
            if (language == Some("rust")
                && proof
                    .is_some_and(|relation| relation.relation_type == RelationType::Instantiates)
                && !matches!(
                    self.node_types.get(id),
                    Some(NodeType::Struct | NodeType::Enum | NodeType::Class)
                ))
                || (self.import_private_cpp_ids.contains(id)
                    && !self.member_method_ids.contains(id)
                    && self.symbol_files.get(id).is_some_and(|file| {
                        self.interned_files
                            .get(*file as usize)
                            .is_some_and(|path| path.as_ref() != source)
                            && !self
                                .lookup_file_id(source)
                                .and_then(|source| self.cpp_visible_headers.get(&source))
                                .is_some_and(|visible| visible.contains(file))
                    }))
                || self.import_binding_nodes.contains(id)
                || self.external_stub_ids.contains(id)
                || self.import_superseded_ids.contains(id)
                || arity.is_some_and(|arity| {
                    !self
                        .import_callable_arities
                        .get(id)
                        .is_some_and(|(min, max)| *min <= arity && arity <= *max)
                })
                || (bare
                    && (self.member_method_ids.contains(id)
                        || self.import_lexical_ids.contains(id)))
                || (callable && !self.is_callable_id(*id))
                || (!callable
                    && !matches!(
                        self.node_types.get(id),
                        Some(
                            NodeType::Function
                                | NodeType::Class
                                | NodeType::Struct
                                | NodeType::Enum
                                | NodeType::Interface
                                | NodeType::Module
                                | NodeType::TypeAlias
                                | NodeType::Variable
                        )
                    ))
            {
                return false;
            }
            if callable && let Some(proof) = proof {
                return self.call_candidate_eligible(id, proof);
            }
            let actual = self
                .symbol_files
                .get(id)
                .and_then(|file| self.import_file_languages.get(file))
                .map(AsRef::as_ref);
            !matches!((language,actual), (Some(expected),Some(actual)) if expected != actual && !(matches!(expected,"javascript"|"typescript") && matches!(actual,"javascript"|"typescript")))
        };
        if callable
            && let Some(proof) = proof
            && let Some(selected) = self.select_signature_candidate(ids, proof, eligible)
        {
            return selected;
        }
        let exact = proof
            .filter(|_| arity.is_none())
            .and_then(Relation::to_identity_discriminator_str)
            .filter(|id| !id.is_empty());
        let arguments = proof.and_then(Relation::argument_identity_discriminator_str);
        let eligible_ids: SmallVec<[Uuid; 4]> =
            ids.iter().copied().filter(|id| eligible(id)).collect();
        if eligible_ids.is_empty() {
            return None;
        }
        let mut first = None;
        let mut overloaded = false;
        for &id in &eligible_ids {
            if first.is_some_and(|old| old != id) {
                overloaded = true;
                break;
            }
            first = Some(id);
        }
        let matches = |id: &Uuid| {
            exact.is_none_or(|identity| {
                self.method_identities.get(id).map(String::as_str) == Some(identity)
            }) && !(exact.is_none()
                && overloaded
                && arguments.is_some_and(|arguments| {
                    self.callable_parameters.get(id).map(String::as_str) != Some(arguments)
                }))
        };
        let mut parameters = None;
        let mut same_parameters = true;
        let mut has_non_decl = false;
        let mut matched_ids: SmallVec<[Uuid; 4]> = SmallVec::new();
        for &id in &eligible_ids {
            if !matches(&id) {
                continue;
            }
            matched_ids.push(id);
            if !self.declaration_ids.contains(&id) {
                has_non_decl = true;
            }
            let tuple = self.callable_parameters.get(&id);
            if tuple.is_none() || parameters.is_some_and(|previous| Some(previous) != tuple) {
                same_parameters = false;
            }
            if let Some(tuple) = tuple {
                parameters = Some(tuple);
            }
        }
        let prefer_implementation =
            (exact.is_some() || arguments.is_some() || same_parameters) && has_non_decl;
        let mut result = None;
        for id in matched_ids {
            if prefer_implementation && self.declaration_ids.contains(&id) {
                continue;
            }
            if result.is_some_and(|old| old != id) {
                return None;
            }
            result = Some(id);
        }
        result
    }

    /// Register a Cargo manifest's `[package] name` so workspace crate root lookup works
    /// even when the directory name differs from the crate name (e.g. root crate `rgctl`).
    pub(super) fn register_rust_cargo_package(&mut self, manifest_path: &str, package_name: &str) {
        let norm = normalize_file_key(manifest_path);
        let dir = norm
            .rsplit_once('/')
            .map(|(parent, _)| parent)
            .unwrap_or("");
        let ident = package_name.replace('-', "_");
        if !ident.is_empty() {
            self.rust_modules
                .cargo_package_names
                .insert(dir.into(), ident.into());
        }
    }

    /// Resolve physical ownership once, after every file has been indexed. The
    /// queue follows explicit mod declarations, never repository symbol suffixes.
    fn index_rust_module_owners(&mut self) {
        self.rust_modules.parents.clear();
        self.rust_modules.children.clear();
        self.rust_modules.crate_roots.clear();
        self.rust_modules.crate_src_dirs.clear();

        // Index workspace Rust crate roots (`*/src/lib.rs` preferred over `*/src/main.rs`).
        let mut lib_candidates: Vec<(String, String, u32)> = Vec::new();
        let mut main_candidates: Vec<(String, String, u32)> = Vec::new();
        let mut lib_dirs: FxHashSet<String> = FxHashSet::default();
        for (idx, raw_path) in self.interned_files.iter().enumerate() {
            let file_id = idx as u32;
            let norm = normalize_file_key(raw_path);
            let is_lib = norm == "src/lib.rs" || norm.ends_with("/src/lib.rs");
            let is_main = !is_lib && (norm == "src/main.rs" || norm.ends_with("/src/main.rs"));
            if !is_lib && !is_main {
                continue;
            }
            let (crate_dir, src_dir) = if let Some(prefix) = norm.strip_suffix("/src/lib.rs") {
                (prefix.to_string(), format!("{prefix}/src"))
            } else if norm == "src/lib.rs" {
                (String::new(), "src".to_string())
            } else if let Some(prefix) = norm.strip_suffix("/src/main.rs") {
                (prefix.to_string(), format!("{prefix}/src"))
            } else {
                (String::new(), "src".to_string())
            };
            if is_lib {
                lib_dirs.insert(crate_dir.clone());
                lib_candidates.push((crate_dir, src_dir, file_id));
            } else {
                main_candidates.push((crate_dir, src_dir, file_id));
            }
        }
        for (crate_dir, src_dir, file_id) in lib_candidates {
            self.rust_modules
                .crate_src_dirs
                .insert(src_dir.into(), file_id);
            self.register_crate_root_ident(&crate_dir, file_id);
        }
        for (crate_dir, src_dir, file_id) in main_candidates {
            if !lib_dirs.contains(&crate_dir) {
                self.rust_modules
                    .crate_src_dirs
                    .entry(src_dir.into())
                    .or_insert(file_id);
                self.register_crate_root_ident(&crate_dir, file_id);
            }
        }
        let mut candidates = Vec::new();
        let mut incoming: FxHashMap<u32, FxHashSet<u32>> = FxHashMap::default();
        let mut by_file: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
        let mut roots = FxHashSet::default();
        for (index, declaration) in self.rust_modules.declarations.iter().enumerate() {
            let parent = Path::new(self.interned_files[declaration.file as usize].as_ref())
                .parent()
                .unwrap_or(Path::new(""));
            let stem = join_path_normalized(parent, &declaration.target.path);
            let mut targets = SmallVec::<[u32; 2]>::new();
            for path in [format!("{stem}.rs"), format!("{stem}/mod.rs")] {
                if let Some(files) = self.import_paths.get(&normalize_file_key(&path)) {
                    for file in files {
                        if self
                            .import_file_languages
                            .get(file)
                            .is_some_and(|language| language.as_ref() == "rust")
                            && !targets.contains(file)
                        {
                            targets.push(*file);
                        }
                    }
                }
            }
            // Both layouts present is ambiguous even if one happens to declare
            // the requested name. Absence of that name is not ownership proof.
            if targets.len() != 1 {
                continue;
            }
            let target = targets[0];
            incoming.entry(target).or_default().insert(declaration.file);
            by_file
                .entry(declaration.file)
                .or_default()
                .push(candidates.len());
            if !declaration.target.requires_parent {
                roots.insert(declaration.file);
            }
            candidates.push((index, target));
        }
        let mut pending: Vec<_> = roots.into_iter().collect();
        pending.sort_unstable();
        let mut visited = FxHashSet::default();
        while let Some(file) = pending.pop() {
            if !visited.insert(file) {
                continue;
            }
            let Some(items) = by_file.get(&file) else {
                continue;
            };
            for item in items {
                let (index, target) = candidates[*item];
                let declaration = &self.rust_modules.declarations[index];
                let namespace = declaration
                    .qualified
                    .rsplit_once("::")
                    .map_or("", |(owner, _)| owner);
                let owner = RustModuleOwner {
                    file,
                    namespace: namespace.into(),
                    inline_depth: declaration.target.inline_depth,
                };
                let parents = self.rust_modules.parents.entry(target).or_default();
                if !parents.contains(&owner) {
                    parents.push(owner);
                }
                let children = self
                    .rust_modules
                    .children
                    .entry(file)
                    .or_default()
                    .entry(declaration.qualified.clone())
                    .or_default();
                if !children.contains(&target) {
                    children.push(target);
                }
                if incoming
                    .get(&target)
                    .is_some_and(|parents| parents.len() == 1)
                {
                    pending.push(target);
                }
            }
        }
    }

    fn resolve_rust_parent_import(
        &self,
        anchor: &str,
        binding: &RegisteredImport,
        member: Option<&str>,
        query: ImportTargetQuery<'_>,
    ) -> Option<Uuid> {
        let fact = &binding.fact;
        let imported = fact.imported.as_deref()?;
        let (file, mut prefix, mut inline_depth, remaining) =
            if let Some(path) = fact.target_file.as_deref() {
                (
                    self.lookup_file_id(path)?,
                    fact.module.as_deref().unwrap_or("").to_owned(),
                    0,
                    0,
                )
            } else {
                let mut module = fact.module.as_deref()?;
                let mut steps = 0;
                while let Some(rest) = module.strip_prefix("super") {
                    if !rest.is_empty() && !rest.starts_with("::") {
                        break;
                    }
                    steps += 1;
                    module = rest.strip_prefix("::").unwrap_or(rest);
                }
                if steps == 0 {
                    return None;
                }
                (self.lookup_file_id(anchor)?, module.to_owned(), 0, steps)
            };
        let mut file = file;
        // Physical steps have already had source inline owners subtracted by the
        // producer. Subsequent parent proofs retain their own inline depth.
        let relative = prefix.clone();
        if remaining > 0 {
            prefix.clear();
            for _ in 0..remaining {
                if inline_depth > 0 {
                    prefix = prefix
                        .rsplit_once("::")
                        .map_or("", |(owner, _)| owner)
                        .to_owned();
                    inline_depth -= 1;
                } else {
                    let parents = self.rust_modules.parents.get(&file)?;
                    if parents.len() != 1 {
                        return None;
                    }
                    let owner = &parents[0];
                    file = owner.file;
                    prefix = owner.namespace.to_string();
                    inline_depth = owner.inline_depth;
                }
            }
            if !relative.is_empty() {
                prefix = append_import_member(&prefix, Some(&relative), Some("rust"));
                prefix = prefix.trim_start_matches("::").to_owned();
            }
        }
        let name = if prefix.is_empty() {
            imported.to_owned()
        } else {
            format!("{prefix}::{imported}")
        };
        let name = append_import_member(&name, member, Some("rust"));
        self.resolve_rust_file_member(file, &name, query)
    }

    fn resolve_rust_file_member(
        &self,
        mut file: u32,
        name: &str,
        query: ImportTargetQuery<'_>,
    ) -> Option<Uuid> {
        const MAX_RUST_MEMBER_STEPS: usize = 32;
        const MAX_RUST_REEXPORT_HOPS: usize = 8;
        // Zero-allocation fast path: direct hit in `file`'s indexed members.
        if let Some(ids) = self.rust_modules.members.get(&file).and_then(|names| {
            names.get(name).or_else(|| {
                name.strip_suffix("::new")
                    .and_then(|prefix| names.get(format!("{prefix}::<init>").as_str()))
            })
        }) {
            let bare = !name.contains("::");
            if let Some(target) =
                self.unique_import_target(ids, ImportTargetQuery { bare, ..query })
            {
                return Some(target);
            }
        }
        // Fast bail-out if this file has neither child submodules nor pub-use re-exports.
        if !self.rust_modules.children.contains_key(&file)
            && !self.export_imports.contains_key(&file)
        {
            return None;
        }
        let mut name = name.to_owned();
        let mut visited = FxHashSet::default();
        let mut visited_reexports: FxHashSet<(u32, String)> = FxHashSet::default();
        let mut reexport_hops = 0usize;
        // Each iteration follows an indexed source module or bounded pub-use re-export.
        for step in 0..MAX_RUST_MEMBER_STEPS {
            if step > 0 {
                if !visited.insert((file, name.clone())) {
                    return None;
                }
                if let Some(ids) = self.rust_modules.members.get(&file).and_then(|names| {
                    names.get(name.as_str()).or_else(|| {
                        name.strip_suffix("::new")
                            .and_then(|prefix| names.get(format!("{prefix}::<init>").as_str()))
                    })
                }) {
                    let bare = !name.contains("::");
                    if let Some(target) =
                        self.unique_import_target(ids, ImportTargetQuery { bare, ..query })
                    {
                        return Some(target);
                    }
                }
            } else {
                visited.insert((file, name.clone()));
            }
            if let Some(children) = self.rust_modules.children.get(&file) {
                let mut offset = 0;
                let mut selected = None;
                while let Some(split) = name[offset..].find("::") {
                    let split = offset + split;
                    if let Some(targets) = children.get(&name[..split]) {
                        if targets.len() != 1 {
                            return None;
                        }
                        selected = Some((targets[0], split + 2));
                        break;
                    }
                    offset = split + 2;
                }
                if let Some((next, at)) = selected {
                    // Child file symbols keep their native module QName. Do not rebase
                    // declarations or derive identities from the import spelling.
                    file = next;
                    let suffix = &name[at..];
                    let module = Path::new(self.interned_files[file as usize].as_ref())
                        .file_stem()?
                        .to_str()?;
                    name = if module == "mod" {
                        name
                    } else {
                        // The full path often already matches the child's native QName;
                        // its local suffix is accepted only within this proven file.
                        let names = self.rust_modules.members.get(&file);
                        if names.is_some_and(|n| n.contains_key(name.as_str())) {
                            name
                        } else {
                            suffix.to_owned()
                        }
                    };
                    continue;
                }
            }
            // Follow `pub use` re-exports in this module/crate root (bounded to avoid cyclic/expanding chains).
            if reexport_hops >= MAX_RUST_REEXPORT_HOPS {
                return None;
            }
            let (head, tail) = name
                .split_once("::")
                .map_or((name.as_str(), None), |(h, t)| (h, Some(t)));
            let export_starts = self
                .export_imports
                .get(&file)
                .and_then(|names| names.get(head))?;
            if export_starts.len() != 1 {
                return None;
            }
            if !visited_reexports.insert((file, head.to_owned())) {
                return None;
            }
            let reexport = self
                .source_imports
                .get(&file)
                .and_then(|m| m.get(&export_starts[0]))?;
            reexport_hops += 1;
            let target_base = reexport.fact.target.trim_start_matches("::");
            let combined = append_import_member(target_base, tail, Some("rust"));
            if let Some(rooted) = combined.strip_prefix("crate::") {
                if let Some(root_file) = self.find_rust_enclosing_crate_root_id(file) {
                    file = root_file;
                }
                name = rooted.to_owned();
                continue;
            }
            if let Some((other_crate, other_rest)) = combined.split_once("::")
                && let Some(roots) = self.rust_modules.crate_roots.get(other_crate)
                && roots.len() == 1
            {
                file = roots[0];
                name = other_rest.to_owned();
                continue;
            }
            name = combined;
        }
        None
    }

    fn register_crate_root_ident(&mut self, crate_dir: &str, file_id: u32) {
        let mut idents: SmallVec<[String; 2]> = SmallVec::new();
        if let Some(pkg) = self.rust_modules.cargo_package_names.get(crate_dir) {
            idents.push(pkg.to_string());
        }
        if let Some(base) = Path::new(crate_dir).file_name().and_then(|s| s.to_str()) {
            let ident = base.replace('-', "_");
            if !ident.is_empty() && !idents.contains(&ident) {
                idents.push(ident);
            }
        }
        for ident in idents {
            let entry = self
                .rust_modules
                .crate_roots
                .entry(ident.into())
                .or_default();
            // Cap at 2 entries: >= 2 already marks the crate ident ambiguous (O(1) rejection).
            if entry.len() < 2 && !entry.contains(&file_id) {
                entry.push(file_id);
            }
        }
    }

    fn find_rust_enclosing_crate_root_id(&self, file: u32) -> Option<u32> {
        let raw = self.interned_files.get(file as usize)?;
        self.find_rust_enclosing_crate_root_path(raw)
    }

    fn find_rust_enclosing_crate_root_path(&self, anchor: &str) -> Option<u32> {
        let norm = normalize_file_key(anchor);
        let src_dir = if let Some(idx) = norm.rfind("/src/") {
            &norm[..idx + 4]
        } else if norm.starts_with("src/") {
            "src"
        } else {
            return None;
        };
        self.rust_modules.crate_src_dirs.get(src_dir).copied()
    }

    fn resolve_rust_enclosing_crate_path(
        &self,
        anchor: &str,
        rest: &str,
        query: ImportTargetQuery<'_>,
    ) -> Option<Uuid> {
        let root_file = self.find_rust_enclosing_crate_root_path(anchor)?;
        self.resolve_rust_file_member(root_file, rest, query)
    }

    fn resolve_rust_crate_path_with_query(
        &self,
        path: &str,
        query: ImportTargetQuery<'_>,
    ) -> Option<Uuid> {
        let trimmed = path.trim_start_matches("::");
        let (crate_ident, rest) = trimmed.split_once("::")?;
        let roots = self.rust_modules.crate_roots.get(crate_ident)?;
        // Only resolve unambiguous single-root workspace crates (O(1) rejection for
        // duplicated test fixture crate names).
        if roots.len() != 1 {
            return None;
        }
        self.resolve_rust_file_member(roots[0], rest, query)
    }

    /// Resolve a workspace-qualified Rust path (e.g. `rgctl_service::query::run_query`,
    /// `rgctl_analysis::BlastRadiusAnalyzer`, `rgctl_graph::code_graph::GRAPH_DIR`) in O(1) hops.
    pub(super) fn resolve_rust_crate_path(
        &self,
        path: &str,
        anchor: &str,
        callable: bool,
        proof: Option<&Relation>,
    ) -> Option<Uuid> {
        let query = ImportTargetQuery {
            language: Some("rust"),
            callable,
            proof,
            bare: false,
            source: anchor,
            arity: None,
        };
        if let Some(rest) = path.strip_prefix("crate::") {
            return self.resolve_rust_enclosing_crate_path(anchor, rest, query);
        }
        self.resolve_rust_crate_path_with_query(path, query)
    }

    pub(super) fn register_go_import_package(&mut self, path: &str, package: &str) {
        // The graph namespace is directory-qualified. The last component is
        // the identifier from the package clause, including in nested packages.
        let package = package.rsplit('.').next().unwrap_or(package);
        if let Some(names) = self.go_import_package_names.get_mut(path) {
            if !names.iter().any(|n| n.as_ref() == package) {
                names.push(package.into());
            }
        } else {
            self.go_import_package_names
                .insert(path.into(), smallvec::smallvec![package.into()]);
        }
    }

    pub(super) fn go_import_declared_names(
        &self,
        binding: &RegisteredImport,
    ) -> Option<&[Box<str>]> {
        binding
            .fact
            .module
            .as_deref()
            .and_then(|path| self.go_import_package_names.get(path))
            .or_else(|| {
                binding
                    .fact
                    .target_file
                    .as_deref()
                    .and_then(|path| self.go_import_package_names.get(path))
            })
            .map(SmallVec::as_slice)
    }

    /// A default import takes its name from the admitted package declaration.
    /// An explicit alias shadows that default, even if it equals a path basename.
    pub(super) fn go_import_name_matches(&self, binding: &RegisteredImport, name: &str) -> bool {
        if binding.default_go_name
            && let Some(names) = self.go_import_declared_names(binding)
        {
            return names.iter().any(|n| n.as_ref() == name);
        }
        binding.fact.local.as_ref() == name
    }

    pub(super) fn go_alias_target(&self, file: u32, raw: &str) -> Option<Uuid> {
        let mut found = None;
        for id in self.go_type_targets(file, raw, false) {
            if found.is_some_and(|other| other != id) {
                return None;
            }
            found = Some(id);
        }
        found
    }

    /// Keep all admitted build declarations of an import. A dot import exposes
    /// only exported names in its declaring file.
    pub(super) fn go_type_targets(&self, file: u32, raw: &str, dot: bool) -> SmallVec<[Uuid; 1]> {
        let mut result = SmallVec::new();
        let Some(anchor) = self.file_str(file) else {
            return result;
        };
        let ty = raw
            .trim_start_matches('*')
            .split('[')
            .next()
            .unwrap_or(raw)
            .trim();
        let mut add = |file, name: &str| {
            if let Some(ids) = self
                .import_callable_names
                .get(&file)
                .and_then(|m| m.get(name))
            {
                for &id in ids {
                    if self.dispatch_type_kinds.contains_key(&id) && !result.contains(&id) {
                        result.push(id);
                    }
                }
            }
        };
        if dot || ty.contains('.') {
            let (alias, name) = ty.split_once('.').unwrap_or((".", ty));
            if dot && !name.starts_with(char::is_uppercase) {
                return result;
            }
            if let Some(index) = self.go_file_imports.get(&file) {
                if dot && !index.has_dot_imports {
                    return result;
                }
                if !dot
                    && !index.unknown_defaults
                    && let Some(slot) = index.names.get(alias)
                {
                    if let Some(start) = slot
                        && let Some(binding) =
                            self.source_imports.get(&file).and_then(|m| m.get(start))
                        && binding.language.as_deref() == Some("go")
                    {
                        for target in self.import_target_files(anchor, binding) {
                            if !binding.default_go_name
                                || self
                                    .import_file_modules
                                    .get(&target)
                                    .is_none_or(|package| package.rsplit('.').next() == Some(alias))
                            {
                                add(target, name);
                            }
                        }
                        return result;
                    }
                } else if !dot && !index.unknown_defaults {
                    return result;
                }
            }
            for binding in self
                .source_imports
                .get(&file)
                .into_iter()
                .flat_map(|m| m.values())
                .filter(|b| {
                    b.language.as_deref() == Some("go") && self.go_import_name_matches(b, alias)
                })
            {
                for target in self.import_target_files(anchor, binding) {
                    if !binding.default_go_name
                        || self
                            .import_file_modules
                            .get(&target)
                            .is_none_or(|package| package.rsplit('.').next() == Some(alias))
                    {
                        add(target, name);
                    }
                }
            }
        } else if let Some(files) = Path::new(anchor)
            .parent()
            .and_then(|dir| self.import_paths.get(&format!("{}/", dir.display())))
        {
            for &target in files {
                add(target, ty);
            }
        }
        result
    }

    fn import_target_files(&self, anchor: &str, binding: &RegisteredImport) -> SmallVec<[u32; 2]> {
        let fact = &binding.fact;
        let lang = binding.language.as_deref().unwrap_or("");
        let mut paths = SmallVec::<[String; 2]>::new();
        if let Some(file) = fact.target_file.as_deref() {
            if file.ends_with('/') {
                let trimmed = normalize_file_key(file.trim_end_matches('/'));
                let dir_key = if trimmed.is_empty() {
                    "/".to_owned()
                } else {
                    format!("{trimmed}/")
                };
                if let Some(ids) = self
                    .import_paths
                    .get(&dir_key)
                    .or_else(|| self.import_paths.get(file))
                {
                    return ids.iter().copied().collect();
                }
            }
            paths.push(file.to_owned());
        }
        if let Some(module) = fact.module.as_deref() {
            let parent = Path::new(anchor).parent().unwrap_or(Path::new(""));
            if lang == "python" && module.starts_with('.') {
                let dots = module.bytes().take_while(|b| *b == b'.').count();
                let mut base = parent;
                for _ in 1..dots {
                    base = base.parent().unwrap_or(base);
                }
                paths.push(join_path_normalized(
                    base,
                    &module[dots..].replace('.', "/"),
                ));
            } else if module.starts_with("./")
                || module.starts_with("../")
                || (lang == "dart" && !module.contains(':'))
            {
                paths.push(join_path_normalized(parent, module));
            }
        }
        let mut files = SmallVec::new();
        for path in paths {
            let trailing = normalize_file_key(&path);
            if let Some(ids) = self.import_paths.get(&trailing) {
                return ids.iter().copied().collect();
            }
            let mut candidates = Vec::new();
            match lang {
                "javascript" | "typescript" => {
                    // A JS module spelling can select its TS source counterpart.
                    let stem = trailing.strip_suffix(".js").unwrap_or(&trailing);
                    for ext in [".js", ".mjs", ".ts", ".tsx", ".jsx"] {
                        candidates.push(format!("{stem}{ext}"));
                    }
                    for ext in [".js", ".ts", ".tsx"] {
                        candidates.push(format!("{trailing}/index{ext}"));
                    }
                }
                "python" => {
                    candidates.push(format!("{trailing}/__init__.py"));
                    candidates.push(format!("{trailing}.py"));
                }
                "dart" => {
                    candidates.push(format!("{trailing}.dart"));
                }
                "rust" => {
                    candidates.push(format!("{trailing}.rs"));
                    candidates.push(format!("{trailing}/mod.rs"));
                }
                _ => {}
            }
            for path in candidates {
                if let Some(ids) = self.import_paths.get(&path) {
                    for id in ids {
                        if !files.contains(id) {
                            files.push(*id);
                        }
                    }
                    break;
                }
            }
        }
        files
    }
}

fn append_import_member(prefix: &str, member: Option<&str>, language: Option<&str>) -> String {
    let Some(member) = member.filter(|s| !s.is_empty()) else {
        return prefix.into();
    };
    let separator = if matches!(language, Some("rust" | "cpp")) || prefix.contains("::") {
        "::"
    } else if prefix.contains('\\') {
        "\\"
    } else {
        "."
    };
    format!("{prefix}{separator}{member}")
}
