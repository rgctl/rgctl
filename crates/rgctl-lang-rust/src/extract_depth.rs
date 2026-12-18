//! Deep extraction: module graph, trait heritage, attributes, instantiates, references.

use rgctl_plugin_api::*;
use std::path::Path;
use tree_sitter::Node;

/// Maximum AST depth for iterative walks (rustc UI tests include ~2k nested `if`s).
pub const AST_MAX_DEPTH: usize = 2048;

/// Push children onto a depth-tagged stack (pre-order via LIFO + reverse iteration).
pub fn push_children<'a>(stack: &mut Vec<(Node<'a>, usize)>, node: Node<'a>, depth: usize) {
    let mut cursor = node.walk();
    let children: Vec<Node> = node.children(&mut cursor).collect();
    for child in children.into_iter().rev() {
        stack.push((child, depth + 1));
    }
}

/// `src/services/order.rs` → `services::order`
pub fn module_prefix_from_path(path: &Path) -> Option<String> {
    let path_str = path.to_string_lossy();
    let normalized = path_str.replace('\\', "/");
    let after = normalized
        .find("/src/")
        .map(|i| &normalized[i + 5..])
        .or_else(|| normalized.strip_prefix("src/"))?;
    let stem = after.strip_suffix(".rs")?;
    if stem.is_empty() || stem == "mod" || stem == "lib" {
        return None;
    }
    Some(stem.strip_suffix("/mod").unwrap_or(stem).replace('/', "::"))
}

pub fn qualify_with_module(prefix: Option<&str>, local: &str) -> String {
    match prefix {
        Some(p) if !p.is_empty() => format!("{p}::{local}"),
        _ => local.to_string(),
    }
}

pub fn rust_type_name(node: Node, source: &[u8]) -> Option<String> {
    let mut current = node;
    for _ in 0..AST_MAX_DEPTH {
        match current.kind() {
            "type_identifier" | "identifier" | "primitive_type" => {
                return current.utf8_text(source).ok().map(str::to_string);
            }
            "scoped_type_identifier" | "scoped_identifier" => {
                return current
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                    .map(str::to_string)
                    .or_else(|| {
                        current
                            .utf8_text(source)
                            .ok()
                            .map(|s| s.rsplit("::").next().unwrap_or(s).trim().to_string())
                    });
            }
            "generic_type" | "reference_type" | "pointer_type" | "tuple_type" => {
                current = current.child_by_field_name("type")?;
            }
            _ => return None,
        }
    }
    None
}

fn loc(node: Node, file: &str) -> SourceLocation {
    SourceLocation {
        file: file.to_string(),
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        start_column: node.start_position().column,
        end_column: node.end_position().column,
    }
}

fn push_relation(
    relations: &mut Vec<Relation>,
    from: &str,
    to: &str,
    relation_type: RelationType,
    location: SourceLocation,
    extra: serde_json::Value,
) {
    relations.push(Relation {
        from: from.to_string(),
        to: to.to_string(),
        relation_type,
        location,
        metadata: extra,
        to_qualified_hint: None,
        to_type_hint: None,
        ..Default::default()
    });
}

/// Walk `use_declaration` and emit `Import` symbols.
pub fn extract_use_symbols(node: Node, source: &[u8], file_path: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    let mut declarations = vec![(node, 0usize)];
    while let Some((declaration, depth)) = declarations.pop() {
        if depth > AST_MAX_DEPTH {
            continue;
        }
        if declaration.kind() != "use_declaration" {
            for child in declaration.named_children(&mut declaration.walk()) {
                declarations.push((child, depth + 1));
            }
            continue;
        }
        let (scope, current_module, inline_depth) =
            crate::semantics::import_context(declaration, source, file_path);
        let is_pub_use = {
            let mut c = declaration.walk();
            declaration
                .children(&mut c)
                .any(|ch| ch.kind() == "visibility_modifier")
        };
        let Some(argument) = declaration.child_by_field_name("argument") else {
            continue;
        };
        let mut pending = vec![(argument, String::new(), 0usize)];
        while let Some((clause, prefix, depth)) = pending.pop() {
            if depth > AST_MAX_DEPTH {
                continue;
            }
            match clause.kind() {
                "scoped_use_list" => {
                    let path = clause
                        .child_by_field_name("path")
                        .and_then(|path| use_path_text(path, source))
                        .unwrap_or_default();
                    let prefix = crate::semantics::join_import_path(&prefix, &path);
                    if let Some(list) = clause.child_by_field_name("list") {
                        pending.push((list, prefix, depth + 1));
                    }
                }
                "use_list" => {
                    for child in clause.named_children(&mut clause.walk()) {
                        pending.push((child, prefix.clone(), depth + 1));
                    }
                }
                "use_wildcard" => {
                    // Preserve the target module path on glob imports (e.g. `rgctl_pipeline::*`)
                    // so `find <crate> --type import` discovers wildcard imports too.
                    let wild_text = clause.utf8_text(source).ok().map(str::trim).unwrap_or("*");
                    let full_path = if wild_text == "*" {
                        if prefix.is_empty() {
                            "*".to_string()
                        } else {
                            format!("{prefix}::*")
                        }
                    } else {
                        crate::semantics::join_import_path(&prefix, wild_text)
                    };
                    let mut symbol = Symbol {
                        name: "*".into(),
                        symbol_type: SymbolType::Import,
                        qualified_name: Some(full_path.clone()),
                        location: loc(clause, file_path),
                        signature: Some(full_path.clone()),
                        language: Some(std::borrow::Cow::Borrowed("rust")),
                        metadata: serde_json::json!({"language": "rust", "module_path": full_path, "is_glob": true}),
                        ..Default::default()
                    };
                    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, clause, None);
                    out.push(symbol);
                }
                "use_as_clause"
                | "identifier"
                | "type_identifier"
                | "scoped_identifier"
                | "scoped_type_identifier"
                | "self"
                | "crate"
                | "super" => {
                    let path_node = if clause.kind() == "use_as_clause" {
                        clause.child_by_field_name("path")
                    } else {
                        Some(clause)
                    };
                    let Some(path) = path_node.and_then(|path| use_path_text(path, source)) else {
                        continue;
                    };
                    let original = crate::semantics::join_import_path(&prefix, &path);
                    let original = original.strip_suffix("::self").unwrap_or(&original);
                    let alias = clause
                        .child_by_field_name("alias")
                        .and_then(|name| name.utf8_text(source).ok())
                        .map(str::to_owned);
                    let local = alias
                        .as_deref()
                        .unwrap_or_else(|| original.rsplit("::").next().unwrap_or(original));
                    if local == "_" {
                        continue;
                    }
                    let mut symbol =
                        import_symbol(local, original, alias.clone(), clause, file_path);
                    let canonical =
                        crate::semantics::canonical_import_path(original, &current_module);
                    let (module, imported) = canonical
                        .rsplit_once("::")
                        .map_or((None, canonical.as_str()), |(module, name)| {
                            (Some(module), name)
                        });
                    let (steps, relative) = crate::semantics::parent_steps(original);
                    let (module, target_file) = if steps > inline_depth {
                        // Keep unresolved physical-file parent steps explicit.
                        // The graph must prove the parent through mod declarations.
                        let parent = "super::".repeat(steps - inline_depth);
                        let relative = crate::semantics::join_import_path(
                            parent.trim_end_matches("::"),
                            relative,
                        );
                        let module = relative
                            .rsplit_once("::")
                            .map(|(module, _)| module.to_owned().into_boxed_str());
                        (module, None)
                    } else {
                        (
                            module.map(Box::<str>::from),
                            (steps > 0).then(|| file_path.into()),
                        )
                    };
                    symbol.import_binding = Some(Box::new(rgctl_plugin_api::ImportBinding {
                        local: local.into(),
                        target: original.into(),
                        module,
                        target_file,
                        imported: Some(imported.into()),
                        exported: is_pub_use,
                        scope,
                        ..Default::default()
                    }));
                    out.push(symbol);
                }
                _ => {}
            }
        }
    }
    out
}

fn use_path_text(node: Node, source: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" | "type_identifier" => node.utf8_text(source).ok().map(str::to_string),
        "scoped_identifier" | "scoped_type_identifier" => node.utf8_text(source).ok().map(|s| {
            s.trim()
                .trim_end_matches("::{")
                .trim_end_matches('{')
                .to_string()
        }),
        _ => node.utf8_text(source).ok().map(str::to_string),
    }
}

fn import_symbol(
    binding: &str,
    module_path: &str,
    alias: Option<String>,
    node: Node,
    file_path: &str,
) -> Symbol {
    let name_node = node.child_by_field_name("alias").or_else(|| {
        if matches!(
            node.kind(),
            "identifier" | "type_identifier" | "scoped_identifier" | "scoped_type_identifier"
        ) {
            Some(node)
        } else {
            None
        }
    });
    let mut symbol = Symbol {
        name: binding.to_string(),
        symbol_type: SymbolType::Import,
        qualified_name: Some(module_path.to_string()),
        location: loc(node, file_path),
        signature: Some(module_path.to_string()),
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({
            "language": "rust",
            "module_path": module_path,
            "import_alias": alias,
        }),
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, name_node);
    symbol
}

pub fn extract_mod_symbol(node: Node, source: &[u8], file_path: &str) -> Option<Symbol> {
    let name = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(source).ok())
        .map(str::to_string)?;
    let mut symbol = Symbol {
        name: name.clone(),
        symbol_type: SymbolType::Module,
        qualified_name: Some(name),
        module_target: crate::semantics::module_target(node, source, file_path),
        location: loc(node, file_path),
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "rust", "mod_declaration": true }),
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
    Some(symbol)
}

pub fn extract_trait_symbols(
    node: Node,
    source: &[u8],
    file_path: &str,
    module_prefix: Option<&str>,
) -> Vec<Symbol> {
    let mut out = Vec::new();
    let name_node = node
        .child_by_field_name("name")
        .or_else(|| node.child(0).filter(|c| c.kind() == "type_identifier"))
        .or_else(|| {
            let mut c = node.walk();
            node.children(&mut c)
                .find(|ch| ch.kind() == "type_identifier")
        });
    let trait_name = name_node
        .and_then(|n| n.utf8_text(source).ok())
        .map(str::to_string);
    let Some(trait_name) = trait_name else {
        return out;
    };
    let qn = qualify_with_module(module_prefix, &trait_name);
    let mut symbol = Symbol {
        name: trait_name.clone(),
        symbol_type: SymbolType::Interface,
        qualified_name: Some(qn.clone()),
        location: loc(node, file_path),
        signature: None,
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "rust", "is_trait": true }),
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, name_node);
    out.push(symbol);

    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "function_signature_item" | "function_item" => {
                if let Some(method) = extract_trait_method(n, source, file_path, &trait_name, &qn) {
                    out.push(method);
                }
                continue;
            }
            "associated_type" => {
                if let Some(at) = extract_associated_type(n, source, file_path, Some(&qn)) {
                    out.push(at);
                }
                continue;
            }
            _ => {}
        }
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            stack.push(ch);
        }
    }
    out
}

/// `type Foo = Bar;` → [`SymbolType::TypeAlias`].
pub fn extract_type_item(node: Node, source: &[u8], file_path: &str) -> Option<Symbol> {
    let name = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(source).ok())
        .map(str::to_string)?;
    let aliased = node
        .child_by_field_name("type")
        .and_then(|n| n.utf8_text(source).ok())
        .map(|s| s.trim().to_string());
    let module_prefix = module_prefix_from_path(Path::new(file_path));
    let qn = qualify_with_module(module_prefix.as_deref(), &name);
    let mut meta = serde_json::json!({ "language": "rust", "kind": "type_item" });
    if let Some(ref ty) = aliased {
        meta["aliased_type"] = serde_json::Value::String(ty.clone());
    }
    let mut symbol = Symbol {
        name,
        symbol_type: SymbolType::TypeAlias,
        qualified_name: Some(qn),
        location: loc(node, file_path),
        signature: node.utf8_text(source).ok().map(|s| s.trim().to_string()),
        return_type: aliased,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: meta,
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
    Some(symbol)
}

/// `macro_rules! name { ... }` → [`SymbolType::Macro`].
pub fn extract_macro_definition(node: Node, source: &[u8], file_path: &str) -> Option<Symbol> {
    let name = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(source).ok())
        .map(str::to_string)?;
    let module_prefix = module_prefix_from_path(Path::new(file_path));
    let qn = qualify_with_module(module_prefix.as_deref(), &name);
    let mut symbol = Symbol {
        name,
        symbol_type: SymbolType::Macro,
        qualified_name: Some(qn),
        location: loc(node, file_path),
        signature: Some("macro_rules!".to_string()),
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({ "language": "rust", "kind": "macro_definition" }),
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
    Some(symbol)
}

/// `extern crate foo;` / `extern crate foo as bar;` → Import symbol.
pub fn extract_extern_crate(node: Node, source: &[u8], file_path: &str) -> Option<Symbol> {
    if node.kind() != "extern_crate_declaration" {
        return None;
    }
    let name = node
        .child_by_field_name("name")
        .or_else(|| {
            let mut c = node.walk();
            node.children(&mut c)
                .find(|ch| matches!(ch.kind(), "identifier" | "crate"))
        })
        .and_then(|n| n.utf8_text(source).ok())
        .map(str::to_string)?;
    let alias = node
        .child_by_field_name("alias")
        .and_then(|n| n.utf8_text(source).ok())
        .map(str::to_string);
    let binding = alias.clone().unwrap_or_else(|| name.clone());
    let mut meta = serde_json::json!({
        "language": "rust",
        "kind": "extern_crate_declaration",
        "module_path": name,
    });
    if let Some(a) = alias {
        meta["alias"] = serde_json::Value::String(a);
    }
    let mut symbol = Symbol {
        name: binding.clone(),
        symbol_type: SymbolType::Import,
        qualified_name: Some(binding),
        location: loc(node, file_path),
        signature: node.utf8_text(source).ok().map(|s| s.trim().to_string()),
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: meta,
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
    Some(symbol)
}

/// `const NAME: T = ...;` and `static [mut] NAME: T = ...;` → [`SymbolType::Variable`].
pub fn extract_const_or_static_item(
    node: Node,
    source: &[u8],
    file_path: &str,
    owner_qn: Option<&str>,
) -> Option<Symbol> {
    let name_node = node.child_by_field_name("name")?;
    let name = name_node.utf8_text(source).ok()?.trim().to_string();
    if name.is_empty() || name == "_" {
        return None;
    }

    let mut modifiers = Vec::new();
    let mut visibility = SymbolVisibility::Private;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "visibility_modifier" => {
                if let Ok(vis_text) = child.utf8_text(source) {
                    let vis_trim = vis_text.trim();
                    modifiers.push(vis_trim.to_string());
                    visibility = if vis_trim == "pub" {
                        SymbolVisibility::Public
                    } else if vis_trim.starts_with("pub(") {
                        SymbolVisibility::Internal
                    } else {
                        SymbolVisibility::Private
                    };
                }
            }
            "mutable_specifier" => {
                modifiers.push("mut".to_string());
            }
            _ => {}
        }
    }
    if node.kind() == "const_item" {
        modifiers.push("const".to_string());
    } else if node.kind() == "static_item" {
        modifiers.push("static".to_string());
    }

    let return_type = node
        .child_by_field_name("type")
        .and_then(|n| n.utf8_text(source).ok())
        .map(|s| s.trim().to_string());
    let signature = node
        .utf8_text(source)
        .ok()
        .map(|s| s.lines().next().unwrap_or(s).trim().to_string());

    let qn = match owner_qn {
        Some(owner) if !owner.is_empty() => format!("{owner}::{name}"),
        _ => {
            let module_prefix = module_prefix_from_path(Path::new(file_path));
            qualify_with_module(module_prefix.as_deref(), &name)
        }
    };

    let mut symbol = Symbol {
        name,
        symbol_type: SymbolType::Variable,
        qualified_name: Some(qn),
        location: loc(node, file_path),
        signature,
        return_type,
        parameters: vec![],
        fields: vec![],
        modifiers,
        documentation: None,
        language: Some(std::borrow::Cow::Borrowed("rust")),
        visibility,
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, Some(name_node));
    Some(symbol)
}

/// Trait / impl associated type (`type Item;`).
pub fn extract_associated_type(
    node: Node,
    source: &[u8],
    file_path: &str,
    owner_qn: Option<&str>,
) -> Option<Symbol> {
    let name = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(source).ok())
        .map(str::to_string)?;
    let qn = match owner_qn {
        Some(owner) => format!("{owner}::{name}"),
        None => {
            let module_prefix = module_prefix_from_path(Path::new(file_path));
            qualify_with_module(module_prefix.as_deref(), &name)
        }
    };
    let mut symbol = Symbol {
        name,
        symbol_type: SymbolType::TypeAlias,
        qualified_name: Some(qn),
        location: loc(node, file_path),
        signature: node.utf8_text(source).ok().map(|s| s.trim().to_string()),
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({
            "language": "rust",
            "kind": "associated_type",
            "associated": true,
        }),
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
    Some(symbol)
}

/// Standalone enum variant symbol (`Status::Active`).
pub fn extract_enum_variant_symbol(
    node: Node,
    source: &[u8],
    file_path: &str,
    enum_name: &str,
    enum_qn: &str,
) -> Option<Symbol> {
    let name = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(source).ok())
        .map(str::to_string)?;
    let mut symbol = Symbol {
        name: name.clone(),
        symbol_type: SymbolType::Variable,
        qualified_name: Some(format!("{enum_qn}::{name}")),
        location: loc(node, file_path),
        signature: None,
        return_type: Some(enum_name.to_string()),
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({
            "language": "rust",
            "kind": "enum_variant",
            "enum": enum_name,
            "is_enum_variant": true,
        }),
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
    Some(symbol)
}

fn extract_trait_method(
    node: Node,
    source: &[u8],
    file_path: &str,
    trait_name: &str,
    trait_qn: &str,
) -> Option<Symbol> {
    let name = node
        .child_by_field_name("name")
        .or_else(|| {
            let mut c = node.walk();
            node.children(&mut c).find(|ch| ch.kind() == "identifier")
        })
        .and_then(|n| n.utf8_text(source).ok())
        .map(str::to_string)?;
    let mut symbol = Symbol {
        name: name.clone(),
        symbol_type: SymbolType::Function,
        qualified_name: Some(format!("{trait_qn}::{name}")),
        location: loc(node, file_path),
        signature: node
            .utf8_text(source)
            .ok()
            .map(|s| s.lines().next().unwrap_or(s).trim().to_string()),
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        documentation: None,
        metadata: serde_json::json!({
            "language": "rust",
            "trait_method": true,
            "receiver_type": trait_name,
        }),
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
    symbol = rgctl_plugin_helpers::callable_identity::symbol(
        symbol,
        node,
        source,
        rgctl_plugin_helpers::callable_identity::Policy::Rust,
    );
    Some(symbol)
}

pub fn emit_impl_relations(
    node: Node,
    source: &[u8],
    file_path: &str,
    symbols: &[Symbol],
    relations: &mut Vec<Relation>,
) {
    if node.kind() != "impl_item" {
        return;
    }
    let type_name = node
        .child_by_field_name("type")
        .and_then(|n| rust_type_name(n, source));
    let Some(type_name) = type_name else {
        return;
    };
    let trait_name = node
        .child_by_field_name("trait")
        .and_then(|n| rust_type_name(n, source));
    let Some(trait_name) = trait_name else {
        return;
    };
    let from = symbols
        .iter()
        .find(|s| {
            matches!(s.symbol_type, SymbolType::Struct | SymbolType::Enum) && s.name == type_name
        })
        .and_then(|s| s.qualified_name.clone())
        .unwrap_or(type_name);
    push_relation(
        relations,
        &from,
        &trait_name,
        RelationType::Implements,
        loc(node, file_path),
        serde_json::json!({ "language": "rust" }),
    );
}

pub fn emit_item_attributes(
    item: Node,
    owner: &str,
    source: &[u8],
    file_path: &str,
    relations: &mut Vec<Relation>,
) {
    // Outer attributes are often siblings before the item (not children).
    let mut sib = Some(item);
    while let Some(node) = sib {
        if node.kind() == "attribute_item" {
            push_attribute_relation(node, owner, source, file_path, relations);
        } else if node != item
            && !matches!(
                node.kind(),
                "line_comment" | "block_comment" | "inner_attribute_item"
            )
        {
            break;
        }
        sib = node.prev_sibling();
    }

    let mut stack = vec![item];
    while let Some(n) = stack.pop() {
        if n != item && n.kind() == "attribute_item" {
            push_attribute_relation(n, owner, source, file_path, relations);
        }
        if n != item
            && matches!(
                n.kind(),
                "function_item" | "struct_item" | "enum_item" | "impl_item" | "trait_item"
            )
        {
            continue;
        }
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            stack.push(ch);
        }
    }
}

fn push_attribute_relation(
    attr_item: Node,
    owner: &str,
    source: &[u8],
    file_path: &str,
    relations: &mut Vec<Relation>,
) {
    if let Some(attr_name) = attribute_path(attr_item, source) {
        let args = attribute_args_text(attr_item, source);
        let mut meta = serde_json::json!({ "language": "rust" });
        if let Some(a) = args {
            meta["arguments"] = serde_json::Value::String(a);
        }
        push_relation(
            relations,
            owner,
            &attr_name,
            RelationType::AnnotatedWith,
            loc(attr_item, file_path),
            meta,
        );
    }
}

fn attribute_path(attr_item: Node, source: &[u8]) -> Option<String> {
    let mut stack = vec![attr_item];
    while let Some(n) = stack.pop() {
        if n.kind() == "attribute" {
            if let Some(path) = n.child_by_field_name("name") {
                return Some(attribute_path_text(path, source));
            }
            let mut c = n.walk();
            for ch in n.children(&mut c) {
                if matches!(ch.kind(), "identifier" | "scoped_identifier") {
                    return Some(attribute_path_text(ch, source));
                }
            }
        }
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            stack.push(ch);
        }
    }
    None
}

fn attribute_path_text(node: Node, source: &[u8]) -> String {
    match node.kind() {
        "identifier" => node
            .utf8_text(source)
            .map(|s| s.to_string())
            .unwrap_or_default(),
        "scoped_identifier" => node
            .utf8_text(source)
            .ok()
            .map(|s| s.to_string())
            .unwrap_or_default(),
        _ => {
            if let Some(id) = node.child_by_field_name("name") {
                return attribute_path_text(id, source);
            }
            node.utf8_text(source)
                .map(|s| s.to_string())
                .unwrap_or_default()
        }
    }
}

fn attribute_args_text(attr_item: Node, source: &[u8]) -> Option<String> {
    let text = attr_item.utf8_text(source).ok()?;
    let inner = text
        .trim_start_matches('#')
        .trim_start_matches('[')
        .trim_end_matches(']');
    Some(inner.to_string())
}

/// Borrowed per-file context shared across single-pass `visit_depth_relation_node` calls.
pub struct DepthRelationCtx<'a, 't> {
    pub file: &'a str,
    pub module_prefix: Option<&'a str>,
    pub type_ref_stack: &'a mut Vec<(Node<'t>, usize)>,
}

/// Emit depth relations for one CST node.
///
/// When `from_fn` is `Some`, it is used for Instantiates/References (single-pass
/// `ScopeStack` path). When `None`, falls back to a line-range scan of `symbols`.
pub fn visit_depth_relation_node<'a>(
    node: Node<'a>,
    source: &[u8],
    symbols: &[Symbol],
    from_fn: Option<&str>,
    current_type_owner: Option<&str>,
    ctx: &mut DepthRelationCtx<'_, 'a>,
    relations: &mut Vec<Relation>,
) {
    let file = ctx.file;
    let module_prefix = ctx.module_prefix;
    let type_ref_stack = &mut *ctx.type_ref_stack;
    let kind = node.kind();
    // Fast bail-out for AST nodes that do not emit depth relations
    // (avoids per-node `String` cloning or symbol scans).
    if !matches!(
        kind,
        "impl_item"
            | "struct_item"
            | "enum_item"
            | "trait_item"
            | "function_item"
            | "struct_expression"
            | "let_declaration"
            | "field_declaration"
            | "const_item"
            | "static_item"
            | "type_item"
            | "call_expression"
            | "macro_invocation"
            | "field_expression"
            | "scoped_identifier"
    ) {
        return;
    }

    if kind == "impl_item" {
        emit_impl_relations(node, source, file, symbols, relations);
    }

    if matches!(
        kind,
        "struct_item" | "enum_item" | "function_item" | "impl_item" | "trait_item"
    ) && let Some(owner) = item_owner_name(node, source, symbols)
    {
        emit_item_attributes(node, &owner, source, file, relations);
    }

    let resolve_from = || -> Option<std::borrow::Cow<'_, str>> {
        if let Some(f) = from_fn {
            return Some(std::borrow::Cow::Borrowed(f));
        }
        enclosing_function_name(node, symbols).map(std::borrow::Cow::Owned)
    };

    match kind {
        "struct_expression" => {
            if let Some(from) = resolve_from()
                && let Some(name_node) = node.child_by_field_name("name")
                && let Some(ty) = rust_type_name(name_node, source)
            {
                push_relation(
                    relations,
                    from.as_ref(),
                    &ty,
                    RelationType::Instantiates,
                    loc(node, file),
                    serde_json::json!({ "language": "rust" }),
                );
                let hint = name_node
                    .utf8_text(source)
                    .ok()
                    .map(|s| s.trim().trim_start_matches("::"))
                    .filter(|s| s.contains("::"))
                    .map(|s| {
                        let current_module = if s.starts_with("self::") || s.starts_with("super::")
                        {
                            module_prefix.unwrap_or("")
                        } else {
                            ""
                        };
                        crate::semantics::canonical_import_path(s, current_module)
                    });
                relations.push(Relation {
                    from: from.into_owned(),
                    to: ty,
                    relation_type: RelationType::References,
                    location: loc(node, file),
                    language: Some(std::borrow::Cow::Borrowed("rust")),
                    to_qualified_hint: hint,
                    ..Default::default()
                });
            }
        }
        "function_item" => {
            let line = node.start_position().row + 1;
            let owner = from_fn.or_else(|| {
                symbols
                    .iter()
                    .rev()
                    .take(8)
                    .find(|s| {
                        s.location.start_line == line
                            && matches!(s.symbol_type, SymbolType::Function | SymbolType::Method)
                    })
                    .map(|s| s.qualified_name.as_deref().unwrap_or(s.name.as_str()))
            });
            if let Some(owner) = owner {
                if let Some(params) = node.child_by_field_name("parameters") {
                    let mut c = params.walk();
                    for param in params.children(&mut c) {
                        if param.kind() == "parameter"
                            && let Some(ty_node) = param.child_by_field_name("type")
                        {
                            emit_type_annotation_refs(
                                ty_node,
                                owner,
                                source,
                                file,
                                module_prefix,
                                type_ref_stack,
                                relations,
                            );
                        }
                    }
                }
                if let Some(ret) = node.child_by_field_name("return_type") {
                    emit_type_annotation_refs(
                        ret,
                        owner,
                        source,
                        file,
                        module_prefix,
                        type_ref_stack,
                        relations,
                    );
                }
            }
        }
        "let_declaration" => {
            if let Some(ty_node) = node.child_by_field_name("type")
                && let Some(from) = resolve_from()
            {
                emit_type_annotation_refs(
                    ty_node,
                    from.as_ref(),
                    source,
                    file,
                    module_prefix,
                    type_ref_stack,
                    relations,
                );
            }
        }
        "field_declaration" => {
            if let Some(ty_node) = node.child_by_field_name("type") {
                let owner = current_type_owner
                    .map(std::borrow::Cow::Borrowed)
                    .or_else(|| {
                        enclosing_type_owner_name(node, source, symbols)
                            .map(std::borrow::Cow::Owned)
                    });
                if let Some(owner) = owner {
                    emit_type_annotation_refs(
                        ty_node,
                        owner.as_ref(),
                        source,
                        file,
                        module_prefix,
                        type_ref_stack,
                        relations,
                    );
                }
            }
        }
        "const_item" | "static_item" | "type_item" => {
            if let Some(ty_node) = node.child_by_field_name("type")
                && let Some(owner) = item_or_const_owner_name(node, source, symbols)
            {
                emit_type_annotation_refs(
                    ty_node,
                    owner.as_ref(),
                    source,
                    file,
                    module_prefix,
                    type_ref_stack,
                    relations,
                );
            }
        }
        "call_expression" | "macro_invocation" => {
            if let Some(ty) = instantiates_from_call(node, source)
                && let Some(from) = resolve_from()
            {
                push_relation(
                    relations,
                    from.as_ref(),
                    &ty,
                    RelationType::Instantiates,
                    loc(node, file),
                    serde_json::json!({ "language": "rust" }),
                );
            }
        }
        "field_expression" => {
            if !is_assignment_lhs(node)
                && let Some(field) = node
                    .child_by_field_name("field")
                    .and_then(|n| n.utf8_text(source).ok())
                && let Some(from) = resolve_from()
            {
                push_relation(
                    relations,
                    from.as_ref(),
                    field,
                    RelationType::References,
                    loc(node, file),
                    serde_json::json!({ "language": "rust" }),
                );
            }
        }
        "scoped_identifier" => {
            if should_emit_scoped_identifier_ref(node)
                && let Some(name) = node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                    .filter(|s| !s.is_empty())
                && let Ok(full_raw) = node.utf8_text(source)
                && let Some(from) = resolve_from()
            {
                let full_raw = full_raw.trim();
                let current_module =
                    if full_raw.starts_with("self::") || full_raw.starts_with("super::") {
                        module_prefix.unwrap_or("")
                    } else {
                        ""
                    };
                let canonical = crate::semantics::canonical_import_path(full_raw, current_module);
                relations.push(Relation {
                    from: from.into_owned(),
                    to: name.to_string(),
                    relation_type: RelationType::References,
                    location: loc(node, file),
                    language: Some(std::borrow::Cow::Borrowed("rust")),
                    to_qualified_hint: Some(canonical),
                    to_type_hint: None,
                    ..Default::default()
                });
            }
        }
        _ => {}
    }
}

/// Iteratively extract non-stdlib type references from a Rust type annotation node
/// (handling references `&T`, generics `Result<Foo, Bar>`, tuples, arrays, and scoped paths).
fn emit_type_annotation_refs<'a>(
    root: Node<'a>,
    owner: &str,
    source: &[u8],
    file: &str,
    module_prefix: Option<&str>,
    stack: &mut Vec<(Node<'a>, usize)>,
    relations: &mut Vec<Relation>,
) {
    if matches!(
        root.kind(),
        "primitive_type" | "lifetime" | "unit_type" | "never_type"
    ) {
        return;
    }
    stack.clear();
    stack.push((root, 0usize));
    while let Some((cur, depth)) = stack.pop() {
        if depth > 64 {
            continue;
        }
        match cur.kind() {
            "type_identifier" => {
                if let Ok(name) = cur.utf8_text(source) {
                    let name = name.trim();
                    if is_user_rust_type_ref(name) {
                        relations.push(Relation {
                            from: owner.to_string(),
                            to: name.to_string(),
                            relation_type: RelationType::References,
                            location: loc(cur, file),
                            language: Some(std::borrow::Cow::Borrowed("rust")),
                            ..Default::default()
                        });
                    }
                }
            }
            "scoped_type_identifier" => {
                if let Ok(full_raw) = cur.utf8_text(source) {
                    let full_raw = full_raw.trim();
                    let leaf = cur
                        .child_by_field_name("name")
                        .and_then(|n| n.utf8_text(source).ok())
                        .map(str::trim)
                        .unwrap_or_else(|| full_raw.rsplit("::").next().unwrap_or(full_raw));
                    if is_user_rust_type_ref(leaf) {
                        let current_module =
                            if full_raw.starts_with("self::") || full_raw.starts_with("super::") {
                                module_prefix.unwrap_or("")
                            } else {
                                ""
                            };
                        let canonical =
                            crate::semantics::canonical_import_path(full_raw, current_module);
                        relations.push(Relation {
                            from: owner.to_string(),
                            to: leaf.to_string(),
                            relation_type: RelationType::References,
                            location: loc(cur, file),
                            language: Some(std::borrow::Cow::Borrowed("rust")),
                            to_qualified_hint: Some(canonical),
                            ..Default::default()
                        });
                    }
                }
            }
            "generic_type" => {
                if let Some(ty) = cur.child_by_field_name("type") {
                    stack.push((ty, depth + 1));
                }
                if let Some(args) = cur.child_by_field_name("type_arguments") {
                    let mut c = args.walk();
                    for ch in args.named_children(&mut c) {
                        stack.push((ch, depth + 1));
                    }
                }
            }
            "primitive_type" | "lifetime" | "unit_type" | "never_type" => {}
            _ => {
                let mut c = cur.walk();
                for ch in cur.named_children(&mut c) {
                    stack.push((ch, depth + 1));
                }
            }
        }
    }
}

fn is_user_rust_type_ref(name: &str) -> bool {
    if name.is_empty()
        || !name.starts_with(|c: char| c.is_ascii_uppercase())
        || name == "Self"
        || name.len() == 1
    {
        return false;
    }
    !matches!(
        name,
        "String"
            | "Vec"
            | "Option"
            | "Result"
            | "Box"
            | "Arc"
            | "Rc"
            | "HashMap"
            | "HashSet"
            | "BTreeMap"
            | "BTreeSet"
            | "VecDeque"
            | "Path"
            | "PathBuf"
            | "OsStr"
            | "OsString"
            | "Cow"
            | "Cell"
            | "RefCell"
            | "Mutex"
            | "RwLock"
            | "OnceLock"
            | "Pin"
            | "PhantomData"
            | "Duration"
            | "Instant"
            | "File"
            | "Send"
            | "Sync"
            | "Sized"
            | "Unpin"
            | "Copy"
            | "Clone"
            | "Debug"
            | "Display"
            | "Default"
            | "PartialEq"
            | "Eq"
            | "PartialOrd"
            | "Ord"
            | "Hash"
            | "Drop"
            | "From"
            | "Into"
            | "TryFrom"
            | "TryInto"
            | "AsRef"
            | "AsMut"
            | "Deref"
            | "DerefMut"
            | "Iterator"
            | "IntoIterator"
            | "Fn"
            | "FnMut"
            | "FnOnce"
            | "Future"
    )
}

fn enclosing_type_owner_name(node: Node, source: &[u8], symbols: &[Symbol]) -> Option<String> {
    let mut parent = node.parent();
    for _ in 0..16 {
        let Some(anc) = parent else { break };
        if matches!(anc.kind(), "struct_item" | "enum_item" | "union_item") {
            return item_owner_name(anc, source, symbols);
        }
        parent = anc.parent();
    }
    None
}

fn item_or_const_owner_name<'a>(
    node: Node,
    source: &'a [u8],
    symbols: &'a [Symbol],
) -> Option<std::borrow::Cow<'a, str>> {
    let line = node.start_position().row + 1;
    // In single-pass extraction the symbol for this item was just pushed; bound tail scan to O(1).
    if let Some(sym) = symbols.iter().rev().take(8).find(|s| {
        s.location.start_line == line
            && matches!(s.symbol_type, SymbolType::Variable | SymbolType::TypeAlias)
    }) {
        return Some(std::borrow::Cow::Borrowed(
            sym.qualified_name.as_deref().unwrap_or(sym.name.as_str()),
        ));
    }
    node.child_by_field_name("name")
        .and_then(|n| n.utf8_text(source).ok())
        .map(std::borrow::Cow::Borrowed)
}

/// True when a `scoped_identifier` is an outermost value/path expression (constant,
/// static, enum variant, or function reference) rather than a call callee, import, or attribute.
fn should_emit_scoped_identifier_ref(node: Node) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        // Only emit on the outermost scoped_identifier, not inner path prefixes.
        "scoped_identifier"
        | "scoped_type_identifier"
        | "use_declaration"
        | "scoped_use_list"
        | "use_list"
        | "use_as_clause"
        | "use_wildcard"
        | "attribute"
        | "meta_item"
        | "struct_expression" => false,
        "call_expression" | "generic_function" => !parent
            .child_by_field_name("function")
            .is_some_and(|f| f.id() == node.id()),
        "macro_invocation" => !parent
            .child_by_field_name("macro")
            .is_some_and(|m| m.id() == node.id()),
        _ => true,
    }
}

#[cfg(test)]
pub fn walk_depth_relations(
    root: Node,
    source: &[u8],
    file_path: &Path,
    symbols: &[Symbol],
    relations: &mut Vec<Relation>,
) {
    let (file, mp) = (
        file_path.to_string_lossy(),
        module_prefix_from_path(file_path),
    );
    let (mut stack, mut type_ref_stack) = (vec![(root, 0usize)], Vec::new());
    let mut ctx = DepthRelationCtx {
        file: &file,
        module_prefix: mp.as_deref(),
        type_ref_stack: &mut type_ref_stack,
    };
    while let Some((node, depth)) = stack.pop() {
        if depth > AST_MAX_DEPTH {
            continue;
        }
        visit_depth_relation_node(node, source, symbols, None, None, &mut ctx, relations);
        push_children(&mut stack, node, depth);
    }
}

fn item_owner_name(node: Node, source: &[u8], symbols: &[Symbol]) -> Option<String> {
    let line = node.start_position().row + 1;
    if let Some(sym) = symbols.iter().find(|s| {
        s.location.start_line == line
            && matches!(
                s.symbol_type,
                SymbolType::Function
                    | SymbolType::Struct
                    | SymbolType::Enum
                    | SymbolType::Interface
            )
    }) {
        return sym
            .qualified_name
            .clone()
            .or_else(|| Some(sym.name.clone()));
    }
    match node.kind() {
        "struct_item" | "enum_item" => node
            .child_by_field_name("name")
            .or_else(|| {
                let mut c = node.walk();
                node.children(&mut c)
                    .find(|ch| ch.kind() == "type_identifier")
            })
            .and_then(|n| n.utf8_text(source).ok())
            .map(str::to_string),
        "function_item" => node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(source).ok())
            .map(str::to_string),
        "trait_item" => node
            .child_by_field_name("name")
            .or_else(|| {
                let mut c = node.walk();
                node.children(&mut c)
                    .find(|ch| ch.kind() == "type_identifier")
            })
            .and_then(|n| n.utf8_text(source).ok())
            .map(str::to_string),
        "impl_item" => node
            .child_by_field_name("type")
            .and_then(|n| rust_type_name(n, source)),
        _ => None,
    }
}

fn enclosing_function_name(node: Node, symbols: &[Symbol]) -> Option<String> {
    let line = node.start_position().row + 1;
    symbols
        .iter()
        .filter(|s| s.symbol_type == SymbolType::Function)
        .filter(|s| line >= s.location.start_line && line <= s.location.end_line)
        .min_by_key(|s| s.location.end_line - s.location.start_line)
        .map(|s| s.qualified_name.clone().unwrap_or_else(|| s.name.clone()))
}

fn instantiates_from_call(node: Node, source: &[u8]) -> Option<String> {
    let func = node
        .child_by_field_name("function")
        .or_else(|| node.child_by_field_name("macro"))?;
    match func.kind() {
        "scoped_identifier" | "scoped_type_identifier" => {
            let path = func
                .child_by_field_name("path")
                .and_then(|n| rust_type_name(n, source));
            let name = func
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(source).ok())
                .map(str::to_string);
            match (path.as_deref(), name.as_deref()) {
                (Some(p), Some("new") | Some("default")) => Some(p.to_string()),
                (None, Some("default")) => None,
                (Some(p), _) => Some(p.to_string()),
                _ => None,
            }
        }
        "identifier" => {
            let name = func.utf8_text(source).ok()?;
            if name == "default" {
                None
            } else {
                Some(name.to_string())
            }
        }
        _ => rust_type_name(func, source),
    }
}

fn is_assignment_lhs(node: Node) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() == "assignment_expression" || parent.kind() == "compound_assignment_expr" {
        return parent
            .child_by_field_name("left")
            .is_some_and(|l| l.id() == node.id());
    }
    false
}
#[cfg(test)]
mod tests {
    use super::*;
    use tree_sitter::Parser;

    fn parse(source: &str) -> tree_sitter::Tree {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        parser.parse(source, None).unwrap()
    }

    #[test]
    fn module_prefix_from_src_path() {
        let p = Path::new("/app/src/services/order.rs");
        assert_eq!(
            module_prefix_from_path(p).as_deref(),
            Some("services::order")
        );
    }

    #[test]
    fn use_declaration_imports() {
        let src = "use crate::services::order;\nuse uuid::Uuid as Id;";
        let tree = parse(src);
        let imports = extract_use_symbols(tree.root_node(), src.as_bytes(), "lib.rs");
        assert!(imports.len() >= 2, "{imports:?}");
        assert!(imports.iter().any(|i| i.name == "order"));
        assert!(imports.iter().any(|i| i.name == "Id"));
    }

    #[test]
    fn impl_trait_emits_implements() {
        let src = "impl Default for Foo {}";
        let tree = parse(src);
        let mut rels = Vec::new();
        walk_depth_relations(
            tree.root_node(),
            src.as_bytes(),
            Path::new("t.rs"),
            &[],
            &mut rels,
        );
        assert!(
            rels.iter().any(|r| {
                r.relation_type == RelationType::Implements && r.from == "Foo" && r.to == "Default"
            }),
            "{rels:?}"
        );
    }

    #[test]
    fn derive_emits_annotated_with() {
        let src = "#[derive(Debug, Serialize)]\nstruct Dto { x: i32 }";
        let tree = parse(src);
        let symbols = vec![Symbol {
            name: "Dto".to_string(),
            symbol_type: SymbolType::Struct,
            qualified_name: Some("Dto".to_string()),
            location: SourceLocation {
                file: "t.rs".into(),
                start_line: 2,
                end_line: 2,
                start_column: 0,
                end_column: 0,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({}),
            ..Default::default()
        }];
        let mut rels = Vec::new();
        walk_depth_relations(
            tree.root_node(),
            src.as_bytes(),
            Path::new("t.rs"),
            &symbols,
            &mut rels,
        );
        assert!(
            rels.iter()
                .any(|r| r.relation_type == RelationType::AnnotatedWith && r.to.contains("derive")),
            "{rels:?}"
        );
    }
}
