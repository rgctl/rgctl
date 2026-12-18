//! Single-pass AST extraction for Go (`ScopeStack` + `KindDispatchTable`).

use crate::plugin::GoPlugin;
use rgctl_plugin_api::*;
use rgctl_plugin_api::{Error, Result};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::Node;

const MANIFEST_JSON: &str = include_str!("../go-ast-coverage.json");

/// Plugin-handled AST kinds (source of truth for declared_ast_handlers).
/// Keep in sync with non-Literal active handlers in `go-ast-coverage.json`.
const HANDLED_KINDS: &[(&str, HandlerMask)] = &[
    ("assignment_statement", HandlerMask::AST_SKELETON),
    ("binary_expression", HandlerMask::CFG_STMT),
    ("block", HandlerMask::CFG_STMT),
    ("break_statement", HandlerMask::CFG_STMT),
    ("call_expression", HandlerMask::RELATION),
    ("communication_case", HandlerMask::CFG_STMT),
    ("const_declaration", HandlerMask::SYMBOL),
    ("const_spec", HandlerMask::SYMBOL),
    ("continue_statement", HandlerMask::CFG_STMT),
    ("dec_statement", HandlerMask::CFG_STMT),
    ("default_case", HandlerMask::CFG_STMT),
    ("defer_statement", HandlerMask::CFG_STMT),
    ("empty_statement", HandlerMask::CFG_STMT),
    ("expression_case", HandlerMask::CFG_STMT),
    ("expression_switch_statement", HandlerMask::CFG_STMT),
    ("fallthrough_statement", HandlerMask::CFG_STMT),
    ("field_declaration", HandlerMask::SYMBOL),
    ("for_clause", HandlerMask::CFG_STMT),
    ("for_statement", HandlerMask::CFG_STMT),
    ("function_declaration", HandlerMask::SYMBOL),
    ("func_literal", HandlerMask::SYMBOL),
    ("go_statement", HandlerMask::CFG_STMT),
    ("goto_statement", HandlerMask::CFG_STMT),
    ("if_statement", HandlerMask::CFG_STMT),
    ("import_declaration", HandlerMask::RELATION),
    ("import_spec", HandlerMask::RELATION),
    ("import_spec_list", HandlerMask::RELATION),
    ("inc_statement", HandlerMask::CFG_STMT),
    ("index_expression", HandlerMask::RELATION),
    ("labeled_statement", HandlerMask::CFG_STMT),
    ("method_declaration", HandlerMask::SYMBOL),
    ("method_elem", HandlerMask::SYMBOL),
    ("package_clause", HandlerMask::AST_SKELETON),
    ("parameter_declaration", HandlerMask::AST_SKELETON),
    ("parameter_list", HandlerMask::AST_SKELETON),
    ("range_clause", HandlerMask::CFG_STMT),
    ("receive_statement", HandlerMask::CFG_STMT),
    ("return_statement", HandlerMask::CFG_STMT),
    ("select_statement", HandlerMask::CFG_STMT),
    ("selector_expression", HandlerMask::RELATION),
    ("send_statement", HandlerMask::CFG_STMT),
    ("short_var_declaration", HandlerMask::AST_SKELETON),
    ("slice_expression", HandlerMask::RELATION),
    ("type_alias", HandlerMask::SYMBOL),
    ("type_arguments", HandlerMask::AST_SKELETON),
    ("type_assertion_expression", HandlerMask::AST_SKELETON),
    ("type_case", HandlerMask::CFG_STMT),
    ("type_constraint", HandlerMask::AST_SKELETON),
    ("type_conversion_expression", HandlerMask::AST_SKELETON),
    ("type_declaration", HandlerMask::SYMBOL),
    ("type_elem", HandlerMask::SYMBOL),
    ("type_parameter_declaration", HandlerMask::AST_SKELETON),
    ("type_parameter_list", HandlerMask::AST_SKELETON),
    ("type_spec", HandlerMask::SYMBOL),
    ("type_switch_statement", HandlerMask::CFG_STMT),
    ("unary_expression", HandlerMask::CFG_STMT),
    ("var_declaration", HandlerMask::SYMBOL),
    ("var_spec", HandlerMask::SYMBOL),
    ("variadic_parameter_declaration", HandlerMask::AST_SKELETON),
];

const AST_MAX_DEPTH: usize = 2048;

static HANDLERS: OnceLock<AstHandlerTable> = OnceLock::new();
static DISPATCH: OnceLock<KindDispatchTable> = OnceLock::new();

fn go_grammar() -> tree_sitter::Language {
    tree_sitter_go::LANGUAGE.into()
}

/// Process-wide AST handler table (coverage sync + introspection).
pub fn go_ast_handlers() -> &'static AstHandlerTable {
    HANDLERS.get_or_init(|| handler_table_from_kinds(&go_grammar(), HANDLED_KINDS))
}

fn go_dispatch() -> &'static KindDispatchTable {
    DISPATCH.get_or_init(|| dispatch_table_from_manifest(&go_grammar(), MANIFEST_JSON))
}

/// Pending call site: flush after the full symbol list exists (forward refs).
struct PendingCall<'a> {
    node: Node<'a>,
    from_symbol_idx: usize,
}

enum Visit<'a> {
    Pre(Node<'a>, usize),
    /// Pop one scope frame pushed on the matching Pre.
    LeaveScope,
    LeaveInitializer,
    /// Pop a control-flow GuardBlock and decrement cognitive nesting.
    LeaveGuard,
}

fn extract_type_declaration_symbols(
    plugin: &GoPlugin,
    node: Node,
    source: &[u8],
    file_path: &str,
    symbols: &mut Vec<Symbol>,
) -> Result<()> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            // Go 1.9+ `type ID = string` uses `type_alias`, not `type_spec`.
            "type_alias" => {
                if let Some(alias) = plugin.extract_type_alias(child, source, file_path)? {
                    symbols.push(alias);
                }
            }
            "type_spec" => {
                let mut handled = false;
                let mut spec_cursor = child.walk();
                for spec_child in child.children(&mut spec_cursor) {
                    match spec_child.kind() {
                        "struct_type" => {
                            let mut st = plugin.extract_struct(child, source, file_path)?;
                            if let Some(tp) = plugin.type_params_of(child, source) {
                                st.metadata["type_params"] = serde_json::Value::String(tp);
                            }
                            symbols.push(st);
                            handled = true;
                            break;
                        }
                        "interface_type" => {
                            let iface = plugin.extract_interface(child, source, file_path)?;
                            let iface_name = iface.name.clone();
                            symbols.push(iface);
                            let methods = plugin.extract_interface_methods(
                                spec_child,
                                &iface_name,
                                source,
                                file_path,
                                symbols,
                            )?;
                            symbols.extend(methods);
                            handled = true;
                            break;
                        }
                        _ => {}
                    }
                }
                if !handled {
                    if let Some(alias) = plugin.extract_type_alias(child, source, file_path)? {
                        symbols.push(alias);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Single iterative DFS: symbols + deferred calls + complexity + implements/embeds.
pub fn extract_all_single_pass(
    plugin: &GoPlugin,
    file_path: &Path,
    source: &[u8],
) -> Result<ExtractAllResult> {
    extract_all_single_pass_in_repo(plugin, file_path, None, source)
}

/// Repository-aware single-pass Go extraction deriving `dir.package` once when `logical_path` is provided.
pub fn extract_all_single_pass_in_repo(
    plugin: &GoPlugin,
    file_path: &Path,
    logical_path: Option<&Path>,
    source: &[u8],
) -> Result<ExtractAllResult> {
    let tree = parse_with_pool("go", go_grammar(), source).map_err(|e| Error::ParseError {
        file: file_path.to_path_buf(),
        line: 0,
        message: e,
    })?;
    let root = tree.root_node();
    let file_path_str = file_path.to_string_lossy();
    let dispatch = go_dispatch();

    let mut ctx = SinglePassCtx::new(dispatch);
    let mut relations = Vec::new();
    let mut initializer_symbols: FxHashMap<u32, SmallVec<[usize; 2]>> = FxHashMap::default();
    let mut current_initializers: Option<SmallVec<[usize; 2]>> = None;
    let mut bodies: FxHashMap<usize, usize> = FxHashMap::default();
    let mut pending_calls: Vec<PendingCall<'_>> = Vec::new();
    let mut call_bindings = GoCallBindings::default();
    let mut lambda_counters: SmallVec<[usize; 4]> = smallvec::smallvec![0];
    let mut body_stack: SmallVec<[Option<usize>; 8]> = smallvec::smallvec![None];
    let mut dispatch_nodes: Vec<(Node<'_>, Option<usize>)> = Vec::new();
    let mut depth_warned = false;

    let mut stack = vec![Visit::Pre(root, 0)];
    let mut type_ref_stack: Vec<(Node<'_>, usize)> = Vec::new();

    while let Some(visit) = stack.pop() {
        match visit {
            Visit::LeaveInitializer => current_initializers = None,
            Visit::LeaveScope => {
                lambda_counters.pop();
                body_stack.pop();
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

                call_bindings.observe(node, source);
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

                // --- Symbols + scope enter ---
                let mut pushed_scope = false;
                let current_body = body_stack.last().copied().flatten();
                match kind {
                    "type_declaration" => {
                        extract_type_declaration_symbols(
                            plugin,
                            node,
                            source,
                            &file_path_str,
                            &mut ctx.symbols,
                        )?;
                    }
                    "type_spec" | "short_var_declaration" => {
                        dispatch_nodes.push((node, current_body));
                        if kind == "type_spec"
                            && let Some(ty_node) = node.child_by_field_name("type")
                            && ty_node.kind() == "struct_type"
                            && let Some(owner) = node
                                .child_by_field_name("name")
                                .and_then(|n| n.utf8_text(source).ok())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        {
                            let mut sc = ty_node.walk();
                            for fl in ty_node.children(&mut sc) {
                                if fl.kind() == "field_declaration_list" {
                                    let mut fc = fl.walk();
                                    for field in fl.children(&mut fc) {
                                        if field.kind() == "field_declaration"
                                            && let Some(ft) = field.child_by_field_name("type")
                                        {
                                            rgctl_plugin_helpers::emit_type_refs(
                                                ft,
                                                owner,
                                                "go",
                                                source,
                                                &file_path_str,
                                                &mut type_ref_stack,
                                                &mut relations,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                    "import_declaration" => {
                        ctx.symbols
                            .extend(plugin.extract_imports(node, source, &file_path_str)?);
                    }
                    "const_declaration" => {
                        ctx.symbols
                            .extend(plugin.extract_consts(node, source, &file_path_str)?);
                    }
                    "var_declaration" => {
                        for symbol in plugin.extract_vars(node, source, &file_path_str)? {
                            if ctx.scopes.current_function().is_none()
                                && symbol.package_initializer
                                && let Some(start) = symbol.start_byte
                            {
                                initializer_symbols
                                    .entry(start)
                                    .or_default()
                                    .push(ctx.symbols.len());
                            }
                            ctx.symbols.push(symbol);
                        }
                    }
                    "var_spec" => {
                        dispatch_nodes.push((node, current_body));
                        if ctx.scopes.current_function().is_none() {
                            current_initializers = u32::try_from(node.start_byte())
                                .ok()
                                .and_then(|start| initializer_symbols.remove(&start));
                            stack.push(Visit::LeaveInitializer);
                        }
                    }
                    "function_declaration" | "method_declaration" | "func_literal" => {
                        let literal_name = if kind == "func_literal" {
                            lambda_counters.last_mut().map(|next| {
                                let name = format!("$lambda${next}");
                                *next += 1;
                                name
                            })
                        } else {
                            None
                        };
                        let mut func = plugin.extract_function(
                            node,
                            source,
                            &file_path_str,
                            literal_name.as_deref(),
                        )?;
                        if let Some(tp) = plugin.type_params_of(node, source) {
                            if func.metadata.is_null() {
                                func.metadata = serde_json::json!({ "type_params": tp });
                            } else {
                                func.metadata["type_params"] = serde_json::Value::String(tp);
                            }
                        }
                        let params = func.parameters.len() as u32;
                        let loc = ((node.end_position().row - node.start_position().row) + 1).max(1)
                            as u32;
                        let name = func.name.clone();
                        let qn = func.qualified_name.clone().unwrap_or_else(|| name.clone());
                        let fn_body = node.child_by_field_name("body").map(|b| b.start_byte());
                        if let Some(body_start) = fn_body {
                            bodies.insert(ctx.symbols.len(), body_start);
                        }
                        dispatch_nodes.push((node, fn_body));
                        ctx.symbols.push(func);
                        ctx.enter_scope(
                            ScopeKind::Function,
                            Some(name),
                            qn.clone(),
                            node.start_byte(),
                            node.end_byte(),
                            true,
                        );
                        if let Some(params_node) = node.child_by_field_name("parameters") {
                            let mut pc = params_node.walk();
                            for param in params_node.children(&mut pc) {
                                if let Some(ty) = param.child_by_field_name("type") {
                                    rgctl_plugin_helpers::emit_type_refs(
                                        ty,
                                        &qn,
                                        "go",
                                        source,
                                        &file_path_str,
                                        &mut type_ref_stack,
                                        &mut relations,
                                    );
                                }
                            }
                        }
                        if let Some(res) = node.child_by_field_name("result") {
                            rgctl_plugin_helpers::emit_type_refs(
                                res,
                                &qn,
                                "go",
                                source,
                                &file_path_str,
                                &mut type_ref_stack,
                                &mut relations,
                            );
                        }
                        if let Some(f) = ctx.scopes.current_function_mut() {
                            f.complexity.cyclomatic = 1;
                            f.complexity.param_count = params;
                            f.complexity.loc = loc;
                        }
                        lambda_counters.push(0);
                        body_stack.push(fn_body);
                        pushed_scope = true;
                    }
                    _ => {}
                }

                // --- Calls (deferred) ---
                if GO_CALL_KINDS.contains(&kind) || kind == "type_conversion_expression" {
                    if let Some(frame) = ctx.scopes.current_function() {
                        if let Some(idx) = frame.symbol_idx {
                            pending_calls.push(PendingCall {
                                node,
                                from_symbol_idx: idx,
                            });
                        }
                    } else if let Some(indices) = &current_initializers {
                        pending_calls.extend(indices.iter().map(|&idx| PendingCall {
                            node,
                            from_symbol_idx: idx,
                        }));
                    }
                }

                // --- Complexity on control-flow / returns ---
                // Approximate existing calculate_cyclomatic / calculate_cognitive.
                if ctx.scopes.current_function().is_some() {
                    match kind {
                        "if_statement" | "for_statement" => {
                            let delta = 1 + ctx
                                .scopes
                                .current_function()
                                .map(|f| f.complexity.cognitive_nesting)
                                .unwrap_or(0);
                            ctx.scopes.note_branch(delta);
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
                        "expression_switch_statement"
                        | "type_switch_statement"
                        | "select_statement" => {
                            // Cognitive: +1+nesting without increasing nesting (matches
                            // calculate_cognitive). Cyclomatic also +1 here; cases add more.
                            let delta = 1 + ctx
                                .scopes
                                .current_function()
                                .map(|f| f.complexity.cognitive_nesting)
                                .unwrap_or(0);
                            ctx.scopes.note_branch(delta);
                        }
                        "expression_case" | "type_case" | "default_case" | "communication_case" => {
                            // Cyclomatic only (calculate_cognitive does not count cases).
                            if let Some(f) = ctx.scopes.current_function_mut() {
                                f.complexity.cyclomatic = f.complexity.cyclomatic.saturating_add(1);
                            }
                        }
                        "return_statement" => {
                            ctx.scopes.note_return();
                        }
                        _ => {}
                    }
                }

                // Children + leave marker (post-order leave after children).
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

    // Flush calls with the complete symbol list (forward-reference safe).
    let raw_pkg = crate::plugin::package_name(root, source);
    let go_module: Option<std::borrow::Cow<'_, str>> = match (raw_pkg, logical_path) {
        (Some(pkg), Some(lp)) => Some(std::borrow::Cow::Owned(
            rgctl_plugin_helpers::qualified_names::go_repo_package_module(lp, pkg),
        )),
        (Some(pkg), None) => Some(std::borrow::Cow::Borrowed(pkg)),
        (None, _) => None,
    };
    let call_file_index = CallFileIndex::new(file_path, &ctx.symbols)
        .with_go_package_name(go_module.as_deref())
        .with_go_bindings(call_bindings);
    let imports = crate::semantics::Imports::new(&ctx.symbols);
    let calls = crate::semantics::Calls::new(&ctx.symbols, bodies);
    let dispatch = crate::dispatch::Dispatch::from_collected(
        root.start_byte(),
        &dispatch_nodes,
        source,
        &ctx.symbols,
        go_module.as_deref().unwrap_or(""),
    );
    // Same-file constants, types, and import aliases can never be Go function values.
    let non_callable_names: FxHashSet<&str> = ctx
        .symbols
        .iter()
        .filter(|s| {
            matches!(
                s.symbol_type,
                SymbolType::Import
                    | SymbolType::Struct
                    | SymbolType::Interface
                    | SymbolType::TypeAlias
            ) || s.modifiers.iter().any(|m| m == "const")
        })
        .map(|s| s.name.as_str())
        .collect();
    for pending in pending_calls {
        let Some(from_fn) = ctx.symbols.get(pending.from_symbol_idx) else {
            continue;
        };
        let special_source = (from_fn.symbol_type == SymbolType::Variable
            || from_fn.name == "init"
            || from_fn.name.starts_with("$lambda$"))
        .then_some(from_fn.start_byte)
        .flatten();
        // Record bare package values passed as arguments for every Go call form
        // (including IIFEs, single-arg generic calls parsed as type conversions,
        // and indexed field/call-result calls). Pass two distinguishes callable
        // references from other Go values.
        if let Some(package) = go_module.as_deref() {
            let mut emit_callback_ref = |raw_arg: Node<'_>| -> Result<()> {
                let arg = crate::semantics::unparen(raw_arg);
                if arg.kind() != "identifier" {
                    return Ok(());
                }
                let name = arg.utf8_text(source)?;
                if non_callable_names.contains(name)
                    || call_file_index.go_binding_contains(name, arg.start_byte())
                {
                    return Ok(());
                }
                relations.push(Relation {
                    from: from_fn
                        .qualified_name
                        .as_deref()
                        .unwrap_or(&from_fn.name)
                        .to_owned(),
                    to: name.to_owned(),
                    to_type_hint: Some("function".into()),
                    to_qualified_hint: Some(format!("{package}.{name}")),
                    to_qualified_hint_origin: QualifiedNameOrigin::Package,
                    relation_type: RelationType::References,
                    call_signature: special_source.map(|offset| {
                        Box::new(CallSignature {
                            go_source_start: Some(offset),
                            ..Default::default()
                        })
                    }),
                    location: SourceLocation {
                        file: file_path_str.to_string(),
                        start_line: arg.start_position().row + 1,
                        end_line: arg.end_position().row + 1,
                        start_column: arg.start_position().column,
                        end_column: arg.end_position().column,
                    },
                    language: Some("go".into()),
                    ..Default::default()
                });
                Ok(())
            };
            if pending.node.kind() == "type_conversion_expression" {
                if let Some(operand) = pending.node.child_by_field_name("operand") {
                    emit_callback_ref(operand)?;
                }
            } else if let Some(args) = pending.node.child_by_field_name("arguments") {
                for arg in args.named_children(&mut args.walk()) {
                    if arg.kind() != "comment" {
                        emit_callback_ref(arg)?;
                    }
                }
            }
        }
        let is_iife = pending
            .node
            .child_by_field_name("function")
            .map(crate::semantics::unparen)
            .is_some_and(|head| head.kind() == "func_literal");
        if is_iife {
            continue;
        }
        let identity_relation_start = relations.len();
        let Some((head, indirect, type_arguments)) =
            calls.head(pending.node, source, &call_file_index)
        else {
            continue;
        };
        push_call_relation_from_indexed_head(
            pending.node,
            source,
            file_path,
            &ctx.symbols,
            &call_file_index,
            from_fn,
            "go",
            (head, indirect),
            &mut relations,
        );
        imports.annotate(
            head,
            source,
            &call_file_index,
            &mut relations[identity_relation_start..],
        );
        rgctl_plugin_helpers::callable_identity::call(
            pending.node,
            source,
            rgctl_plugin_helpers::callable_identity::Policy::Go,
            ctx.symbols.get(pending.from_symbol_idx),
            &mut relations[identity_relation_start..],
        );
        let mut signature = calls.signature(
            pending.node,
            source,
            pending.from_symbol_idx,
            from_fn,
            (type_arguments, indirect),
            &call_file_index,
        );
        signature.go_source_start = special_source;
        dispatch.annotate(
            pending.node,
            source,
            &call_file_index,
            &mut signature,
            &mut relations[identity_relation_start..],
        );
        let rel_slice = &mut relations[identity_relation_start..];
        let explicit_generic_arity = signature
            .type_arguments
            .as_ref()
            .and_then(|types| u8::try_from(types.len()).ok());
        let pkg_hint = if !indirect && matches!(head.kind(), "identifier" | "type_identifier") {
            go_module
                .as_deref()
                .and_then(|package| head.utf8_text(source).ok().map(|name| (package, name)))
        } else {
            None
        };
        if let Some((last, rest)) = rel_slice.split_last_mut() {
            for relation in rest {
                relation.explicit_generic_arity = explicit_generic_arity;
                if let Some((package, name)) = pkg_hint {
                    relation.to_qualified_hint = Some(format!("{package}.{name}"));
                    relation.to_qualified_hint_origin = QualifiedNameOrigin::Package;
                }
                relation.call_signature = Some(Box::new(signature.clone()));
            }
            last.explicit_generic_arity = explicit_generic_arity;
            if let Some((package, name)) = pkg_hint {
                last.to_qualified_hint = Some(format!("{package}.{name}"));
                last.to_qualified_hint_origin = QualifiedNameOrigin::Package;
            }
            last.call_signature = Some(Box::new(signature));
        }
    }

    dispatch.emit_hierarchy(file_path, &mut relations);

    rgctl_plugin_helpers::apply_framework_catalog(
        "go",
        source,
        Some(root),
        &mut ctx.symbols,
        &mut relations,
    );

    let mut result = ExtractAllResult::from_parts(ctx.symbols, relations);
    result.file_namespace = rgctl_plugin_helpers::qualified_names::qualify_go_file(
        file_path,
        go_module.as_deref(),
        &mut result.symbols,
        &mut result.relations,
    );
    rgctl_plugin_helpers::callable_identity::finish(
        rgctl_plugin_helpers::callable_identity::Policy::Go,
        &mut result.symbols,
        &mut result.relations,
    );
    crate::dispatch::finalize_symbols(&mut result.symbols, file_path, source, root);
    Ok(result)
}
