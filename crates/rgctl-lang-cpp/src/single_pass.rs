//! Single-pass AST extraction for C++ (`ScopeStack` + `KindDispatchTable`).

use crate::depth;
use crate::plugin::{
    CppPlugin, collect_base_relations, enrich_cpp_namespace_hint, scoped_type_name,
    source_location, template_enclosed_type, type_definition_typedef_name, type_name,
    type_name_from_type_node, using_import_names,
};
use crate::semantics::ExecutionContext;
use rgctl_plugin_api::*;
use rgctl_plugin_api::{Error, Result};
use rgctl_plugin_helpers::record_symbol_spans;
use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::Node;

const MANIFEST_JSON: &str = include_str!("../cpp-ast-coverage.json");

/// Plugin-handled AST kinds (source of truth for declared_ast_handlers).
/// CfgStatement / AstSkeleton entries are declared for Tier-1 sync; CFG/PDG work
/// stays lazy in `rgctl-analysis` (no cold-discover alloc beyond existing complexity counters).
const HANDLED_KINDS: &[(&str, HandlerMask)] = &[
    ("alias_declaration", HandlerMask::SYMBOL),
    ("alignof_expression", HandlerMask::AST_SKELETON),
    ("assignment_expression", HandlerMask::AST_SKELETON),
    ("attribute_declaration", HandlerMask::RELATION),
    ("attributed_statement", HandlerMask::CFG_STMT),
    ("base_class_clause", HandlerMask::RELATION),
    ("binary_expression", HandlerMask::CFG_STMT),
    ("bitfield_clause", HandlerMask::AST_SKELETON),
    ("break_statement", HandlerMask::CFG_STMT),
    ("call_expression", HandlerMask::RELATION),
    ("case_statement", HandlerMask::CFG_STMT),
    ("cast_expression", HandlerMask::AST_SKELETON),
    ("catch_clause", HandlerMask::CFG_STMT),
    ("class_specifier", HandlerMask::SYMBOL),
    ("co_await_expression", HandlerMask::CFG_STMT),
    ("co_return_statement", HandlerMask::CFG_STMT),
    ("co_yield_statement", HandlerMask::CFG_STMT),
    ("comma_expression", HandlerMask::CFG_STMT),
    ("compound_statement", HandlerMask::CFG_STMT),
    ("concept_definition", HandlerMask::SYMBOL),
    ("condition_clause", HandlerMask::CFG_STMT),
    ("conditional_expression", HandlerMask::CFG_STMT),
    ("continue_statement", HandlerMask::CFG_STMT),
    ("declaration", HandlerMask::AST_SKELETON),
    ("default_method_clause", HandlerMask::AST_SKELETON),
    ("delete_expression", HandlerMask::RELATION),
    ("delete_method_clause", HandlerMask::AST_SKELETON),
    ("do_statement", HandlerMask::CFG_STMT),
    ("else_clause", HandlerMask::CFG_STMT),
    ("enum_specifier", HandlerMask::SYMBOL),
    ("enumerator", HandlerMask::SYMBOL),
    ("extension_expression", HandlerMask::AST_SKELETON),
    ("field_declaration", HandlerMask::SYMBOL),
    ("field_expression", HandlerMask::AST_SKELETON),
    ("fold_expression", HandlerMask::AST_SKELETON),
    ("for_range_loop", HandlerMask::CFG_STMT),
    ("for_statement", HandlerMask::CFG_STMT),
    ("friend_declaration", HandlerMask::RELATION),
    ("function_definition", HandlerMask::SYMBOL),
    ("generic_expression", HandlerMask::AST_SKELETON),
    ("gnu_asm_expression", HandlerMask::AST_SKELETON),
    ("goto_statement", HandlerMask::CFG_STMT),
    ("if_statement", HandlerMask::CFG_STMT),
    ("init_statement", HandlerMask::CFG_STMT),
    ("labeled_statement", HandlerMask::CFG_STMT),
    ("lambda_capture_initializer", HandlerMask::AST_SKELETON),
    ("lambda_capture_specifier", HandlerMask::AST_SKELETON),
    ("lambda_default_capture", HandlerMask::AST_SKELETON),
    ("lambda_expression", HandlerMask::SYMBOL),
    ("namespace_alias_definition", HandlerMask::SYMBOL),
    ("namespace_definition", HandlerMask::SYMBOL),
    ("new_expression", HandlerMask::RELATION),
    ("offsetof_expression", HandlerMask::AST_SKELETON),
    ("optional_parameter_declaration", HandlerMask::AST_SKELETON),
    (
        "optional_type_parameter_declaration",
        HandlerMask::AST_SKELETON,
    ),
    ("parameter_declaration", HandlerMask::AST_SKELETON),
    ("pointer_expression", HandlerMask::AST_SKELETON),
    ("preproc_call", HandlerMask::RELATION),
    ("preproc_directive", HandlerMask::CFG_STMT),
    ("preproc_if", HandlerMask::CFG_STMT),
    ("preproc_ifdef", HandlerMask::CFG_STMT),
    ("preproc_include", HandlerMask::RELATION),
    ("pure_virtual_clause", HandlerMask::AST_SKELETON),
    ("requires_clause", HandlerMask::AST_SKELETON),
    ("requires_expression", HandlerMask::AST_SKELETON),
    ("return_statement", HandlerMask::CFG_STMT),
    ("seh_except_clause", HandlerMask::CFG_STMT),
    ("seh_finally_clause", HandlerMask::CFG_STMT),
    ("seh_leave_statement", HandlerMask::CFG_STMT),
    ("seh_try_statement", HandlerMask::CFG_STMT),
    ("sizeof_expression", HandlerMask::AST_SKELETON),
    ("static_assert_declaration", HandlerMask::CFG_STMT),
    ("struct_specifier", HandlerMask::SYMBOL),
    ("subscript_expression", HandlerMask::AST_SKELETON),
    ("switch_statement", HandlerMask::CFG_STMT),
    ("template_declaration", HandlerMask::SYMBOL),
    ("template_function", HandlerMask::RELATION),
    ("template_method", HandlerMask::RELATION),
    (
        "template_template_parameter_declaration",
        HandlerMask::AST_SKELETON,
    ),
    ("throw_statement", HandlerMask::CFG_STMT),
    ("try_statement", HandlerMask::CFG_STMT),
    ("type_definition", HandlerMask::SYMBOL),
    ("type_parameter_declaration", HandlerMask::AST_SKELETON),
    ("unary_expression", HandlerMask::CFG_STMT),
    ("union_specifier", HandlerMask::SYMBOL),
    ("update_expression", HandlerMask::AST_SKELETON),
    ("using_declaration", HandlerMask::RELATION),
    ("variadic_parameter_declaration", HandlerMask::AST_SKELETON),
    (
        "variadic_type_parameter_declaration",
        HandlerMask::AST_SKELETON,
    ),
    ("while_statement", HandlerMask::CFG_STMT),
];

const AST_MAX_DEPTH: usize = 2048;

static HANDLERS: OnceLock<AstHandlerTable> = OnceLock::new();
static DISPATCH: OnceLock<KindDispatchTable> = OnceLock::new();

fn cpp_grammar() -> tree_sitter::Language {
    tree_sitter_cpp::LANGUAGE.into()
}

/// Process-wide AST handler table (coverage sync + introspection).
pub fn cpp_ast_handlers() -> &'static AstHandlerTable {
    HANDLERS.get_or_init(|| handler_table_from_kinds(&cpp_grammar(), HANDLED_KINDS))
}

fn cpp_dispatch() -> &'static KindDispatchTable {
    DISPATCH.get_or_init(|| dispatch_table_from_manifest(&cpp_grammar(), MANIFEST_JSON))
}

struct PendingCall<'a> {
    node: Node<'a>,
    from_symbol_idx: usize,
    scope: Option<String>,
}

enum Visit<'a> {
    Pre(
        Node<'a>,
        usize,
        Option<String>,
        ExecutionContext,
        Option<std::rc::Rc<str>>,
    ),
    LeaveScope,
    LeaveGuard,
}

/// Single iterative DFS: symbols + deferred calls + inheritance/new + complexity.
pub fn extract_all_single_pass(
    plugin: &CppPlugin,
    file_path: &Path,
    source: &[u8],
) -> Result<ExtractAllResult> {
    let tree = parse_with_pool("cpp", cpp_grammar(), source).map_err(|e| Error::ParseError {
        file: file_path.to_path_buf(),
        line: 0,
        message: e,
    })?;
    let root = tree.root_node();
    let file_path_str = file_path.to_string_lossy();
    let dispatch = cpp_dispatch();

    let mut ctx = SinglePassCtx::new(dispatch);
    let mut lexical_targets =
        rgctl_plugin_api::LexicalCallTargets::with_semantics(&crate::semantics::SEMANTICS);
    let mut relations = Vec::new();
    let mut pending_calls: Vec<PendingCall<'_>> = Vec::new();
    let mut lambda_identities = crate::semantics::LambdaIdentities::default();
    let mut depth_warned = false;

    let mut stack = vec![Visit::Pre(root, 0, None, ExecutionContext::ROOT, None)];
    let mut type_ref_stack: Vec<(Node<'_>, usize)> = Vec::new();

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
            Visit::Pre(node, depth, scope, execution, import_owner) => {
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

                // Passive type-token nodes also establish unevaluated operands.
                let execution = execution.at_node(node, source);
                lexical_targets.observe(node, source);
                let mask = rgctl_plugin_api::dispatch_lookup_tracked(dispatch, node.kind_id());
                if mask.is_passive() {
                    for i in (0..node.child_count()).rev() {
                        if let Some(child) = node.child(i) {
                            stack.push(Visit::Pre(
                                child,
                                depth + 1,
                                scope.clone(),
                                execution,
                                import_owner.clone(),
                            ));
                        }
                    }
                    continue;
                }
                let kind = node.kind();

                let next_scope = match kind {
                    "namespace_definition" => node
                        .child_by_field_name("name")
                        .and_then(|n| n.utf8_text(source).ok().map(str::to_string))
                        .map(|name| {
                            scope
                                .as_ref()
                                .map(|s| format!("{s}::{name}"))
                                .unwrap_or(name)
                        }),
                    "class_specifier" | "struct_specifier" => type_name(node, source),
                    _ => None,
                };
                let child_scope = next_scope.clone().or_else(|| scope.clone());
                let scope_for_fn = child_scope.as_deref();

                let mut pushed_scope = false;
                let first_symbol = ctx.symbols.len();
                match kind {
                    "function_definition" | "declaration" => {
                        let is_prototype =
                            kind == "declaration" && node.child_by_field_name("body").is_none();
                        if !is_prototype {
                            if let Some(mut sym) = plugin.extract_function(
                                node,
                                source,
                                &file_path_str,
                                scope_for_fn,
                            )? {
                                sym.modifiers = crate::plugin::method_modifiers(node, source);
                                let params = sym.parameters.len() as u32;
                                let loc = ((node.end_position().row - node.start_position().row)
                                    + 1)
                                .max(1) as u32;
                                let name = sym.name.clone();
                                let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
                                ctx.symbols.push(sym);
                                // Enter function scope when a body is present.
                                if kind == "function_definition"
                                    || node.child_by_field_name("body").is_some()
                                {
                                    ctx.enter_scope(
                                        ScopeKind::Function,
                                        Some(name),
                                        qn.clone(),
                                        node.start_byte(),
                                        node.end_byte(),
                                        true,
                                    );
                                    if let Some(f) = ctx.scopes.current_function_mut() {
                                        f.complexity.cyclomatic = 1;
                                        f.complexity.param_count = params;
                                        f.complexity.loc = loc;
                                    }
                                    if let Some(ty) = node.child_by_field_name("type") {
                                        rgctl_plugin_helpers::emit_type_refs(
                                            ty,
                                            &qn,
                                            "cpp",
                                            source,
                                            &file_path_str,
                                            &mut type_ref_stack,
                                            &mut relations,
                                        );
                                    }
                                    if let Some(mut decl) = node.child_by_field_name("declarator") {
                                        for _ in 0..8 {
                                            if decl.kind() == "function_declarator" {
                                                if let Some(plist) =
                                                    decl.child_by_field_name("parameters")
                                                {
                                                    let mut pc = plist.walk();
                                                    for p in plist.children(&mut pc) {
                                                        if p.kind() == "parameter_declaration"
                                                            && let Some(pt) =
                                                                p.child_by_field_name("type")
                                                        {
                                                            rgctl_plugin_helpers::emit_type_refs(
                                                                pt,
                                                                &qn,
                                                                "cpp",
                                                                source,
                                                                &file_path_str,
                                                                &mut type_ref_stack,
                                                                &mut relations,
                                                            );
                                                        }
                                                    }
                                                }
                                                break;
                                            }
                                            let Some(inner) =
                                                decl.child_by_field_name("declarator")
                                            else {
                                                break;
                                            };
                                            decl = inner;
                                        }
                                    }
                                    pushed_scope = true;
                                }
                            }
                        } else if kind == "declaration" && ctx.scopes.current_function().is_none() {
                            // Top-level / namespace `constexpr` or `const` variable declarations.
                            let mut has_const = false;
                            let mut has_constexpr = false;
                            let mut dc = node.walk();
                            for ch in node.children(&mut dc) {
                                if ch.kind() == "type_qualifier" {
                                    if let Ok(t) = ch.utf8_text(source) {
                                        match t.trim() {
                                            "const" => has_const = true,
                                            "constexpr" => has_constexpr = true,
                                            _ => {}
                                        }
                                    }
                                }
                            }
                            if has_const || has_constexpr {
                                let mut vc = node.walk();
                                for ch in node.children(&mut vc) {
                                    if ch.kind() != "init_declarator" {
                                        continue;
                                    }
                                    let Some(mut d) = ch.child_by_field_name("declarator") else {
                                        continue;
                                    };
                                    let mut is_fn_decl = false;
                                    for _ in 0..6 {
                                        if d.kind() == "function_declarator" {
                                            is_fn_decl = true;
                                            break;
                                        }
                                        if d.kind() == "identifier" {
                                            break;
                                        }
                                        if let Some(inner) = d.child_by_field_name("declarator") {
                                            d = inner;
                                        } else {
                                            break;
                                        }
                                    }
                                    if is_fn_decl || d.kind() != "identifier" {
                                        continue;
                                    }
                                    let Ok(name) = d.utf8_text(source) else {
                                        continue;
                                    };
                                    let name = name.trim();
                                    if name.is_empty() {
                                        continue;
                                    }
                                    let qn = match scope_for_fn {
                                        Some(sc) if !sc.is_empty() => format!("{sc}::{name}"),
                                        _ => name.to_string(),
                                    };
                                    let mut sym = Symbol {
                                        name: name.to_string(),
                                        symbol_type: SymbolType::Variable,
                                        qualified_name: Some(qn),
                                        location: SourceLocation {
                                            file: file_path_str.to_string(),
                                            start_line: node.start_position().row + 1,
                                            end_line: node.end_position().row + 1,
                                            start_column: node.start_position().column + 1,
                                            end_column: node.end_position().column + 1,
                                        },
                                        signature: node.utf8_text(source).ok().map(|s| {
                                            s.lines().next().unwrap_or(s).trim().to_string()
                                        }),
                                        modifiers: vec![if has_constexpr {
                                            "constexpr".to_string()
                                        } else {
                                            "const".to_string()
                                        }],
                                        language: Some(std::borrow::Cow::Borrowed("cpp")),
                                        ..Default::default()
                                    };
                                    rgctl_plugin_helpers::record_symbol_spans(
                                        &mut sym,
                                        node,
                                        Some(d),
                                    );
                                    ctx.symbols.push(sym);
                                }
                            }
                        }
                    }
                    "template_declaration" => {
                        if let Some(mut sym) =
                            plugin.extract_function(node, source, &file_path_str, scope_for_fn)?
                        {
                            sym.modifiers = crate::plugin::method_modifiers(node, source);
                            sym.metadata["is_template"] = serde_json::Value::Bool(true);
                            let params = sym.parameters.len() as u32;
                            let loc = ((node.end_position().row - node.start_position().row) + 1)
                                .max(1) as u32;
                            let name = sym.name.clone();
                            let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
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
                                f.complexity.param_count = params;
                                f.complexity.loc = loc;
                            }
                            pushed_scope = true;
                        } else if let Some(child) = template_enclosed_type(node) {
                            if type_name(child, source).is_some() {
                                let st = if child.kind() == "class_specifier" {
                                    SymbolType::Class
                                } else {
                                    SymbolType::Struct
                                };
                                let mut sym =
                                    plugin.extract_class(child, source, &file_path_str, st)?;
                                sym.metadata["is_template"] = serde_json::Value::Bool(true);
                                let name = sym.name.clone();
                                ctx.symbols.push(sym);
                                let sk = if st == SymbolType::Class {
                                    ScopeKind::Class
                                } else {
                                    ScopeKind::Struct
                                };
                                ctx.enter_scope(
                                    sk,
                                    Some(name.clone()),
                                    name,
                                    child.start_byte(),
                                    child.end_byte(),
                                    true,
                                );
                                pushed_scope = true;
                            }
                        }
                    }
                    "class_specifier" => {
                        if type_name(node, source).is_some() {
                            let sym = plugin.extract_class(
                                node,
                                source,
                                &file_path_str,
                                SymbolType::Class,
                            )?;
                            let name = sym.name.clone();
                            ctx.symbols.push(sym);
                            ctx.enter_scope(
                                ScopeKind::Class,
                                Some(name.clone()),
                                name.clone(),
                                node.start_byte(),
                                node.end_byte(),
                                true,
                            );
                            pushed_scope = true;

                            let mut cursor = node.walk();
                            for child in node.children(&mut cursor) {
                                if child.kind() == "base_class_clause" {
                                    collect_base_relations(
                                        &name,
                                        child,
                                        source,
                                        file_path,
                                        &mut relations,
                                    );
                                }
                            }
                        }
                    }
                    "struct_specifier" => {
                        if type_name(node, source).is_some() {
                            let sym = plugin.extract_class(
                                node,
                                source,
                                &file_path_str,
                                SymbolType::Struct,
                            )?;
                            let name = sym.name.clone();
                            ctx.symbols.push(sym);
                            ctx.enter_scope(
                                ScopeKind::Struct,
                                Some(name.clone()),
                                name.clone(),
                                node.start_byte(),
                                node.end_byte(),
                                true,
                            );
                            pushed_scope = true;

                            let mut cursor = node.walk();
                            for child in node.children(&mut cursor) {
                                if child.kind() == "base_class_clause" {
                                    collect_base_relations(
                                        &name,
                                        child,
                                        source,
                                        file_path,
                                        &mut relations,
                                    );
                                }
                            }
                        }
                    }
                    "enum_specifier" => {
                        if type_name(node, source).is_some() {
                            let sym = plugin.extract_class(
                                node,
                                source,
                                &file_path_str,
                                SymbolType::Enum,
                            )?;
                            let name = sym.name.clone();
                            ctx.symbols.push(sym);
                            ctx.enter_scope(
                                ScopeKind::Enum,
                                Some(name.clone()),
                                name,
                                node.start_byte(),
                                node.end_byte(),
                                true,
                            );
                            pushed_scope = true;
                        }
                    }
                    "field_declaration" => {
                        if let Some(owner) = ctx
                            .scopes
                            .current_type()
                            .map(|f| f.qualified_prefix.as_str())
                            && let Some(ty) = node.child_by_field_name("type")
                        {
                            rgctl_plugin_helpers::emit_type_refs(
                                ty,
                                owner,
                                "cpp",
                                source,
                                &file_path_str,
                                &mut type_ref_stack,
                                &mut relations,
                            );
                        }
                    }
                    "type_definition" => {
                        let typedef_name = type_definition_typedef_name(node, source);
                        let mut cursor = node.walk();
                        for child in node.children(&mut cursor) {
                            if matches!(child.kind(), "class_specifier" | "struct_specifier")
                                && type_name(child, source).is_some()
                            {
                                let st = if child.kind() == "class_specifier" {
                                    SymbolType::Class
                                } else {
                                    SymbolType::Struct
                                };
                                ctx.symbols.push(plugin.extract_class(
                                    child,
                                    source,
                                    &file_path_str,
                                    st,
                                )?);
                            } else if child.kind() == "union_specifier"
                                && (type_name(child, source).is_some() || typedef_name.is_some())
                            {
                                if let Some(sym) = depth::extract_union_specifier_named(
                                    child,
                                    source,
                                    &file_path_str,
                                    &ctx.scopes,
                                    typedef_name.as_deref(),
                                ) {
                                    ctx.symbols.push(sym);
                                }
                            }
                        }
                    }
                    "namespace_definition" => {
                        if let Some(sym) =
                            depth::extract_namespace_definition(node, source, &file_path_str)
                        {
                            ctx.symbols.push(sym);
                        }
                        let name = next_scope.clone();
                        let qn = name.clone().unwrap_or_default();
                        ctx.enter_scope(
                            ScopeKind::Module,
                            name,
                            qn,
                            node.start_byte(),
                            node.end_byte(),
                            false,
                        );
                        pushed_scope = true;
                    }
                    "alias_declaration" => {
                        if let Some(sym) = depth::extract_alias_declaration(
                            node,
                            source,
                            &file_path_str,
                            &ctx.scopes,
                        ) {
                            ctx.symbols.push(sym);
                        }
                    }
                    "concept_definition" => {
                        if let Some(sym) = depth::extract_concept_definition(
                            node,
                            source,
                            &file_path_str,
                            &ctx.scopes,
                        ) {
                            ctx.symbols.push(sym);
                        }
                    }
                    "union_specifier" => {
                        if let Some(sym) = depth::extract_union_specifier(
                            node,
                            source,
                            &file_path_str,
                            &ctx.scopes,
                        ) {
                            let name = sym.name.clone();
                            let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
                            ctx.symbols.push(sym);
                            ctx.enter_scope(
                                ScopeKind::Struct,
                                Some(name),
                                qn,
                                node.start_byte(),
                                node.end_byte(),
                                true,
                            );
                            pushed_scope = true;
                        }
                    }
                    "preproc_include" => {
                        let text = node.utf8_text(source)?.trim().to_string();
                        let mut symbol = Symbol {
                            name: text,
                            symbol_type: SymbolType::Import,
                            import_binding: crate::semantics::import_binding(node, source).map(
                                |mut binding| {
                                    binding.scope_owner = import_owner.as_deref().map(Into::into);
                                    binding
                                },
                            ),
                            qualified_name: None,
                            location: source_location(node, &file_path_str),
                            signature: None,
                            return_type: None,
                            parameters: vec![],
                            fields: vec![],
                            modifiers: vec![],
                            documentation: None,
                            metadata: serde_json::json!({ "language": "cpp" }),
                            ..Default::default()
                        };
                        record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
                        ctx.symbols.push(symbol);
                    }
                    "using_declaration" => {
                        let (name, qualified) = using_import_names(node, source);
                        let mut symbol = Symbol {
                            name: name.clone(),
                            symbol_type: SymbolType::Import,
                            import_binding: crate::semantics::import_binding(node, source).map(
                                |mut binding| {
                                    binding.scope_owner = import_owner.as_deref().map(Into::into);
                                    binding
                                },
                            ),
                            qualified_name: qualified,
                            location: source_location(node, &file_path_str),
                            signature: Some(node.utf8_text(source)?.trim().to_string()),
                            return_type: None,
                            parameters: vec![],
                            fields: vec![],
                            modifiers: vec![],
                            documentation: None,
                            metadata: serde_json::json!({ "language": "cpp", "import_kind": "using" }),
                            ..Default::default()
                        };
                        record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
                        ctx.symbols.push(symbol);
                        if let Some(rel) =
                            depth::using_declaration_relation(node, source, &file_path_str)
                        {
                            relations.push(rel);
                        }
                    }
                    "new_expression" if execution.evaluated => {
                        if let Some(from_fn) =
                            execution.owner.and_then(|index| ctx.symbols.get(index))
                        {
                            let from = from_fn
                                .qualified_name
                                .clone()
                                .unwrap_or_else(|| from_fn.name.clone());
                            if let Some(type_node) = node.child_by_field_name("type") {
                                if let Some(target) = type_name_from_type_node(type_node, source) {
                                    let scoped = scoped_type_name(type_node, source)
                                        .unwrap_or_else(|| target.clone());
                                    relations.push(Relation {
                                        from,
                                        to: target,
                                        relation_type: RelationType::Instantiates,
                                        location: source_location(node, &file_path_str),
                                        metadata: serde_json::json!({
                                            "language": "cpp",
                                            "is_array": node.child_by_field_name("declarator").is_some(),
                                        }),
                                        to_qualified_hint: Some(scoped),
                                        to_type_hint: None,
                                     ..Default::default() });
                                }
                            }
                        }
                    }
                    "lambda_expression" => {
                        let identity =
                            lambda_identities.next(execution.owner, &ctx.symbols, &ctx.scopes);
                        if let Some(mut sym) =
                            depth::extract_lambda_expression(node, source, &file_path_str, identity)
                        {
                            let params = 0u32;
                            let loc = ((node.end_position().row - node.start_position().row) + 1)
                                .max(1) as u32;
                            let name = sym.name.clone();
                            let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
                            sym.metadata["is_lambda"] = serde_json::Value::Bool(true);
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
                                f.complexity.param_count = params;
                                f.complexity.loc = loc;
                            }
                            pushed_scope = true;
                        }
                    }
                    "namespace_alias_definition" => {
                        if let Some(mut sym) = depth::extract_namespace_alias(
                            node,
                            source,
                            &file_path_str,
                            &ctx.scopes,
                        ) {
                            if let Some(binding) = sym.import_binding.as_mut() {
                                binding.scope_owner = import_owner.as_deref().map(Into::into);
                            }
                            ctx.symbols.push(sym);
                        }
                    }
                    "friend_declaration" => {
                        if let Some(rel) =
                            depth::friend_declaration_relation(node, source, &file_path_str)
                        {
                            relations.push(rel);
                        }
                    }
                    "delete_expression" if execution.evaluated => {
                        let from = execution
                            .owner
                            .and_then(|index| ctx.symbols.get(index))
                            .map(|f| f.qualified_name.clone().unwrap_or_else(|| f.name.clone()))
                            .unwrap_or_else(|| file_path_str.to_string());
                        if let Some(rel) =
                            depth::delete_expression_relation(node, source, &file_path_str, &from)
                        {
                            relations.push(rel);
                        }
                    }
                    "attribute_declaration" | "preproc_call" => {
                        let text = node.utf8_text(source)?.trim().to_string();
                        if !text.is_empty() {
                            relations.push(Relation {
                                from: file_path_str.to_string(),
                                to: text,
                                relation_type: RelationType::Uses,
                                location: source_location(node, &file_path_str),
                                metadata: serde_json::json!({
                                    "language": "cpp",
                                    "kind": kind,
                                }),
                                to_qualified_hint: None,
                                to_type_hint: None,
                                ..Default::default()
                            });
                        }
                    }
                    _ => {}
                }

                if execution.evaluated && CPP_CALL_KINDS.contains(&kind) {
                    if let Some(index) = execution.owner {
                        pending_calls.push(PendingCall {
                            node,
                            from_symbol_idx: index,
                            scope: child_scope.clone(),
                        });
                    }
                }

                if execution.evaluated && ctx.scopes.current_function().is_some() {
                    match kind {
                        "if_statement"
                        | "switch_statement"
                        | "while_statement"
                        | "for_statement"
                        | "for_range_loop"
                        | "do_statement"
                        | "conditional_expression"
                        | "catch_clause" => {
                            let delta = 1 + ctx
                                .scopes
                                .current_function()
                                .map(|f| f.complexity.cognitive_nesting)
                                .unwrap_or(0);
                            ctx.scopes.note_branch(delta);
                            ctx.scopes.enter_branch();
                            let d = ctx.scopes.depth();
                            ctx.scopes.push(ScopeFrame::new(
                                ScopeKind::GuardBlock,
                                None,
                                String::new(),
                                node.start_byte(),
                                node.end_byte(),
                                d,
                            ));
                            stack.push(Visit::LeaveGuard);
                        }
                        "case_statement" => {
                            let delta = 1 + ctx
                                .scopes
                                .current_function()
                                .map(|f| f.complexity.cognitive_nesting)
                                .unwrap_or(0);
                            ctx.scopes.note_branch(delta);
                        }
                        "return_statement" => {
                            ctx.scopes.note_return();
                        }
                        _ => {}
                    }
                }

                let child_import_owner = crate::semantics::child_import_owner(
                    import_owner.as_deref(),
                    node,
                    source,
                    ctx.symbols.get(first_symbol),
                )
                .or(import_owner);

                if pushed_scope {
                    stack.push(Visit::LeaveScope);
                }

                let callable_owner = if pushed_scope
                    && matches!(
                        kind,
                        "function_definition" | "template_declaration" | "lambda_expression"
                    ) {
                    ctx.scopes
                        .current_function()
                        .and_then(|frame| frame.symbol_idx)
                } else {
                    None
                };

                // `#if 0` / `#if false`: skip the dead arm but still walk `#else` / `#elif`.
                let dead_preproc = matches!(kind, "preproc_if" | "preproc_ifdef")
                    && is_dead_preproc_condition(node, source);
                let child_start = stack.len();
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if dead_preproc && !matches!(child.kind(), "preproc_else" | "preproc_elif") {
                        continue;
                    }
                    stack.push(Visit::Pre(
                        child,
                        depth + 1,
                        child_scope.clone(),
                        execution.for_child(node, child, callable_owner),
                        child_import_owner.clone(),
                    ));
                }
                stack[child_start..].reverse();
            }
        }
    }

    let call_file_index = CallFileIndex::new(file_path, &ctx.symbols);
    let field_chains = crate::semantics::CppFieldChains::new(&ctx.symbols);
    let import_index = rgctl_plugin_api::ImportCallIndex::new(&ctx.symbols);
    let import_visibility = lexical_targets.value_visibility();
    let mut import_calls = Vec::new();
    for pending in pending_calls {
        let identity_relation_start = relations.len();
        let Some(from_fn) = ctx.symbols.get(pending.from_symbol_idx) else {
            continue;
        };
        let before = relations.len();
        push_call_relation_from_indexed(
            pending.node,
            source,
            file_path,
            &ctx.symbols,
            &call_file_index,
            from_fn,
            "cpp",
            &mut relations,
        );
        if relations.len() > before {
            if let Some(rel) = relations.last_mut() {
                if let Some(scope) = pending.scope.as_deref() {
                    if let Some(func) = pending.node.child_by_field_name("function") {
                        if rel.to_qualified_hint.is_none() && func.kind() == "identifier" {
                            let callee = func.utf8_text(source).ok().unwrap_or("").trim();
                            if !callee.is_empty() {
                                rel.to_qualified_hint = Some(format!("{scope}::{callee}"));
                                rel.inferred_callable_owner = true;
                            }
                        } else if let Some(hint) = rel.to_qualified_hint.clone() {
                            if let Some(enriched) = enrich_cpp_namespace_hint(&hint, scope) {
                                rel.to_qualified_hint = Some(enriched);
                            }
                        }
                    }
                }
            }
            field_chains.annotate(
                pending.node,
                source,
                from_fn,
                pending.scope.as_deref(),
                &mut relations[before..],
            );
        }
        rgctl_plugin_helpers::callable_identity::call(
            pending.node,
            source,
            rgctl_plugin_helpers::callable_identity::Policy::Cpp,
            ctx.symbols.get(pending.from_symbol_idx),
            &mut relations[identity_relation_start..],
        );
        if let Some(import_call) =
            crate::semantics::import_call(&import_index, &import_visibility, pending.node, source)
        {
            for (offset, relation) in relations[identity_relation_start..].iter().enumerate() {
                if relation.relation_type == RelationType::Calls {
                    import_calls.push((identity_relation_start + offset, import_call.clone()));
                }
            }
        }
    }

    rgctl_plugin_helpers::callable_identity::finish(
        rgctl_plugin_helpers::callable_identity::Policy::Cpp,
        &mut ctx.symbols,
        &mut relations,
    );

    lexical_targets.apply_with_visibility(
        file_path,
        &ctx.symbols,
        &mut relations,
        &import_visibility,
    );
    for (index, import_call) in import_calls {
        if let Some(relation) = relations.get_mut(index) {
            if !relation.indirect_call {
                relation.import_call = Some(Box::new(import_call));
            }
        }
    }

    Ok(ExtractAllResult::from_parts(ctx.symbols, relations))
}

/// Literal `0` / `false` preprocessor conditions (CFG / extract dead-branch prune).
fn is_dead_preproc_condition(node: Node<'_>, source: &[u8]) -> bool {
    let cond = node
        .child_by_field_name("condition")
        .or_else(|| node.named_child(0));
    let Some(cond) = cond else {
        return false;
    };
    let text = cond
        .utf8_text(source)
        .unwrap_or("")
        .trim()
        .trim_matches(|c: char| c == '(' || c == ')');
    matches!(text, "0" | "false" | "FALSE")
}
