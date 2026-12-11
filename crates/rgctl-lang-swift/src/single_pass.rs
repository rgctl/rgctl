//! Single-pass AST extraction for Swift (`ScopeStack` + `KindDispatchTable`).

use crate::plugin::SwiftPlugin;
use rgctl_plugin_api::*;
use rgctl_plugin_api::{Error, Result};
use rgctl_plugin_helpers::{
    declaration_header_signature, extract_name_from_node, node_to_location, record_call_site_spans,
    record_symbol_spans_from_source,
};
use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::Node;

const MANIFEST_JSON: &str = include_str!("../swift-ast-coverage.json");

/// Plugin-handled AST kinds (source of truth for declared_ast_handlers).
///
/// Note: tree-sitter-swift folds `struct`/`enum`/`extension` into `class_declaration`
/// (keyword child). Return/break/continue/throw share `control_transfer_statement`.
const HANDLED_KINDS: &[(&str, HandlerMask)] = &[
    ("additive_expression", HandlerMask::CFG_STMT),
    ("as_expression", HandlerMask::CFG_STMT),
    ("associatedtype_declaration", HandlerMask::SYMBOL),
    ("attribute", HandlerMask::RELATION),
    ("await_expression", HandlerMask::CFG_STMT),
    ("call_expression", HandlerMask::RELATION),
    ("catch_block", HandlerMask::CFG_STMT),
    ("class_declaration", HandlerMask::SYMBOL),
    ("comparison_expression", HandlerMask::CFG_STMT),
    ("conjunction_expression", HandlerMask::CFG_STMT),
    ("control_transfer_statement", HandlerMask::CFG_STMT),
    ("deinit_declaration", HandlerMask::SYMBOL),
    ("disjunction_expression", HandlerMask::CFG_STMT),
    ("do_statement", HandlerMask::CFG_STMT),
    ("enum_entry", HandlerMask::SYMBOL),
    ("equality_expression", HandlerMask::CFG_STMT),
    ("for_statement", HandlerMask::CFG_STMT),
    ("function_body", HandlerMask::CFG_STMT),
    ("function_declaration", HandlerMask::SYMBOL),
    ("guard_statement", HandlerMask::CFG_STMT),
    ("if_statement", HandlerMask::CFG_STMT),
    ("import_declaration", HandlerMask::RELATION),
    ("inheritance_specifier", HandlerMask::RELATION),
    ("init_declaration", HandlerMask::SYMBOL),
    ("lambda_literal", HandlerMask::SYMBOL),
    ("navigation_expression", HandlerMask::RELATION),
    ("property_declaration", HandlerMask::SYMBOL),
    ("protocol_declaration", HandlerMask::SYMBOL),
    ("protocol_function_declaration", HandlerMask::SYMBOL),
    ("protocol_property_declaration", HandlerMask::SYMBOL),
    ("range_expression", HandlerMask::CFG_STMT),
    ("repeat_while_statement", HandlerMask::CFG_STMT),
    ("subscript_declaration", HandlerMask::SYMBOL),
    ("switch_statement", HandlerMask::CFG_STMT),
    ("ternary_expression", HandlerMask::CFG_STMT),
    ("try_expression", HandlerMask::CFG_STMT),
    ("typealias_declaration", HandlerMask::SYMBOL),
    ("while_statement", HandlerMask::CFG_STMT),
];

const SWIFT_CALL_KINDS: &[&str] = &["call_expression"];
const AST_MAX_DEPTH: usize = 2048;

static HANDLERS: OnceLock<AstHandlerTable> = OnceLock::new();
static DISPATCH: OnceLock<KindDispatchTable> = OnceLock::new();

fn swift_grammar() -> tree_sitter::Language {
    tree_sitter_swift::LANGUAGE.into()
}

/// Process-wide AST handler table (coverage sync + introspection).
pub fn swift_ast_handlers() -> &'static AstHandlerTable {
    HANDLERS.get_or_init(|| handler_table_from_kinds(&swift_grammar(), HANDLED_KINDS))
}

fn swift_dispatch() -> &'static KindDispatchTable {
    DISPATCH.get_or_init(|| dispatch_table_from_manifest(&swift_grammar(), MANIFEST_JSON))
}

struct PendingCall<'a> {
    node: Node<'a>,
    from_symbol_idx: usize,
    lexical_owner: Option<Box<str>>,
}

enum Visit<'a> {
    Pre(Node<'a>, usize),
    LeaveScope,
    LeaveGuard,
}

fn class_decl_symbol_type(node: Node) -> (SymbolType, &'static str) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "struct" => return (SymbolType::Struct, "struct"),
            "enum" => return (SymbolType::Enum, "enum"),
            "extension" => return (SymbolType::Class, "extension"),
            "class" => return (SymbolType::Class, "class"),
            "actor" => return (SymbolType::Class, "actor"),
            _ => {}
        }
    }
    (SymbolType::Class, "class")
}

/// Typed visibility from a Swift declaration's `modifiers > visibility_modifier`
/// child (`public`/`open` → Public, `private`/`fileprivate` → Private,
/// `internal` → Internal). Unqualified declarations default to `internal`
/// (Swift's module-internal default). Zero allocation — text comparison only.
fn swift_declaration_visibility(node: Node, source: &[u8]) -> rgctl_plugin_api::SymbolVisibility {
    use rgctl_plugin_api::SymbolVisibility as SV;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "modifiers" {
            continue;
        }
        let mut mods_cursor = child.walk();
        for m in child.children(&mut mods_cursor) {
            if m.kind() != "visibility_modifier" {
                continue;
            }
            return match m.utf8_text(source).unwrap_or("").trim() {
                "public" | "open" => SV::Public,
                "private" | "fileprivate" => SV::Private,
                _ => SV::Internal,
            };
        }
    }
    SV::Internal
}

/// Simple name of a Swift `attribute` node (`@main` → `main`,
/// `@available(iOS, *)` → `available`), without the leading `@` or any
/// argument list. Borrowed slice — no allocation (Swift codebases carry
/// many attributes; only `@main` is ever promoted to a relation).
fn swift_attribute_name<'a>(node: Node, source: &'a [u8]) -> Option<&'a str> {
    let text = node.utf8_text(source).ok()?.trim();
    let name = text.strip_prefix('@').unwrap_or(text);
    let end = name
        .find(|c: char| c == '(' || c.is_whitespace())
        .unwrap_or(name.len());
    let name = &name[..end];
    (!name.is_empty()).then_some(name)
}

/// Swift's grammar can put the preceding binary expression inside the final
/// call node (left() + self.right()). Only its right operand is the callee;
/// the left call remains a separate invocation visited by the normal DFS.
fn swift_call_target(call: Node<'_>) -> Option<Node<'_>> {
    let mut target = call
        .child_by_field_name("function")
        .or_else(|| call.named_child(0))?;
    for _ in 0..AST_MAX_DEPTH {
        if let Some(rhs) = target.child_by_field_name("rhs") {
            target = rhs;
        } else {
            return Some(target);
        }
    }
    None
}

/// The pinned grammar parses reserved `defer { ... }` as a bare call with
/// exactly one trailing closure. It executes that closure on scope exit;
/// ordinary calls that receive closures do not prove callback execution.
fn swift_defer_body<'tree>(call: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
    let mut cursor = call.walk();
    let mut children = call
        .named_children(&mut cursor)
        .filter(|node| !matches!(node.kind(), "comment" | "multiline_comment"));
    let head = children.next()?;
    if head.kind() != "simple_identifier" || head.utf8_text(source).ok()? != "defer" {
        return None;
    }
    let suffix = children.next()?;
    if children.next().is_some() || suffix.kind() != "call_suffix" {
        return None;
    }
    let mut cursor = suffix.walk();
    let mut children = suffix
        .named_children(&mut cursor)
        .filter(|node| !matches!(node.kind(), "comment" | "multiline_comment"));
    let body = children.next()?;
    (children.next().is_none() && body.kind() == "lambda_literal").then_some(body)
}

/// Callee name for a `call_expression` — member segment, not the receiver.
fn swift_call_callee(node: Node, source: &[u8]) -> Option<String> {
    let nav = swift_call_target(node);

    if let Some(nav) = nav {
        // Prefer `navigation_suffix` / member segment directly (avoid LIFO DFS that
        // overwrites with the receiver, and skip `value_arguments` of chained calls).
        if let Some(suffix) = nav.child_by_field_name("suffix").or_else(|| {
            let mut c = nav.walk();
            nav.children(&mut c).find(|ch| {
                matches!(
                    ch.kind(),
                    "navigation_suffix" | "suffix" | "member_expression"
                )
            })
        }) {
            if let Some(id) = identifier_in(suffix, source) {
                return Some(id);
            }
        }
        // Bare call `baz()` — function child is the identifier itself.
        if matches!(
            nav.kind(),
            "simple_identifier" | "identifier" | "type_identifier"
        ) {
            return nav.utf8_text(source).ok().map(str::to_string);
        }
        // Walk children in reverse, skipping argument lists.
        let mut last = None;
        let mut stack = vec![nav];
        while let Some(n) = stack.pop() {
            if matches!(
                n.kind(),
                "value_arguments" | "call_suffix" | "lambda_literal" | "tuple_expression"
            ) {
                continue;
            }
            if matches!(
                n.kind(),
                "simple_identifier" | "identifier" | "type_identifier"
            ) {
                last = n.utf8_text(source).ok().map(str::to_string);
            }
            let mut c = n.walk();
            let children: Vec<_> = n.children(&mut c).collect();
            for ch in children.into_iter().rev() {
                stack.push(ch);
            }
        }
        if last.is_some() {
            return last;
        }
    }
    identifier_in(node, source)
}

fn identifier_in(node: Node, source: &[u8]) -> Option<String> {
    if matches!(
        node.kind(),
        "simple_identifier" | "identifier" | "type_identifier"
    ) {
        return node.utf8_text(source).ok().map(str::to_string);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if matches!(
            child.kind(),
            "simple_identifier" | "identifier" | "type_identifier"
        ) {
            return child.utf8_text(source).ok().map(str::to_string);
        }
    }
    None
}

fn inheritance_target_name(node: Node, source: &[u8]) -> Option<String> {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "type_arguments" {
            continue;
        }
        if matches!(cur.kind(), "type_identifier" | "simple_identifier") {
            if let Ok(t) = cur.utf8_text(source) {
                let cleaned = t.trim();
                if !cleaned.is_empty() {
                    return Some(cleaned.to_string());
                }
            }
            continue;
        }
        let mut c = cur.walk();
        let children: Vec<_> = cur.children(&mut c).collect();
        for ch in children.into_iter().rev() {
            stack.push(ch);
        }
    }
    None
}

fn is_first_inheritance_specifier(parent: Node, spec: Node) -> bool {
    let mut c = parent.walk();
    for ch in parent.children(&mut c) {
        if ch.kind() == "inheritance_specifier" {
            return ch.id() == spec.id();
        }
    }
    false
}

/// Resolve a source type through lexical namespaces, without global suffix guesses.
fn lexical_type<'a>(
    name: &str,
    owner: Option<&str>,
    types: &'a std::collections::HashMap<String, DispatchTypeKind>,
) -> Option<&'a str> {
    let mut scope = owner;
    for _ in 0..AST_MAX_DEPTH {
        if let Some(prefix) = scope {
            let qualified = format!("{prefix}.{name}");
            if let Some((key, _)) = types.get_key_value(&qualified) {
                return Some(key);
            }
            scope = prefix.rsplit_once('.').map(|(parent, _)| parent);
        } else {
            return types.get_key_value(name).map(|(key, _)| key.as_str());
        }
    }
    None
}

fn override_capability(
    node: Node<'_>,
    source: &[u8],
    visibility: SymbolVisibility,
) -> OverrideCapability {
    let modifiers = node
        .named_children(&mut node.walk())
        .find(|child| child.kind() == "modifiers")
        .and_then(|child| child.utf8_text(source).ok())
        .unwrap_or("");
    let has = |keyword: &str| modifiers.split_whitespace().any(|word| word == keyword);
    let eligible = visibility != SymbolVisibility::Private && !has("static");
    OverrideCapability {
        class: eligible && has("override"),
        interface: eligible,
        inheritable: eligible && !has("final"),
    }
}

fn swift_call_type_hint(
    call: Node,
    source: &[u8],
    types: &std::collections::HashSet<&str>,
    from_fn: &Symbol,
    callee: &str,
) -> (Option<String>, Option<String>, bool) {
    let enclosing_owner = from_fn.qualified_name.as_deref().and_then(|qn| {
        let (prefix, _) = qn.rsplit_once('.')?;
        let is_type = types.contains(prefix);
        is_type.then(|| prefix.to_string())
    });

    let nav = swift_call_target(call);

    let recv_text = nav.and_then(|n| {
        if matches!(n.kind(), "navigation_expression" | "member_expression") {
            n.child_by_field_name("target")
                .or_else(|| n.named_child(0))
                .and_then(|t| t.utf8_text(source).ok())
                .map(str::trim)
        } else {
            None
        }
    });

    match recv_text {
        None => {
            if let Some(owner) = enclosing_owner {
                let qh = format!("{owner}.{callee}");
                return (Some(owner), Some(qh), true);
            }
            (None, None, false)
        }
        Some("self" | "Self") => {
            if let Some(owner) = enclosing_owner {
                let qh = format!("{owner}.{callee}");
                return (Some(owner), Some(qh), false);
            }
            (None, None, false)
        }
        Some("super") => {
            if let Some(owner) = enclosing_owner {
                return (Some(owner), Some(format!("super.{callee}")), false);
            }
            (None, None, false)
        }
        Some(r) => {
            if let Some(ty) = from_fn
                .signature
                .as_deref()
                .and_then(|sig| infer_param_type_from_signature(sig, r))
            {
                let simple = ty
                    .split('<')
                    .next()
                    .unwrap_or(ty)
                    .trim_matches(['?', '!', '&'])
                    .rsplit('.')
                    .next()
                    .unwrap_or(ty)
                    .trim();
                if !simple.is_empty() {
                    return (
                        Some(simple.to_string()),
                        Some(format!("{simple}.{callee}")),
                        false,
                    );
                }
            }
            if types.contains(r) {
                return (Some(r.to_string()), Some(format!("{r}.{callee}")), false);
            }
            (None, None, false)
        }
    }
}

fn type_decl_name(node: Node, source: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "type_identifier" | "simple_identifier" | "identifier" => {
                return child.utf8_text(source).ok().map(str::to_string);
            }
            "user_type" => {
                let mut uc = child.walk();
                for u in child.children(&mut uc) {
                    if u.kind() == "type_identifier" {
                        return u.utf8_text(source).ok().map(str::to_string);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Property / binding name from `pattern` (not the type annotation).
fn property_decl_name(node: Node, source: &[u8]) -> Option<String> {
    if let Some(pattern) = node.child_by_field_name("pattern").or_else(|| {
        let mut c = node.walk();
        node.children(&mut c).find(|ch| {
            matches!(
                ch.kind(),
                "pattern" | "bound_identifier" | "value_binding_pattern" | "wildcard_pattern"
            )
        })
    }) {
        if let Some(id) = identifier_in(pattern, source) {
            return Some(id);
        }
        // Recurse one level for `bound_identifier` / nested patterns.
        let mut c = pattern.walk();
        for ch in pattern.children(&mut c) {
            if let Some(id) = identifier_in(ch, source) {
                return Some(id);
            }
        }
    }
    // Fallback: first bound_identifier / simple_identifier, skipping type nodes.
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if matches!(
            child.kind(),
            "type_annotation" | "user_type" | "type_identifier" | "modifiers"
        ) {
            continue;
        }
        if let Some(id) = identifier_in(child, source) {
            return Some(id);
        }
        let mut ic = child.walk();
        for ch in child.children(&mut ic) {
            if matches!(ch.kind(), "type_identifier" | "user_type") {
                continue;
            }
            if let Some(id) = identifier_in(ch, source) {
                return Some(id);
            }
        }
    }
    None
}

fn push_named_symbol(
    ctx: &mut SinglePassCtx,
    node: Node,
    source: &[u8],
    file_path: &str,
    symbol_type: SymbolType,
    kind_meta: &str,
    enter: Option<ScopeKind>,
) -> bool {
    let Some(name) = type_decl_name(node, source)
        .or_else(|| extract_name_from_node(node, source).ok().flatten())
    else {
        return false;
    };
    let owner = ctx
        .scopes
        .current_type()
        .map(|t| t.qualified_prefix.clone());
    let qn = match owner.as_deref() {
        Some(o) => format!("{o}.{name}"),
        None => name.clone(),
    };
    let loc = ((node.end_position().row - node.start_position().row) + 1).max(1) as u32;
    let mut sym = Symbol {
        name: name.clone(),
        symbol_type,
        qualified_name: Some(qn.clone()),
        location: node_to_location(node, file_path),
        signature: declaration_header_signature(node, source),
        return_type: None,
        parameters: vec![],
        fields: vec![],
        modifiers: vec![],
        visibility: swift_declaration_visibility(node, source),
        documentation: None,
        metadata: serde_json::json!({
            "language": "swift",
            "kind": kind_meta,
        }),
        ..Default::default()
    };
    record_symbol_spans_from_source(&mut sym, node, source);
    ctx.symbols
        .push(rgctl_plugin_helpers::callable_identity::symbol(
            sym,
            node,
            source,
            rgctl_plugin_helpers::callable_identity::Policy::Swift,
        ));
    if let Some(scope_kind) = enter {
        let is_fn = scope_kind.is_function_like();
        ctx.enter_scope(
            scope_kind,
            Some(name),
            qn,
            node.start_byte(),
            node.end_byte(),
            true,
        );
        if is_fn {
            if let Some(f) = ctx.scopes.current_function_mut() {
                f.complexity.cyclomatic = 1;
                f.complexity.loc = loc;
            }
        }
        return true;
    }
    false
}

/// Single iterative DFS: symbols + deferred calls + complexity.
pub fn extract_all_single_pass(
    _plugin: &SwiftPlugin,
    file_path: &Path,
    source: &[u8],
) -> Result<ExtractAllResult> {
    let tree =
        parse_with_pool("swift", swift_grammar(), source).map_err(|e| Error::ParseError {
            file: file_path.to_path_buf(),
            line: 0,
            message: e,
        })?;
    let root = tree.root_node();
    let file_path_str = file_path.to_string_lossy();
    let dispatch = swift_dispatch();

    let mut ctx = SinglePassCtx::new(dispatch);
    let mut lexical_targets =
        rgctl_plugin_api::LexicalCallTargets::with_semantics(&crate::semantics::SEMANTICS);
    let mut relations = Vec::new();
    let mut pending_calls: Vec<PendingCall<'_>> = Vec::new();
    let mut closure_symbols = std::collections::HashMap::new();
    let mut parameter_origins = std::collections::HashMap::new();
    let mut result_contexts = std::collections::HashMap::new();
    let mut depth_warned = false;

    let mut stack = vec![Visit::Pre(root, 0)];

    while let Some(visit) = stack.pop() {
        match visit {
            Visit::LeaveScope => {
                if let Some(frame) = ctx.leave_scope() {
                    ctx.harvest_function_complexity(&frame);
                }
            }
            Visit::LeaveGuard => {
                ctx.scopes.leave_branch();
                let _ = ctx.leave_scope();
            }
            Visit::Pre(node, depth) => {
                if depth > AST_MAX_DEPTH {
                    if !depth_warned {
                        tracing::warn!(
                            file = %file_path.display(),
                            depth = AST_MAX_DEPTH,
                            "AST depth limit exceeded during single-pass extract; skipping deep branches"
                        );
                        depth_warned = true;
                    }
                    continue;
                }

                lexical_targets.observe(node, source);
                let mask = rgctl_plugin_api::dispatch_lookup_tracked(dispatch, node.kind_id());
                if mask.is_passive() {
                    for i in (0..node.child_count()).rev() {
                        if let Some(child) = node.child(i) {
                            stack.push(Visit::Pre(child, depth + 1));
                        }
                    }
                    continue;
                }
                let kind = node.kind();
                let mut pushed_scope = false;

                match kind {
                    "class_declaration" => {
                        let (sym_ty, meta) = class_decl_symbol_type(node);
                        let scope = match sym_ty {
                            SymbolType::Enum => ScopeKind::Enum,
                            SymbolType::Interface => ScopeKind::Interface,
                            _ => ScopeKind::Class,
                        };
                        pushed_scope = push_named_symbol(
                            &mut ctx,
                            node,
                            source,
                            &file_path_str,
                            sym_ty,
                            meta,
                            Some(scope),
                        );
                    }
                    "protocol_declaration" => {
                        pushed_scope = push_named_symbol(
                            &mut ctx,
                            node,
                            source,
                            &file_path_str,
                            SymbolType::Interface,
                            "protocol",
                            Some(ScopeKind::Interface),
                        );
                    }
                    "function_declaration"
                    | "init_declaration"
                    | "deinit_declaration"
                    | "subscript_declaration" => {
                        let (name, meta) = match kind {
                            "init_declaration" => ("init".to_string(), "init"),
                            "deinit_declaration" => ("deinit".to_string(), "deinit"),
                            "subscript_declaration" => ("subscript".to_string(), "subscript"),
                            _ => {
                                // Prefer direct simple_identifier; avoid body recursion.
                                let n = {
                                    let mut c = node.walk();
                                    node.children(&mut c)
                                        .find(|ch| {
                                            matches!(ch.kind(), "simple_identifier" | "identifier")
                                        })
                                        .and_then(|ch| {
                                            ch.utf8_text(source).ok().map(str::to_string)
                                        })
                                        .or_else(|| {
                                            extract_name_from_node(node, source).ok().flatten()
                                        })
                                        .unwrap_or_else(|| "func".to_string())
                                };
                                (n, "function")
                            }
                        };
                        let owner = ctx
                            .scopes
                            .current_type()
                            .map(|t| t.qualified_prefix.clone());
                        let qn = match owner.as_deref() {
                            Some(o) => format!("{o}.{name}"),
                            None => name.clone(),
                        };
                        let loc = ((node.end_position().row - node.start_position().row) + 1).max(1)
                            as u32;
                        let mut sym = Symbol {
                            name: name.clone(),
                            symbol_type: SymbolType::Function,
                            qualified_name: Some(qn.clone()),
                            location: node_to_location(node, &file_path_str),
                            signature: declaration_header_signature(node, source),
                            return_type: None,
                            parameters: vec![],
                            fields: vec![],
                            modifiers: vec![],
                            visibility: swift_declaration_visibility(node, source),
                            documentation: None,
                            metadata: serde_json::json!({
                                "language": "swift",
                                "kind": meta,
                            }),
                            ..Default::default()
                        };
                        record_symbol_spans_from_source(&mut sym, node, source);
                        let mut sym = rgctl_plugin_helpers::callable_identity::symbol(
                            sym,
                            node,
                            source,
                            rgctl_plugin_helpers::callable_identity::Policy::Swift,
                        );
                        sym.dispatch_owner = owner.as_deref().map(Into::into);
                        sym.override_capability = Some(
                            if ctx.scopes.current_function().is_some()
                                || matches!(kind, "init_declaration" | "deinit_declaration")
                            {
                                OverrideCapability::NONE
                            } else {
                                override_capability(node, source, sym.visibility)
                            },
                        );
                        sym.callable_signature = Some(Box::new(
                            crate::semantics::callable_signature(node, source, &sym),
                        ));
                        for parameter in node
                            .named_children(&mut node.walk())
                            .filter(|child| child.kind() == "parameter")
                        {
                            if let Some(name) = parameter
                                .named_children(&mut parameter.walk())
                                .filter(|child| child.kind() == "simple_identifier")
                                .last()
                            {
                                if let Ok(text) = name.utf8_text(source) {
                                    parameter_origins.insert(
                                        (ctx.symbols.len(), text),
                                        (name.start_byte(), name.end_byte()),
                                    );
                                }
                            }
                        }
                        ctx.symbols.push(sym);
                        ctx.enter_scope(
                            ScopeKind::Function,
                            Some(name),
                            qn,
                            node.start_byte(),
                            node.end_byte(),
                            true,
                        );
                        if let Some(f) = ctx.scopes.current_function_mut() {
                            f.complexity.cyclomatic = 1;
                            f.complexity.loc = loc;
                        }
                        pushed_scope = true;
                    }
                    "property_declaration" => {
                        if let Some(name) = property_decl_name(node, source) {
                            let owner = ctx
                                .scopes
                                .current_type()
                                .map(|t| t.qualified_prefix.clone());
                            let qn = match owner.as_deref() {
                                Some(o) => format!("{o}.{name}"),
                                None => name.clone(),
                            };
                            let mut field_symbol = Symbol {
                                name,
                                symbol_type: SymbolType::Variable,
                                qualified_name: Some(qn),
                                location: node_to_location(node, &file_path_str),
                                signature: declaration_header_signature(node, source),
                                return_type: None,
                                parameters: vec![],
                                fields: vec![],
                                modifiers: vec![],
                                visibility: swift_declaration_visibility(node, source),
                                documentation: None,
                                metadata: serde_json::json!({
                                    "language": "swift",
                                    "kind": "property",
                                }),
                                ..Default::default()
                            };
                            record_symbol_spans_from_source(&mut field_symbol, node, source);
                            rgctl_plugin_helpers::spans::field_symbol_spans(
                                &mut field_symbol,
                                node,
                                source,
                            );
                            ctx.symbols.push(field_symbol);
                        }
                    }
                    "typealias_declaration" | "associatedtype_declaration" => {
                        let meta = if kind == "associatedtype_declaration" {
                            "associatedtype"
                        } else {
                            "typealias"
                        };
                        let _ = push_named_symbol(
                            &mut ctx,
                            node,
                            source,
                            &file_path_str,
                            SymbolType::TypeAlias,
                            meta,
                            None,
                        );
                    }
                    "enum_entry" => {
                        if let Some(name) = type_decl_name(node, source)
                            .or_else(|| extract_name_from_node(node, source).ok().flatten())
                        {
                            let owner = ctx
                                .scopes
                                .current_type()
                                .map(|t| t.qualified_prefix.clone());
                            let qn = match owner.as_deref() {
                                Some(o) => format!("{o}.{name}"),
                                None => name.clone(),
                            };
                            let mut sym = Symbol {
                                name,
                                symbol_type: SymbolType::Enum,
                                qualified_name: Some(qn),
                                location: node_to_location(node, &file_path_str),
                                signature: declaration_header_signature(node, source),
                                return_type: None,
                                parameters: vec![],
                                fields: vec![],
                                modifiers: vec![],
                                visibility: swift_declaration_visibility(node, source),
                                documentation: None,
                                metadata: serde_json::json!({
                                    "language": "swift",
                                    "kind": "enum_entry",
                                }),
                                ..Default::default()
                            };
                            record_symbol_spans_from_source(&mut sym, node, source);
                            for parameter in node
                                .named_children(&mut node.walk())
                                .filter(|child| child.kind() == "parameter")
                            {
                                if let Some(name) = parameter
                                    .named_children(&mut parameter.walk())
                                    .filter(|child| child.kind() == "simple_identifier")
                                    .last()
                                {
                                    if let Ok(text) = name.utf8_text(source) {
                                        parameter_origins.insert(
                                            (ctx.symbols.len(), text),
                                            (name.start_byte(), name.end_byte()),
                                        );
                                    }
                                }
                            }
                            ctx.symbols.push(sym);
                        }
                    }
                    "protocol_function_declaration" => {
                        let name = {
                            let mut c = node.walk();
                            node.children(&mut c)
                                .find(|ch| matches!(ch.kind(), "simple_identifier" | "identifier"))
                                .and_then(|ch| ch.utf8_text(source).ok().map(str::to_string))
                                .or_else(|| extract_name_from_node(node, source).ok().flatten())
                                .unwrap_or_else(|| "func".to_string())
                        };
                        let owner = ctx
                            .scopes
                            .current_type()
                            .map(|t| t.qualified_prefix.clone());
                        let qn = match owner.as_deref() {
                            Some(o) => format!("{o}.{name}"),
                            None => name.clone(),
                        };
                        let mut sym = Symbol {
                            name,
                            symbol_type: SymbolType::Function,
                            qualified_name: Some(qn),
                            location: node_to_location(node, &file_path_str),
                            signature: declaration_header_signature(node, source),
                            return_type: None,
                            parameters: vec![],
                            fields: vec![],
                            modifiers: vec![],
                            visibility: swift_declaration_visibility(node, source),
                            documentation: None,
                            metadata: serde_json::json!({
                                "language": "swift",
                                "kind": "protocol_function",
                            }),
                            ..Default::default()
                        };
                        record_symbol_spans_from_source(&mut sym, node, source);
                        let mut sym = rgctl_plugin_helpers::callable_identity::symbol(
                            sym,
                            node,
                            source,
                            rgctl_plugin_helpers::callable_identity::Policy::Swift,
                        );
                        sym.dispatch_owner = owner.as_deref().map(Into::into);
                        sym.override_capability =
                            Some(override_capability(node, source, sym.visibility));
                        sym.callable_signature = Some(Box::new(
                            crate::semantics::callable_signature(node, source, &sym),
                        ));
                        for parameter in node
                            .named_children(&mut node.walk())
                            .filter(|child| child.kind() == "parameter")
                        {
                            if let Some(name) = parameter
                                .named_children(&mut parameter.walk())
                                .filter(|child| child.kind() == "simple_identifier")
                                .last()
                            {
                                if let Ok(text) = name.utf8_text(source) {
                                    parameter_origins.insert(
                                        (ctx.symbols.len(), text),
                                        (name.start_byte(), name.end_byte()),
                                    );
                                }
                            }
                        }
                        ctx.symbols.push(sym);
                    }
                    "protocol_property_declaration" => {
                        if let Some(name) = property_decl_name(node, source)
                            .or_else(|| type_decl_name(node, source))
                            .or_else(|| extract_name_from_node(node, source).ok().flatten())
                        {
                            let owner = ctx
                                .scopes
                                .current_type()
                                .map(|t| t.qualified_prefix.clone());
                            let qn = match owner.as_deref() {
                                Some(o) => format!("{o}.{name}"),
                                None => name.clone(),
                            };
                            let mut field_symbol = Symbol {
                                name,
                                symbol_type: SymbolType::Variable,
                                qualified_name: Some(qn),
                                location: node_to_location(node, &file_path_str),
                                signature: declaration_header_signature(node, source),
                                return_type: None,
                                parameters: vec![],
                                fields: vec![],
                                modifiers: vec![],
                                visibility: swift_declaration_visibility(node, source),
                                documentation: None,
                                metadata: serde_json::json!({
                                    "language": "swift",
                                    "kind": "protocol_property",
                                }),
                                ..Default::default()
                            };
                            record_symbol_spans_from_source(&mut field_symbol, node, source);
                            rgctl_plugin_helpers::spans::field_symbol_spans(
                                &mut field_symbol,
                                node,
                                source,
                            );
                            ctx.symbols.push(field_symbol);
                        }
                    }
                    "lambda_literal" => {
                        closure_symbols.insert(node.id(), ctx.symbols.len());
                        let owner = ctx
                            .scopes
                            .current_function()
                            .map(|f| f.qualified_prefix.clone())
                            .or_else(|| {
                                ctx.scopes
                                    .current_type()
                                    .map(|t| t.qualified_prefix.clone())
                            });
                        let idx = ctx.symbols.len();
                        let name = format!("$closure{idx}");
                        let qn = match owner.as_deref() {
                            Some(o) => format!("{o}.{name}"),
                            None => name.clone(),
                        };
                        let loc = ((node.end_position().row - node.start_position().row) + 1).max(1)
                            as u32;
                        let mut sym = Symbol {
                            name: name.clone(),
                            symbol_type: SymbolType::Function,
                            qualified_name: Some(qn.clone()),
                            location: node_to_location(node, &file_path_str),
                            signature: None,
                            return_type: None,
                            parameters: vec![],
                            fields: vec![],
                            modifiers: vec![],
                            visibility: swift_declaration_visibility(node, source),
                            documentation: None,
                            metadata: serde_json::json!({
                                "language": "swift",
                                "kind": "lambda",
                            }),
                            ..Default::default()
                        };
                        record_symbol_spans_from_source(&mut sym, node, source);
                        let mut sym = rgctl_plugin_helpers::callable_identity::symbol(
                            sym,
                            node,
                            source,
                            rgctl_plugin_helpers::callable_identity::Policy::Swift,
                        );
                        sym.callable_signature = Some(Box::new(
                            crate::semantics::callable_signature(node, source, &sym),
                        ));
                        for parameter in node
                            .named_children(&mut node.walk())
                            .filter(|child| child.kind() == "parameter")
                        {
                            if let Some(name) = parameter
                                .named_children(&mut parameter.walk())
                                .filter(|child| child.kind() == "simple_identifier")
                                .last()
                            {
                                if let Ok(text) = name.utf8_text(source) {
                                    parameter_origins.insert(
                                        (ctx.symbols.len(), text),
                                        (name.start_byte(), name.end_byte()),
                                    );
                                }
                            }
                        }
                        ctx.symbols.push(sym);
                        ctx.enter_scope(
                            ScopeKind::Function,
                            Some(name),
                            qn,
                            node.start_byte(),
                            node.end_byte(),
                            true,
                        );
                        if let Some(f) = ctx.scopes.current_function_mut() {
                            f.complexity.cyclomatic = 1;
                            f.complexity.loc = loc;
                        }
                        pushed_scope = true;
                    }
                    "import_declaration" => {
                        if let Some(name) = extract_name_from_node(node, source).ok().flatten() {
                            let mut sym = Symbol {
                                name: name.clone(),
                                symbol_type: SymbolType::Import,
                                qualified_name: Some(name),
                                location: node_to_location(node, &file_path_str),
                                signature: None,
                                return_type: None,
                                parameters: vec![],
                                fields: vec![],
                                modifiers: vec![],
                                visibility: swift_declaration_visibility(node, source),
                                documentation: None,
                                metadata: serde_json::json!({
                                    "language": "swift",
                                    "kind": "import",
                                }),
                                ..Default::default()
                            };
                            record_symbol_spans_from_source(&mut sym, node, source);
                            for parameter in node
                                .named_children(&mut node.walk())
                                .filter(|child| child.kind() == "parameter")
                            {
                                if let Some(name) = parameter
                                    .named_children(&mut parameter.walk())
                                    .filter(|child| child.kind() == "simple_identifier")
                                    .last()
                                {
                                    if let Ok(text) = name.utf8_text(source) {
                                        parameter_origins.insert(
                                            (ctx.symbols.len(), text),
                                            (name.start_byte(), name.end_byte()),
                                        );
                                    }
                                }
                            }
                            ctx.symbols.push(sym);
                        }
                    }
                    "attribute" => {
                        // Swift attributes (`@main`, `@objc`, `@State`, …).
                        // Only entry-relevant attributes (`@main`, the Swift
                        // program-entry point) become `AnnotatedWith`
                        // relations — common property wrappers would add
                        // graph noise without reachability value. The target
                        // keeps the `@`-spelled form so it cannot collide
                        // with a same-file `static func main()` during
                        // pass-2 name resolution (it resolves to an
                        // `Annotation` stub instead).
                        if let Some(name) = swift_attribute_name(node, source) {
                            if name.eq_ignore_ascii_case("main") {
                                if let Some(from) = ctx
                                    .scopes
                                    .current_function()
                                    .map(|f| f.qualified_prefix.clone())
                                    .or_else(|| {
                                        ctx.scopes
                                            .current_type()
                                            .map(|t| t.qualified_prefix.clone())
                                    })
                                {
                                    let spelled = format!("@{name}");
                                    relations.push(Relation {
                                        from,
                                        to: spelled,
                                        relation_type: RelationType::AnnotatedWith,
                                        location: node_to_location(node, &file_path_str),
                                        // `Relation.metadata` is discarded by
                                        // `SegmentedSpill::append_edge` on
                                        // spilled discover — keep it `Null`
                                        // (no per-relation `serde_json::Map`).
                                        metadata: serde_json::Value::Null,
                                        to_qualified_hint: Some(format!("@{name}")),
                                        to_type_hint: Some("annotation".to_string()),
                                        ..Default::default()
                                    });
                                }
                            }
                        }
                    }
                    "inheritance_specifier" => {
                        if let (Some(parent), Some(owner), Some(target)) = (
                            node.parent(),
                            ctx.scopes
                                .current_type()
                                .map(|t| t.qualified_prefix.clone()),
                            inheritance_target_name(node, source),
                        ) {
                            match parent.kind() {
                                "protocol_declaration" => {
                                    relations.push(Relation {
                                        from: owner,
                                        to: target.clone(),
                                        relation_type: RelationType::Extends,
                                        location: node_to_location(node, &file_path_str),
                                        metadata: serde_json::json!({
                                            "language": "swift",
                                            "kind": "protocol_inheritance",
                                        }),
                                        to_qualified_hint: Some(target),
                                        to_type_hint: Some("interface".to_string()),
                                        ..Default::default()
                                    });
                                }
                                "class_declaration" => {
                                    let (_, decl_meta) = class_decl_symbol_type(parent);
                                    if decl_meta == "enum"
                                        && matches!(
                                            target.as_str(),
                                            "Int"
                                                | "String"
                                                | "Double"
                                                | "Float"
                                                | "UInt"
                                                | "Character"
                                        )
                                    {
                                        // Raw-value backing type on an enum (`enum Code: Int`), not conformance.
                                    } else {
                                        let rel_ty = if matches!(decl_meta, "class" | "actor")
                                            && is_first_inheritance_specifier(parent, node)
                                        {
                                            RelationType::Extends
                                        } else {
                                            RelationType::Implements
                                        };
                                        relations.push(Relation {
                                            from: owner,
                                            to: target.clone(),
                                            relation_type: rel_ty,
                                            location: node_to_location(node, &file_path_str),
                                            metadata: serde_json::json!({
                                                "language": "swift",
                                                "kind": "inheritance",
                                            }),
                                            to_qualified_hint: Some(target),
                                            to_type_hint: None,
                                            ..Default::default()
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }

                if SWIFT_CALL_KINDS.contains(&kind) {
                    if let Some(frame) = ctx.scopes.current_function() {
                        if let Some(idx) = frame.symbol_idx {
                            pending_calls.push(PendingCall {
                                node,
                                from_symbol_idx: idx,
                                lexical_owner: ctx
                                    .scopes
                                    .current_type()
                                    .map(|frame| frame.qualified_prefix.as_str().into()),
                            });
                        }
                    }
                }

                if ctx.scopes.current_function().is_some() {
                    match kind {
                        "if_statement"
                        | "guard_statement"
                        | "switch_statement"
                        | "for_statement"
                        | "while_statement"
                        | "repeat_while_statement"
                        | "do_statement"
                        | "catch_block"
                        | "ternary_expression"
                        | "conjunction_expression"
                        | "disjunction_expression"
                        | "comparison_expression"
                        | "equality_expression"
                        | "try_expression"
                        | "await_expression"
                        | "as_expression"
                        | "range_expression"
                        | "additive_expression" => {
                            let delta = 1 + ctx
                                .scopes
                                .current_function()
                                .map(|f| f.complexity.cognitive_nesting)
                                .unwrap_or(0);
                            ctx.scopes.note_branch(delta);
                            // Only enter nesting for statement-level CFG, not every expr.
                            if matches!(
                                kind,
                                "if_statement"
                                    | "guard_statement"
                                    | "switch_statement"
                                    | "for_statement"
                                    | "while_statement"
                                    | "repeat_while_statement"
                                    | "do_statement"
                                    | "catch_block"
                            ) {
                                ctx.scopes.enter_branch();
                                let scope_depth = ctx.scopes.depth();
                                ctx.scopes.push(ScopeFrame::new(
                                    ScopeKind::GuardBlock,
                                    None,
                                    String::new(),
                                    node.start_byte(),
                                    node.end_byte(),
                                    scope_depth,
                                ));
                                stack.push(Visit::LeaveGuard);
                            }
                        }
                        "control_transfer_statement" => {
                            let text = node.utf8_text(source).unwrap_or("").trim_start();
                            if text.starts_with("return") {
                                if let Some(signature) = ctx
                                    .scopes
                                    .current_function()
                                    .and_then(|frame| frame.symbol_idx)
                                    .and_then(|index| ctx.symbols.get(index))
                                    .and_then(|symbol| symbol.callable_signature.as_deref())
                                {
                                    if let Some(ty) = &signature.return_type {
                                        for child in node.named_children(&mut node.walk()) {
                                            if child.kind() == "call_expression" {
                                                result_contexts.insert(child.id(), ty.clone());
                                            }
                                        }
                                    }
                                }
                            }
                            if text.starts_with("return") || text.starts_with("throw") {
                                ctx.scopes.note_return();
                            }
                        }
                        _ => {}
                    }
                }

                if pushed_scope {
                    stack.push(Visit::LeaveScope);
                }
                for i in (0..node.child_count()).rev() {
                    if let Some(child) = node.child(i) {
                        stack.push(Visit::Pre(child, depth + 1));
                    }
                }
            }
        }
    }

    let dispatch_types: std::collections::HashMap<String, DispatchTypeKind> = ctx
        .symbols
        .iter()
        .filter(|symbol| {
            matches!(
                symbol.symbol_type,
                SymbolType::Class | SymbolType::Struct | SymbolType::Enum | SymbolType::Interface
            )
        })
        .filter_map(|symbol| {
            symbol.qualified_name.as_ref().map(|name| {
                (
                    name.clone(),
                    if symbol.symbol_type == SymbolType::Interface {
                        DispatchTypeKind::Interface
                    } else {
                        DispatchTypeKind::Class
                    },
                )
            })
        })
        .collect();
    // Resolve only source-written direct clauses. Hierarchy traversal belongs to
    // the shared resolver, not this language adapter.
    for relation in &mut relations {
        if !matches!(
            relation.relation_type,
            RelationType::Extends | RelationType::Implements
        ) {
            continue;
        }
        let namespace = relation.from.rsplit_once('.').map(|(owner, _)| owner);
        if let Some(target) = lexical_type(&relation.to, namespace, &dispatch_types) {
            relation.to = target.to_owned();
            relation.to_qualified_hint = Some(target.to_owned());
            if dispatch_types.get(target) == Some(&DispatchTypeKind::Interface) {
                relation.heritage_kind = Some(HeritageKind::Interface);
                if dispatch_types.get(&relation.from) != Some(&DispatchTypeKind::Interface) {
                    relation.relation_type = RelationType::Implements;
                }
            } else {
                relation.heritage_kind = Some(HeritageKind::Class);
            }
        }
    }
    let value_visibility = lexical_targets.value_visibility();
    let type_names: std::collections::HashSet<&str> = ctx
        .symbols
        .iter()
        .filter(|symbol| {
            matches!(
                symbol.symbol_type,
                SymbolType::Class | SymbolType::Struct | SymbolType::Interface | SymbolType::Enum
            )
        })
        .flat_map(|symbol| {
            std::iter::once(symbol.name.as_str()).chain(symbol.qualified_name.as_deref())
        })
        .collect();
    let typed_calls =
        crate::semantics::Calls::new(&ctx.symbols, &parameter_origins, &value_visibility);
    let mut functions_by_name: std::collections::HashMap<&str, Vec<(usize, &Symbol)>> =
        std::collections::HashMap::new();
    for (index, symbol) in ctx.symbols.iter().enumerate() {
        if symbol.symbol_type == SymbolType::Function {
            functions_by_name
                .entry(&symbol.name)
                .or_default()
                .push((index, symbol));
        }
    }
    // Direct member declarations are a complete source family even when a
    // nominal declaration and its extension have distinct preserved type nodes.
    let declared_functions: std::collections::HashSet<&str> = ctx
        .symbols
        .iter()
        .filter(|symbol| symbol.symbol_type == SymbolType::Function)
        .filter_map(|symbol| symbol.qualified_name.as_deref())
        .collect();
    let mut private_calls = Vec::new();
    for pending in pending_calls {
        let identity_relation_start = relations.len();
        let Some(from_fn) = ctx.symbols.get(pending.from_symbol_idx) else {
            continue;
        };
        if let Some(body) = swift_defer_body(pending.node, source) {
            // Lambdas were indexed during the same bounded walk. Preserve their
            // existing identity, and never emit a call to the reserved keyword.
            let Some(target) = closure_symbols
                .get(&body.id())
                .and_then(|&index| ctx.symbols.get(index))
            else {
                continue;
            };
            let mut relation = Relation {
                from: from_fn
                    .qualified_name
                    .as_deref()
                    .unwrap_or(&from_fn.name)
                    .into(),
                to: target
                    .qualified_name
                    .as_deref()
                    .unwrap_or(&target.name)
                    .into(),
                relation_type: RelationType::Calls,
                location: node_to_location(pending.node, &file_path_str),
                from_identity_discriminator: from_fn.identity_discriminator.clone(),
                to_identity_discriminator: target.identity_discriminator.clone(),
                language: Some(std::borrow::Cow::Borrowed("swift")),
                lexical_callable_target: true,
                exact_callable_resolution: true,
                ..Default::default()
            };
            record_call_site_spans(&mut relation, pending.node);
            relations.push(relation);
            continue;
        }
        let Some(callee) = swift_call_callee(pending.node, source) else {
            // Fallback for grammars that expose a `function` field.
            push_call_relation_from(
                pending.node,
                source,
                file_path,
                &ctx.symbols,
                from_fn,
                "swift",
                &mut relations,
            );
            continue;
        };
        let from = from_fn
            .qualified_name
            .clone()
            .unwrap_or_else(|| from_fn.name.clone());
        // Classify syntax before same-name lookup can claim a member selector.
        let call_target = swift_call_target(pending.node);
        let receiver_node = call_target
            .filter(|node| matches!(node.kind(), "navigation_expression" | "member_expression"))
            .and_then(|node| {
                node.child_by_field_name("target")
                    .or_else(|| node.named_child(0))
            });
        let receiver = receiver_node
            .and_then(|node| node.utf8_text(source).ok())
            .map(str::trim);
        let static_owner = receiver.and_then(|name| {
            let node = receiver_node?;
            if value_visibility
                .binding_at(name, node.start_byte())
                .is_some()
            {
                return None;
            }
            lexical_type(name, pending.lexical_owner.as_deref(), &dispatch_types)
        });
        let binding = if static_owner.is_some() {
            CallBinding::Qualified
        } else if receiver_node.is_some() {
            CallBinding::Receiver
        } else {
            CallBinding::Named
        };
        let (to_type_hint, to_qualified_hint, inferred_owner) =
            swift_call_type_hint(pending.node, source, &type_names, from_fn, &callee);
        let same_file = functions_by_name
            .get(callee.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let to = match same_file {
            [(_, only)]
                if binding == CallBinding::Named
                    && to_type_hint.as_deref().is_none_or(|hint_ty| {
                        let Some(qn) = only.qualified_name.as_deref() else {
                            return true;
                        };
                        let Some((owner_prefix, _)) = qn.rsplit_once('.') else {
                            return true;
                        };
                        owner_prefix == hint_ty
                    }) =>
            {
                only.qualified_name
                    .clone()
                    .unwrap_or_else(|| callee.clone())
            }
            _ => callee.clone(),
        };
        let mut rel = Relation {
            from,
            to,
            relation_type: RelationType::Calls,
            call_binding: binding,
            location: node_to_location(pending.node, &file_path_str),
            metadata: serde_json::Value::Null,
            to_qualified_hint: to_qualified_hint.or(Some(callee)),
            to_type_hint,
            language: Some(std::borrow::Cow::Borrowed("swift")),
            inferred_callable_owner: inferred_owner,
            ..Default::default()
        };
        if let Some(owner) = static_owner {
            rel.to_qualified_hint = Some(format!("{owner}.{}", rel.to));
            rel.to_type_hint = Some(owner.into());
        } else if binding == CallBinding::Receiver {
            // Textual signature hints are not receiver provenance; typed lexical
            // parameter evidence below supplies the authorized declared owner.
            rel.to_type_hint = None;
            rel.to_qualified_hint = None;
        }
        if let (Some(receiver), Some(owner)) = (receiver, pending.lexical_owner.as_deref()) {
            let kind = match receiver {
                "super" => Some(DispatchKind::Parent),
                "self" | "Self" => Some(DispatchKind::SelfReceiver),
                _ => None,
            };
            if let Some(kind) = kind {
                rel.dispatch = Some(Box::new(CallDispatch {
                    kind,
                    owner: owner.into(),
                    selector: None,
                }));
            }
        }
        if rel.dispatch.is_none() {
            if let Some(receiver) = call_target
                .filter(|node| matches!(node.kind(), "navigation_expression" | "member_expression"))
                .and_then(|node| {
                    node.child_by_field_name("target")
                        .or_else(|| node.named_child(0))
                })
            {
                if let Some(evidence) =
                    typed_calls.receiver_type(receiver, source, pending.from_symbol_idx)
                {
                    let contract = if evidence.type_parameters.is_empty() {
                        Some(evidence.spelling.as_ref())
                    } else {
                        // A direct type-parameter receiver is authorized by its
                        // one written bound, never by all runtime conformers.
                        match evidence.type_parameters.as_slice() {
                            [parameter] if parameter.name == evidence.spelling => {
                                match parameter.bounds.as_slice() {
                                    [bound] => Some(bound.as_ref()),
                                    _ => None,
                                }
                            }
                            _ => None,
                        }
                    };
                    if let Some(contract) = contract {
                        let name = contract
                            .split('<')
                            .next()
                            .unwrap_or(contract)
                            .trim_matches(['?', '!'])
                            .trim();
                        let owner =
                            lexical_type(name, pending.lexical_owner.as_deref(), &dispatch_types)
                                .unwrap_or(name);
                        let qualified = format!("{owner}.{}", rel.to);
                        if dispatch_types.contains_key(owner)
                            && declared_functions.contains(qualified.as_str())
                        {
                            // The receiver's winning parameter binding and its
                            // nominal type/bound prove this direct source family.
                            // Resolve overloads within it, without choosing a
                            // conformer or requiring one unique extension node.
                            rel.call_binding = CallBinding::Qualified;
                            rel.to_qualified_hint = Some(qualified);
                            rel.to_type_hint = Some(owner.into());
                        } else {
                            rel.dispatch = Some(Box::new(CallDispatch {
                                kind: DispatchKind::Receiver,
                                owner: owner.into(),
                                selector: None,
                            }));
                        }
                    }
                }
            }
        }
        rel.call_signature = Some(Box::new(typed_calls.signature(
            pending.node,
            source,
            pending.from_symbol_idx,
            result_contexts.get(&pending.node.id()).cloned(),
        )));
        record_call_site_spans(&mut rel, pending.node);
        if let Some(target) = call_target {
            rel.location.start_line = target.start_position().row + 1;
            rel.location.start_column = target.start_position().column;
            rel.call_site_start_byte = Some(target.start_byte() as u32);
            rel.call_site_byte_len =
                u16::try_from(pending.node.end_byte().saturating_sub(target.start_byte())).ok();
        }
        relations.push(rel);
        rgctl_plugin_helpers::callable_identity::call(
            pending.node,
            source,
            rgctl_plugin_helpers::callable_identity::Policy::Swift,
            ctx.symbols.get(pending.from_symbol_idx),
            &mut relations[identity_relation_start..],
        );
        // A private top-level declaration is file-local even if another file
        // has the same native QName. Retain only this proven bare-call target;
        // the lexical binding pass below can still reject value shadowing.
        if let [(target_index, target)] = same_file {
            if target.visibility == SymbolVisibility::Private
                && target.qualified_name.as_deref() == Some(target.name.as_str())
                && call_target.is_some_and(|node| node.kind() == "simple_identifier")
            {
                private_calls.extend(
                    (identity_relation_start..relations.len())
                        .map(|relation_index| (relation_index, *target_index)),
                );
            }
        }
    }

    rgctl_plugin_helpers::callable_identity::finish(
        rgctl_plugin_helpers::callable_identity::Policy::Swift,
        &mut ctx.symbols,
        &mut relations,
    );

    lexical_targets.apply_with_visibility(
        file_path,
        &ctx.symbols,
        &mut relations,
        &value_visibility,
    );
    for (relation_index, target_index) in private_calls {
        let relation = &mut relations[relation_index];
        let target = &ctx.symbols[target_index];
        // A winning value binding clears/retargets the original proof. Restore
        // file locality only when that exact private declaration still wins.
        if !relation.indirect_call
            && relation.dispatch.is_none()
            && relation.to_type_hint.is_none()
            && relation
                .to_qualified_hint
                .as_deref()
                .unwrap_or(&relation.to)
                == target.qualified_name.as_deref().unwrap_or(&target.name)
            && relation.to_identity_discriminator_str() == target.identity_discriminator_str()
            && relation.to_identity_discriminator.is_some()
        {
            relation.lexical_callable_target = true;
        }
    }
    Ok(ExtractAllResult::from_parts(ctx.symbols, relations))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn swift_extracts_class_function_call_and_complexity() {
        let src = r#"
class Foo {
  func bar() {
    if true { baz() }
    return
  }
}
"#;
        let plugin = SwiftPlugin::new().unwrap();
        let path = PathBuf::from("t.swift");
        let result = extract_all_single_pass(&plugin, &path, src.as_bytes()).unwrap();
        assert!(
            result
                .symbols
                .iter()
                .any(|s| s.symbol_type == SymbolType::Class && s.name == "Foo"),
            "expected class Foo, got {:?}",
            result.symbols.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
        assert!(
            result
                .symbols
                .iter()
                .any(|s| s.symbol_type == SymbolType::Function && s.name == "bar"),
            "expected function bar"
        );
        assert!(
            result
                .relations
                .iter()
                .any(|r| r.relation_type == RelationType::Calls),
            "expected Calls relation, got {:?}",
            result.relations
        );
        let bar = result
            .symbols
            .iter()
            .find(|s| s.name == "bar")
            .expect("bar");
        let metrics = complexity_from_metadata(bar).expect("rgctl_complexity");
        assert!(
            metrics.cyclomatic >= 2,
            "expected cyclomatic >= 2, got {}",
            metrics.cyclomatic
        );
    }

    #[test]
    fn swift_member_call_uses_callee_not_receiver() {
        let src = r#"
class Foo {
  func bar() {
    self.baz()
    client.fetch()
  }
  func baz() {}
}
"#;
        let plugin = SwiftPlugin::new().unwrap();
        let path = PathBuf::from("t.swift");
        let result = extract_all_single_pass(&plugin, &path, src.as_bytes()).unwrap();
        let callees: Vec<_> = result
            .relations
            .iter()
            .filter(|r| r.relation_type == RelationType::Calls)
            .map(|r| r.to_qualified_hint.as_deref().unwrap_or(r.to.as_str()))
            .collect();
        assert!(
            callees.iter().any(|c| *c == "Foo.baz" || *c == "baz"),
            "expected callee Foo.baz (or baz), got {callees:?}"
        );
        assert!(
            callees.iter().any(|c| *c == "fetch"),
            "expected callee fetch, got {callees:?}"
        );
        assert!(
            !callees.iter().any(|c| *c == "self" || *c == "client"),
            "receiver must not be callee, got {callees:?}"
        );
    }

    #[test]
    fn swift_typed_property_uses_binding_name_not_type() {
        let src = r#"
class Foo {
  var count: Int = 0
  var label: String = ""
}
"#;
        let plugin = SwiftPlugin::new().unwrap();
        let path = PathBuf::from("t.swift");
        let result = extract_all_single_pass(&plugin, &path, src.as_bytes()).unwrap();
        let props: Vec<_> = result
            .symbols
            .iter()
            .filter(|s| s.symbol_type == SymbolType::Variable)
            .map(|s| s.name.as_str())
            .collect();
        assert!(
            props.contains(&"count") && props.contains(&"label"),
            "expected property names count/label, got {props:?}"
        );
        assert!(
            !props.iter().any(|p| *p == "Int" || *p == "String"),
            "must not extract type annotation as name, got {props:?}"
        );
    }

    #[test]
    fn swift_extracts_inheritance_and_protocol_conformance() {
        let src = r#"
protocol OrderRepo {
  func save()
}
class BaseLedger {
  func save() {}
}
class OrderLedger: BaseLedger, OrderRepo {
  func run() {
    self.save()
  }
}
struct ValueLedger: OrderRepo {
  func save() {}
}
"#;
        let plugin = SwiftPlugin::new().unwrap();
        let path = PathBuf::from("ledger.swift");
        let result = extract_all_single_pass(&plugin, &path, src.as_bytes()).unwrap();
        assert!(
            result.relations.iter().any(|r| {
                r.relation_type == RelationType::Extends
                    && r.from == "OrderLedger"
                    && r.to == "BaseLedger"
            }),
            "expected OrderLedger Extends BaseLedger, got {:?}",
            result.relations
        );
        assert!(
            result.relations.iter().any(|r| {
                r.relation_type == RelationType::Implements
                    && r.from == "OrderLedger"
                    && r.to == "OrderRepo"
            }),
            "expected OrderLedger Implements OrderRepo, got {:?}",
            result.relations
        );
        assert!(
            result.relations.iter().any(|r| {
                r.relation_type == RelationType::Implements
                    && r.from == "ValueLedger"
                    && r.to == "OrderRepo"
            }),
            "expected ValueLedger Implements OrderRepo, got {:?}",
            result.relations
        );
    }
}
