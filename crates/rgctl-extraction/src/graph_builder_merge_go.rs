//! Compose Go structural facts from the admitted snapshots. A merge has no
//! source checkout. Reuse the declaration-identity matcher used by discovery;
//! no call edges are inferred by this pass.
use super::*;
use rgctl_plugin_api::{
    CallableRole, CallableSignature, DispatchPolicy, DispatchTypeKind, HeritageKind, ImportBinding,
    SignatureTypeParameter,
};

// Structural promotion uses the declared type name. Type arguments and
// indirection do not change which declaration owns a method.
pub(super) fn embedded_selectors(symbol: &Symbol) -> impl Iterator<Item = &str> {
    symbol.fields.iter().filter_map(|field| {
        if field.visibility.as_deref() != Some("embedded") {
            return None;
        }
        let ty = field.field_type.as_deref()?.trim_start_matches('*');
        let selector = ty.split('[').next()?.trim();
        (!selector.is_empty()).then_some(selector)
    })
}

impl GraphBuilder {
    pub(crate) fn compose_go_method_sets(
        nodes: &[Node],
        edges: &mut Vec<Edge>,
        seen: &mut rustc_hash::FxHashSet<(Uuid, Uuid, EdgeType)>,
    ) {
        let go_path = |node: &Node| {
            node.file_path
                .as_deref()
                .is_some_and(|p| p.ends_with(".go"))
        };
        if !nodes
            .iter()
            .any(|n| n.node_type == NodeType::Interface && go_path(n))
        {
            return;
        }
        let mut builder = Self::new();
        builder.has_go_types = true;
        let mut files = FxHashMap::default();
        for node in nodes
            .iter()
            .filter(|n| n.node_type == NodeType::File && go_path(n))
        {
            let Some(path) = node.file_path.as_deref() else {
                continue;
            };
            let file = builder.intern_file(path);
            builder.index_import_file(path);
            builder
                .dispatch_policies
                .insert(file, DispatchPolicy::EmbeddingPromotion);
            if let Some(package) = node.get_property("go_package") {
                builder.register_package_namespace(path, package);
                builder.register_file_namespace(path, package.into());
            }
            // A saved GOPATH selection refers to the directory at discovery,
            // before merge namespaced the admitted file paths.
            if let Some(dir) = node.get_property("go_gopath_directory") {
                builder
                    .import_paths
                    .entry(format!("{dir}/"))
                    .or_default()
                    .push(file);
            }
            if let Some(import) = node.get_property("go_import_path") {
                if let Some(package) = node.get_property("go_package") {
                    builder.register_go_import_package(import, package);
                }
                builder
                    .import_paths
                    .entry(format!("{import}/"))
                    .or_default()
                    .push(file);
            }
            files.insert(node.id, file);
        }
        // Uses links carry exact imported directories for snapshots predating
        // the portable module-path key. One admitted file identifies its package.
        let mut imports = FxHashMap::default();
        for edge in edges.iter() {
            if edge.edge_type == EdgeType::Uses
                && let Some(&file) = files.get(&edge.to)
            {
                imports.entry(edge.from).or_insert(file);
            }
        }
        for node in nodes.iter().filter(|n| go_path(n)) {
            let Some(path) = node.file_path.as_deref() else {
                continue;
            };
            let ty = match node.node_type {
                NodeType::Struct => SymbolType::Struct,
                NodeType::Class => SymbolType::Class,
                NodeType::Interface => SymbolType::Interface,
                NodeType::TypeAlias => SymbolType::TypeAlias,
                NodeType::Import => SymbolType::Import,
                NodeType::Function if node.get_property("receiver_type").is_some() => {
                    SymbolType::Function
                }
                _ => continue,
            };
            let file = builder.intern_file(path);
            let identity = node
                .get_property("override_identity")
                .or_else(|| node.identity_discriminator());
            let mut symbol = Symbol {
                name: node.name.to_string(),
                start_byte: node.start_byte,
                end_byte: node.end_byte,
                symbol_type: ty,
                qualified_name: node.qualified_name.as_ref().map(ToString::to_string),
                language: Some("go".into()),
                override_identity: identity.map(Into::into),
                ..Default::default()
            };
            symbol.location.file = path.to_owned();
            match ty {
                SymbolType::Import => {
                    let Some(module) = node.qualified_name.as_deref() else {
                        continue;
                    };
                    let target = node
                        .get_property("go_resolved_directory")
                        .map(|dir| format!("{dir}/"))
                        .or_else(|| {
                            imports
                                .get(&node.id)
                                .and_then(|file| builder.file_str(*file))
                                .and_then(|path| Path::new(path).parent())
                                .map(|dir| format!("{}/", dir.display()))
                        })
                        .unwrap_or_else(|| format!("{module}/"));
                    symbol.import_binding = Some(Box::new(ImportBinding {
                        local: node.name.as_str().into(),
                        target: module.into(),
                        module: Some(module.into()),
                        target_file: Some(target.into()),
                        ..Default::default()
                    }));
                }
                SymbolType::Struct => {
                    if let Some(selectors) = node.get_property("go_embedded_selectors") {
                        builder.go_embedded_fields.extend(
                            selectors
                                .split('\u{1f}')
                                .map(|selector| (node.id, file, selector.into())),
                        );
                    }
                }
                SymbolType::TypeAlias => {
                    if node.get_property("dispatch_kind") == Some("class") {
                        symbol.dispatch_kind = Some(DispatchTypeKind::Class);
                    } else if let Some(rhs) = node
                        .get_property("override_identity")
                        .or_else(|| node.signature_text())
                    {
                        builder.go_aliases.push((node.id, file, rhs.into()));
                    }
                }
                SymbolType::Function => {
                    if node.get_property("interface_method") == Some("true") {
                        symbol.callable_role = Some(CallableRole::Declaration);
                    }
                    if let Some(condition) = node.get_property("go_build_constraint") {
                        builder
                            .go_structural
                            .add_conditional_method(node.id, condition);
                    }
                    if let Some(params) = node.get_property("go_receiver_parameters") {
                        let signature = CallableSignature {
                            owner_type_parameters: params
                                .split(',')
                                .map(|p| SignatureTypeParameter {
                                    name: p.into(),
                                    owner: "".into(),
                                    bounds: Vec::new(),
                                })
                                .collect(),
                            ..Default::default()
                        };
                        builder
                            .callable_signatures
                            .insert(node.id, Box::new(signature));
                    }
                }
                _ => {}
            }
            builder.symbol_files.insert(node.id, file);
            builder.node_types.insert(node.id, node.node_type);
            builder.index_native_import_facts(&symbol, SymbolNodeParts::from_node(node));
            if ty == SymbolType::Import
                && node.get_property("import_alias").is_some()
                && let Some(binding) = node
                    .start_byte
                    .and_then(|at| builder.source_imports.get_mut(&file)?.get_mut(&at))
            {
                binding.default_go_name = false;
            }
            builder.index_dispatch_symbol(&symbol, SymbolNodeParts::from_node(node), file);
        }
        for edge in edges.iter() {
            if edge.edge_type == EdgeType::Extends
                && builder.dispatch_type_kinds.contains_key(&edge.from)
                && builder.dispatch_type_kinds.contains_key(&edge.to)
            {
                builder
                    .override_resolver
                    .add_base(edge.from, edge.to, HeritageKind::Embedding);
            }
        }
        builder.visit_go_method_sets(|_, from, to, kind| {
            if seen.insert((from, to, kind)) {
                edges.push(Edge::new(from, to, kind));
            }
        });
    }
}

pub(super) fn persist_go_signature(
    node: &mut Node,
    go_build_constraint: Option<&str>,
    sig: Option<&CallableSignature>,
) {
    if let Some(condition) = go_build_constraint {
        node.properties
            .insert("go_build_constraint".into(), condition.to_owned());
    }
    if let Some(sig) = sig
        && !sig.owner_type_parameters.is_empty()
    {
        let cap: usize = sig
            .owner_type_parameters
            .iter()
            .map(|p| p.name.len() + 1)
            .sum();
        let mut names = String::with_capacity(cap);
        for (i, p) in sig.owner_type_parameters.iter().enumerate() {
            if i > 0 {
                names.push(',');
            }
            names.push_str(p.name.as_ref());
        }
        node.properties
            .insert("go_receiver_parameters".into(), names);
    }
}
