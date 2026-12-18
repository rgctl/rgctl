//! Single-pass AST extraction for C# (`ScopeStack` + `KindDispatchTable`).

use crate::plugin::{CSharpPlugin, ExtractCtx};
use rgctl_plugin_api::*;
use rgctl_plugin_api::{Error, Result};
use rgctl_plugin_helpers::record_symbol_spans;
use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::Node;

const MANIFEST_JSON: &str = include_str!("../csharp-ast-coverage.json");

/// Plugin-handled AST kinds (source of truth for declared_ast_handlers).
const HANDLED_KINDS: &[(&str, HandlerMask)] = &[
    ("accessor_declaration", HandlerMask::SYMBOL),
    ("and_pattern", HandlerMask::AST_SKELETON),
    ("anonymous_method_expression", HandlerMask::SYMBOL),
    (
        "anonymous_object_creation_expression",
        HandlerMask::RELATION,
    ),
    ("argument", HandlerMask::AST_SKELETON),
    ("argument_list", HandlerMask::AST_SKELETON),
    ("array_creation_expression", HandlerMask::RELATION),
    ("arrow_expression_clause", HandlerMask::AST_SKELETON),
    ("as_expression", HandlerMask::CFG_STMT),
    ("assignment_expression", HandlerMask::AST_SKELETON),
    ("attribute", HandlerMask::RELATION),
    ("await_expression", HandlerMask::CFG_STMT),
    ("base_list", HandlerMask::RELATION),
    ("binary_expression", HandlerMask::CFG_STMT),
    ("block", HandlerMask::CFG_STMT),
    ("bracketed_argument_list", HandlerMask::AST_SKELETON),
    ("bracketed_parameter_list", HandlerMask::AST_SKELETON),
    ("break_statement", HandlerMask::CFG_STMT),
    ("catch_clause", HandlerMask::CFG_STMT),
    ("catch_declaration", HandlerMask::CFG_STMT),
    ("catch_filter_clause", HandlerMask::CFG_STMT),
    ("checked_expression", HandlerMask::CFG_STMT),
    ("checked_statement", HandlerMask::CFG_STMT),
    ("class_declaration", HandlerMask::SYMBOL),
    ("collection_element", HandlerMask::AST_SKELETON),
    ("collection_expression", HandlerMask::CFG_STMT),
    ("conditional_access_expression", HandlerMask::RELATION),
    ("conditional_expression", HandlerMask::CFG_STMT),
    ("constant_pattern", HandlerMask::AST_SKELETON),
    ("constructor_constraint", HandlerMask::AST_SKELETON),
    ("constructor_declaration", HandlerMask::SYMBOL),
    ("constructor_initializer", HandlerMask::AST_SKELETON),
    ("continue_statement", HandlerMask::CFG_STMT),
    ("conversion_operator_declaration", HandlerMask::SYMBOL),
    ("declaration_expression", HandlerMask::AST_SKELETON),
    ("declaration_pattern", HandlerMask::AST_SKELETON),
    ("default_expression", HandlerMask::AST_SKELETON),
    ("delegate_declaration", HandlerMask::SYMBOL),
    ("destructor_declaration", HandlerMask::SYMBOL),
    ("discard", HandlerMask::AST_SKELETON),
    ("do_statement", HandlerMask::CFG_STMT),
    ("element_access_expression", HandlerMask::RELATION),
    ("element_binding_expression", HandlerMask::AST_SKELETON),
    ("empty_statement", HandlerMask::CFG_STMT),
    ("enum_declaration", HandlerMask::SYMBOL),
    ("enum_member_declaration", HandlerMask::SYMBOL),
    ("event_declaration", HandlerMask::SYMBOL),
    ("event_field_declaration", HandlerMask::SYMBOL),
    ("expression_element", HandlerMask::AST_SKELETON),
    ("extern_alias_directive", HandlerMask::RELATION),
    ("field_declaration", HandlerMask::SYMBOL),
    ("file_scoped_namespace_declaration", HandlerMask::SYMBOL),
    ("finally_clause", HandlerMask::CFG_STMT),
    ("fixed_statement", HandlerMask::CFG_STMT),
    ("for_statement", HandlerMask::CFG_STMT),
    ("foreach_statement", HandlerMask::CFG_STMT),
    ("from_clause", HandlerMask::CFG_STMT),
    ("function_pointer_parameter", HandlerMask::AST_SKELETON),
    ("global_attribute", HandlerMask::RELATION),
    ("global_statement", HandlerMask::CFG_STMT),
    ("goto_statement", HandlerMask::CFG_STMT),
    ("group_clause", HandlerMask::CFG_STMT),
    ("if_statement", HandlerMask::CFG_STMT),
    ("implicit_array_creation_expression", HandlerMask::RELATION),
    ("implicit_object_creation_expression", HandlerMask::RELATION),
    ("implicit_parameter", HandlerMask::AST_SKELETON),
    ("implicit_stackalloc_expression", HandlerMask::RELATION),
    ("indexer_declaration", HandlerMask::SYMBOL),
    ("initializer_expression", HandlerMask::AST_SKELETON),
    ("interface_declaration", HandlerMask::SYMBOL),
    ("interpolation_alignment_clause", HandlerMask::AST_SKELETON),
    ("interpolation_format_clause", HandlerMask::AST_SKELETON),
    ("invocation_expression", HandlerMask::RELATION),
    ("is_expression", HandlerMask::CFG_STMT),
    ("is_pattern_expression", HandlerMask::CFG_STMT),
    ("join_clause", HandlerMask::CFG_STMT),
    ("join_into_clause", HandlerMask::CFG_STMT),
    ("labeled_statement", HandlerMask::CFG_STMT),
    ("lambda_expression", HandlerMask::SYMBOL),
    ("let_clause", HandlerMask::CFG_STMT),
    ("list_pattern", HandlerMask::AST_SKELETON),
    ("local_declaration_statement", HandlerMask::AST_SKELETON),
    ("local_function_statement", HandlerMask::SYMBOL),
    ("lock_statement", HandlerMask::CFG_STMT),
    ("makeref_expression", HandlerMask::AST_SKELETON),
    ("member_access_expression", HandlerMask::RELATION),
    ("member_binding_expression", HandlerMask::AST_SKELETON),
    ("method_declaration", HandlerMask::SYMBOL),
    ("namespace_declaration", HandlerMask::SYMBOL),
    ("negated_pattern", HandlerMask::AST_SKELETON),
    ("object_creation_expression", HandlerMask::RELATION),
    ("operator_declaration", HandlerMask::SYMBOL),
    ("or_pattern", HandlerMask::AST_SKELETON),
    ("order_by_clause", HandlerMask::CFG_STMT),
    ("parameter", HandlerMask::AST_SKELETON),
    ("parameter_list", HandlerMask::AST_SKELETON),
    ("parenthesized_pattern", HandlerMask::AST_SKELETON),
    (
        "parenthesized_variable_designation",
        HandlerMask::AST_SKELETON,
    ),
    ("positional_pattern_clause", HandlerMask::AST_SKELETON),
    ("postfix_unary_expression", HandlerMask::CFG_STMT),
    ("prefix_unary_expression", HandlerMask::CFG_STMT),
    ("primary_constructor_base_type", HandlerMask::AST_SKELETON),
    ("property_declaration", HandlerMask::SYMBOL),
    ("property_pattern_clause", HandlerMask::AST_SKELETON),
    ("query_expression", HandlerMask::CFG_STMT),
    ("range_expression", HandlerMask::CFG_STMT),
    ("record_declaration", HandlerMask::SYMBOL),
    ("recursive_pattern", HandlerMask::AST_SKELETON),
    ("ref_expression", HandlerMask::AST_SKELETON),
    ("reftype_expression", HandlerMask::AST_SKELETON),
    ("refvalue_expression", HandlerMask::AST_SKELETON),
    ("relational_pattern", HandlerMask::AST_SKELETON),
    ("return_statement", HandlerMask::CFG_STMT),
    ("select_clause", HandlerMask::CFG_STMT),
    ("sizeof_expression", HandlerMask::RELATION),
    ("spread_element", HandlerMask::AST_SKELETON),
    ("stackalloc_expression", HandlerMask::RELATION),
    ("struct_declaration", HandlerMask::SYMBOL),
    ("subpattern", HandlerMask::AST_SKELETON),
    ("switch_body", HandlerMask::CFG_STMT),
    ("switch_expression", HandlerMask::CFG_STMT),
    ("switch_expression_arm", HandlerMask::CFG_STMT),
    ("switch_section", HandlerMask::CFG_STMT),
    ("switch_statement", HandlerMask::CFG_STMT),
    ("throw_expression", HandlerMask::CFG_STMT),
    ("throw_statement", HandlerMask::CFG_STMT),
    ("try_statement", HandlerMask::CFG_STMT),
    ("tuple_element", HandlerMask::AST_SKELETON),
    ("tuple_expression", HandlerMask::AST_SKELETON),
    ("tuple_pattern", HandlerMask::AST_SKELETON),
    ("type_parameter", HandlerMask::AST_SKELETON),
    ("type_parameter_constraint", HandlerMask::AST_SKELETON),
    (
        "type_parameter_constraints_clause",
        HandlerMask::AST_SKELETON,
    ),
    ("type_parameter_list", HandlerMask::AST_SKELETON),
    ("type_pattern", HandlerMask::AST_SKELETON),
    ("typeof_expression", HandlerMask::RELATION),
    ("unary_expression", HandlerMask::CFG_STMT),
    ("unsafe_statement", HandlerMask::CFG_STMT),
    ("using_directive", HandlerMask::SYMBOL),
    ("using_statement", HandlerMask::CFG_STMT),
    ("variable_declaration", HandlerMask::AST_SKELETON),
    ("variable_declarator", HandlerMask::AST_SKELETON),
    ("when_clause", HandlerMask::CFG_STMT),
    ("where_clause", HandlerMask::CFG_STMT),
    ("while_statement", HandlerMask::CFG_STMT),
    ("with_expression", HandlerMask::CFG_STMT),
    ("with_initializer", HandlerMask::AST_SKELETON),
    ("yield_statement", HandlerMask::CFG_STMT),
];

const AST_MAX_DEPTH: usize = 2048;

static HANDLERS: OnceLock<AstHandlerTable> = OnceLock::new();
static DISPATCH: OnceLock<KindDispatchTable> = OnceLock::new();

fn csharp_grammar() -> tree_sitter::Language {
    tree_sitter_c_sharp::LANGUAGE.into()
}

/// Process-wide AST handler table (coverage sync + introspection).
pub fn csharp_ast_handlers() -> &'static AstHandlerTable {
    HANDLERS.get_or_init(|| handler_table_from_kinds(&csharp_grammar(), HANDLED_KINDS))
}

fn csharp_dispatch() -> &'static KindDispatchTable {
    DISPATCH.get_or_init(|| dispatch_table_from_manifest(&csharp_grammar(), MANIFEST_JSON))
}

struct PendingCall<'a> {
    node: Node<'a>,
    from_symbol_idx: usize,
    receiver_symbol_idx: Option<usize>,
}

enum Visit<'a> {
    Pre(Node<'a>, usize),
    LeaveScope,
    LeaveGuard,
    LeaveNamespace,
}

/// Single iterative DFS: symbols + deferred calls + complexity; then non-call relations.
pub fn extract_all_single_pass(
    plugin: &CSharpPlugin,
    file_path: &Path,
    source: &[u8],
) -> Result<ExtractAllResult> {
    let tree =
        parse_with_pool("csharp", csharp_grammar(), source).map_err(|e| Error::ParseError {
            file: file_path.to_path_buf(),
            line: 0,
            message: e,
        })?;
    let root = tree.root_node();
    let file_path_str = file_path.to_string_lossy();
    let dispatch = csharp_dispatch();

    let mut extract_ctx = ExtractCtx::default();
    plugin.seed_ctx_from_tree(root, source, &mut extract_ctx);

    let mut ctx = SinglePassCtx::new(dispatch);
    let mut lexical_targets =
        rgctl_plugin_api::LexicalCallTargets::with_semantics(&crate::semantics::SEMANTICS);
    let mut relations = Vec::new();
    let mut local_callables = crate::semantics::LocalCallables::default();
    let mut pending_calls: Vec<PendingCall<'_>> = Vec::new();

    let mut stack = vec![Visit::Pre(root, 0)];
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
            Visit::LeaveNamespace => {
                extract_ctx.pop_namespace();
            }
            Visit::Pre(node, depth) => {
                if depth > AST_MAX_DEPTH {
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

                if kind == "namespace_declaration" {
                    if let Some(ns) = crate::plugin::namespace_name(node, source) {
                        extract_ctx.push_qualified_namespace(&ns);
                        stack.push(Visit::LeaveNamespace);
                        if let Some(body) = node.child_by_field_name("body") {
                            for i in (0..body.child_count()).rev() {
                                if let Some(child) = body.child(i) {
                                    stack.push(Visit::Pre(child, depth + 1));
                                }
                            }
                        }
                    }
                    continue;
                }
                if kind == "file_scoped_namespace_declaration" {
                    // Namespace name was seeded into extract_ctx; members are compilation_unit siblings.
                    if let Some(ns) = crate::plugin::namespace_name(node, source) {
                        let mut symbol = Symbol {
                            name: ns.clone(),
                            symbol_type: SymbolType::Module,
                            qualified_name: Some(ns),
                            location: crate::plugin::source_location(node, &file_path_str),
                            signature: None,
                            return_type: None,
                            parameters: vec![],
                            fields: vec![],
                            modifiers: vec![],
                            documentation: None,
                            metadata: serde_json::json!({
                                "language": "csharp",
                                "file_scoped": true
                            }),
                            ..Default::default()
                        };
                        record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
                        ctx.symbols.push(symbol);
                    }
                    continue;
                }

                let mut pushed_scope = false;

                match kind {
                    "method_declaration" | "local_function_statement" => {
                        let sym =
                            plugin.extract_method(node, source, &file_path_str, &extract_ctx)?;
                        let index = ctx.symbols.len();
                        let owner = if kind == "local_function_statement" {
                            ctx.scopes
                                .current_function()
                                .and_then(|frame| frame.symbol_idx)
                        } else {
                            ctx.scopes.current_type().and_then(|frame| frame.symbol_idx)
                        };
                        ctx.symbols.push(sym);
                        if let Some(owner) = owner {
                            if kind == "local_function_statement" {
                                local_callables.qualify_local(
                                    node,
                                    source,
                                    &mut ctx.symbols,
                                    owner,
                                    index,
                                );
                            }
                            relations.push(crate::semantics::definition(
                                &ctx.symbols[owner],
                                &ctx.symbols[index],
                            ));
                        }
                        let sym = &ctx.symbols[index];
                        let params = sym.parameters.len() as u32;
                        let loc = ((node.end_position().row - node.start_position().row) + 1).max(1)
                            as u32;
                        let name = sym.name.clone();
                        let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
                        ctx.enter_scope(
                            if kind == "local_function_statement" {
                                ScopeKind::Function
                            } else {
                                ScopeKind::Method
                            },
                            Some(name),
                            qn.clone(),
                            node.start_byte(),
                            node.end_byte(),
                            true,
                        );
                        if let Some(ret) = node
                            .child_by_field_name("returns")
                            .or_else(|| node.child_by_field_name("type"))
                        {
                            rgctl_plugin_helpers::emit_type_refs(
                                ret,
                                &qn,
                                "csharp",
                                source,
                                &file_path_str,
                                &mut type_ref_stack,
                                &mut relations,
                            );
                        }
                        if let Some(params_node) = node.child_by_field_name("parameters") {
                            let mut pc = params_node.walk();
                            for param in params_node.children(&mut pc) {
                                if let Some(ty) = param.child_by_field_name("type") {
                                    rgctl_plugin_helpers::emit_type_refs(
                                        ty,
                                        &qn,
                                        "csharp",
                                        source,
                                        &file_path_str,
                                        &mut type_ref_stack,
                                        &mut relations,
                                    );
                                }
                            }
                        }
                        if let Some(f) = ctx.scopes.current_function_mut() {
                            f.complexity.cyclomatic = 1;
                            f.complexity.param_count = params;
                            f.complexity.loc = loc;
                        }
                        pushed_scope = true;
                    }
                    "constructor_declaration" => {
                        let sym = plugin.extract_constructor(
                            node,
                            source,
                            &file_path_str,
                            &extract_ctx,
                        )?;
                        let params = sym.parameters.len() as u32;
                        let loc = ((node.end_position().row - node.start_position().row) + 1).max(1)
                            as u32;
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
                    }
                    "delegate_declaration" => {
                        ctx.symbols.push(plugin.extract_delegate(
                            node,
                            source,
                            &file_path_str,
                            &extract_ctx,
                        )?);
                    }
                    "class_declaration" | "struct_declaration" => {
                        let sym = plugin.extract_type(
                            node,
                            source,
                            &file_path_str,
                            SymbolType::Class,
                            &extract_ctx,
                            serde_json::json!({}),
                        )?;
                        let name = sym.name.clone();
                        let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
                        ctx.symbols.push(sym);
                        ctx.enter_scope(
                            ScopeKind::Class,
                            Some(name),
                            qn,
                            node.start_byte(),
                            node.end_byte(),
                            true,
                        );
                        pushed_scope = true;
                    }
                    "record_declaration" => {
                        let sym = plugin.extract_type(
                            node,
                            source,
                            &file_path_str,
                            SymbolType::Class,
                            &extract_ctx,
                            serde_json::json!({ "is_record": true }),
                        )?;
                        let name = sym.name.clone();
                        let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
                        ctx.symbols.push(sym);
                        ctx.enter_scope(
                            ScopeKind::Class,
                            Some(name),
                            qn,
                            node.start_byte(),
                            node.end_byte(),
                            true,
                        );
                        pushed_scope = true;
                    }
                    "interface_declaration" => {
                        let sym = plugin.extract_type(
                            node,
                            source,
                            &file_path_str,
                            SymbolType::Interface,
                            &extract_ctx,
                            serde_json::json!({}),
                        )?;
                        let name = sym.name.clone();
                        let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
                        ctx.symbols.push(sym);
                        ctx.enter_scope(
                            ScopeKind::Interface,
                            Some(name),
                            qn,
                            node.start_byte(),
                            node.end_byte(),
                            true,
                        );
                        pushed_scope = true;
                    }
                    "enum_declaration" => {
                        let sym = plugin.extract_type(
                            node,
                            source,
                            &file_path_str,
                            SymbolType::Enum,
                            &extract_ctx,
                            serde_json::json!({}),
                        )?;
                        let name = sym.name.clone();
                        let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
                        ctx.symbols.push(sym);
                        ctx.enter_scope(
                            ScopeKind::Enum,
                            Some(name),
                            qn,
                            node.start_byte(),
                            node.end_byte(),
                            true,
                        );
                        pushed_scope = true;
                    }
                    "using_directive" => {
                        let text = node.utf8_text(source)?.trim().to_string();
                        extract_ctx.register_using(&text);
                        let mut symbol = Symbol {
                            name: text.clone(),
                            symbol_type: SymbolType::Import,
                            import_binding: crate::semantics::import_binding(node, source),
                            qualified_name: None,
                            location: crate::plugin::source_location(node, &file_path_str),
                            signature: None,
                            return_type: None,
                            parameters: vec![],
                            fields: vec![],
                            modifiers: vec![],
                            documentation: None,
                            metadata: serde_json::json!({ "language": "csharp" }),
                            ..Default::default()
                        };
                        record_symbol_spans(&mut symbol, node, node.child_by_field_name("name"));
                        ctx.symbols.push(symbol);
                    }
                    "field_declaration" => {
                        let owner_qn = ctx
                            .scopes
                            .current_type()
                            .map(|f| f.qualified_prefix.clone());
                        let mut has_const = false;
                        let mut has_static = false;
                        let mut has_readonly = false;
                        let mut vis = SymbolVisibility::Private;
                        let mut modifiers = Vec::new();
                        let mut fc = node.walk();
                        let mut var_decl = None;
                        for ch in node.children(&mut fc) {
                            match ch.kind() {
                                "modifier" => {
                                    if let Ok(m) = ch.utf8_text(source) {
                                        let m = m.trim();
                                        modifiers.push(m.to_string());
                                        match m {
                                            "const" => has_const = true,
                                            "static" => has_static = true,
                                            "readonly" => has_readonly = true,
                                            "public" => vis = SymbolVisibility::Public,
                                            "internal" | "protected" => {
                                                vis = SymbolVisibility::Internal
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                "variable_declaration" => var_decl = Some(ch),
                                _ => {}
                            }
                        }
                        if let Some(vd) = var_decl {
                            if let Some(owner) = owner_qn.as_deref()
                                && let Some(ty) = vd.child_by_field_name("type")
                            {
                                rgctl_plugin_helpers::emit_type_refs(
                                    ty,
                                    owner,
                                    "csharp",
                                    source,
                                    &file_path_str,
                                    &mut type_ref_stack,
                                    &mut relations,
                                );
                            }
                            if has_const || (has_static && has_readonly) {
                                let mut vc = vd.walk();
                                for d in vd.children(&mut vc) {
                                    if d.kind() != "variable_declarator" {
                                        continue;
                                    }
                                    let Some(name_node) =
                                        d.child_by_field_name("name").or_else(|| {
                                            let mut dc = d.walk();
                                            d.children(&mut dc).find(|c| c.kind() == "identifier")
                                        })
                                    else {
                                        continue;
                                    };
                                    let Ok(name) = name_node.utf8_text(source) else {
                                        continue;
                                    };
                                    let name = name.trim();
                                    if name.is_empty() {
                                        continue;
                                    }
                                    let qn = match owner_qn.as_deref() {
                                        Some(o) if !o.is_empty() => format!("{o}.{name}"),
                                        _ => name.to_string(),
                                    };
                                    let mut sym = Symbol {
                                        name: name.to_string(),
                                        symbol_type: SymbolType::Variable,
                                        qualified_name: Some(qn),
                                        location: crate::plugin::source_location(
                                            node,
                                            &file_path_str,
                                        ),
                                        signature: node.utf8_text(source).ok().map(|s| {
                                            s.lines().next().unwrap_or(s).trim().to_string()
                                        }),
                                        modifiers: modifiers.clone(),
                                        language: Some(std::borrow::Cow::Borrowed("csharp")),
                                        visibility: vis,
                                        ..Default::default()
                                    };
                                    record_symbol_spans(&mut sym, node, Some(name_node));
                                    ctx.symbols.push(sym);
                                }
                            }
                        }
                    }
                    "property_declaration" => {
                        if let Some(owner) = ctx
                            .scopes
                            .current_type()
                            .map(|f| f.qualified_prefix.as_str())
                            && let Some(ty) = node.child_by_field_name("type")
                        {
                            rgctl_plugin_helpers::emit_type_refs(
                                ty,
                                owner,
                                "csharp",
                                source,
                                &file_path_str,
                                &mut type_ref_stack,
                                &mut relations,
                            );
                        }
                    }
                    "indexer_declaration"
                    | "operator_declaration"
                    | "conversion_operator_declaration"
                    | "destructor_declaration"
                    | "accessor_declaration"
                    | "lambda_expression"
                    | "anonymous_method_expression" => {
                        ctx.symbols.push(plugin.extract_lightweight_callable(
                            node,
                            source,
                            &file_path_str,
                            &extract_ctx,
                        )?);
                    }
                    _ => {}
                }

                if CSHARP_CALL_KINDS.contains(&kind) {
                    if let Some(frame) = ctx.scopes.current_function() {
                        if let Some(idx) = frame.symbol_idx {
                            pending_calls.push(PendingCall {
                                node,
                                from_symbol_idx: idx,
                                receiver_symbol_idx: ctx
                                    .scopes
                                    .current_type()
                                    .and_then(|frame| frame.symbol_idx),
                            });
                        }
                    }
                }

                if ctx.scopes.current_function().is_some() {
                    match kind {
                        "if_statement"
                        | "while_statement"
                        | "for_statement"
                        | "foreach_statement"
                        | "catch_clause"
                        | "conditional_expression"
                        | "switch_expression"
                        | "switch_statement" => {
                            let delta = 1 + ctx
                                .scopes
                                .current_function()
                                .map(|f| f.complexity.cognitive_nesting)
                                .unwrap_or(0);
                            ctx.scopes.note_branch(delta);
                            if matches!(
                                kind,
                                "if_statement"
                                    | "while_statement"
                                    | "for_statement"
                                    | "foreach_statement"
                                    | "switch_statement"
                                    | "switch_expression"
                            ) {
                                ctx.scopes.enter_branch();
                                let depth_s = ctx.scopes.depth();
                                ctx.scopes.push(ScopeFrame::new(
                                    ScopeKind::GuardBlock,
                                    None,
                                    String::new(),
                                    node.start_byte(),
                                    node.end_byte(),
                                    depth_s,
                                ));
                                stack.push(Visit::LeaveGuard);
                            }
                        }
                        "switch_section" => {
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

                if pushed_scope {
                    stack.push(Visit::LeaveScope);
                }
                let child_start = stack.len();
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    stack.push(Visit::Pre(child, depth + 1));
                }
                stack[child_start..].reverse();
            }
        }
    }

    let import_visibility = lexical_targets.value_visibility();
    let mut import_calls = Vec::new();
    if !pending_calls.is_empty() {
        local_callables.index_fields(root, source, &ctx.symbols);
        let signatures = crate::signature::Index::new(root, source, &ctx.symbols);
        let call_index = CallFileIndex::new(file_path, &ctx.symbols);
        let import_index = rgctl_plugin_api::ImportCallIndex::new(&ctx.symbols);
        for pending in pending_calls {
            let identity_relation_start = relations.len();
            let Some(from_fn) = ctx.symbols.get(pending.from_symbol_idx) else {
                continue;
            };
            push_call_relation_from_indexed_with_binding(
                pending.node,
                source,
                file_path,
                &ctx.symbols,
                &call_index,
                from_fn,
                "csharp",
                crate::semantics::call_binding(pending.node),
                &mut relations,
            );
            local_callables.annotate_call(
                pending.node,
                source,
                crate::semantics::CallOwner {
                    from: from_fn,
                    receiver: pending
                        .receiver_symbol_idx
                        .and_then(|index| ctx.symbols.get(index)),
                },
                &import_visibility,
                &signatures,
                &import_index,
                &mut relations[identity_relation_start..],
            );
            rgctl_plugin_helpers::callable_identity::call(
                pending.node,
                source,
                rgctl_plugin_helpers::callable_identity::Policy::Csharp,
                ctx.symbols.get(pending.from_symbol_idx),
                &mut relations[identity_relation_start..],
            );
            signatures.annotate(
                pending.node,
                source,
                from_fn,
                &import_visibility,
                &mut relations[identity_relation_start..],
            );
            if let Some(import_call) = crate::semantics::import_call(
                &import_index,
                &import_visibility,
                pending.node,
                source,
            ) {
                for (offset, relation) in relations[identity_relation_start..].iter().enumerate() {
                    if relation.relation_type == RelationType::Calls {
                        import_calls.push((identity_relation_start + offset, import_call.clone()));
                    }
                }
            }
        }
    }

    plugin.collect_non_call_relations(
        root,
        source,
        file_path,
        &ctx.symbols,
        &extract_ctx,
        &mut relations,
    )?;

    rgctl_plugin_helpers::apply_framework_catalog(
        "csharp",
        source,
        Some(root),
        &mut ctx.symbols,
        &mut relations,
    );

    rgctl_plugin_helpers::callable_identity::finish(
        rgctl_plugin_helpers::callable_identity::Policy::Csharp,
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
                local_callables.attach_import_call(import_call, relation);
            }
        }
    }

    crate::semantics::finalize_dispatch(&mut relations);
    Ok(ExtractAllResult::from_parts(ctx.symbols, relations))
}
