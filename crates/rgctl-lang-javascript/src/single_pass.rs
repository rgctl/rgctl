//! Single-pass AST extraction for JavaScript (`ScopeStack` + `KindDispatchTable`).

use crate::plugin::{JavaScriptPlugin, source_location};
use rgctl_plugin_api::*;
use rgctl_plugin_api::{Error, Result};
use rgctl_plugin_helpers::{
    extract_cjs_require_symbols, extract_class_extends_relations, extract_import_symbols,
    is_ecmascript_function_node, is_function_expression_kind, simple_type_name,
    type_name_from_node,
};
use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::Node;

const MANIFEST_JSON: &str = include_str!("../javascript-ast-coverage.json");

/// Plugin-handled AST kinds (source of truth for declared_ast_handlers).
/// Keep in sync with non-Literal active handlers in `javascript-ast-coverage.json`.
const HANDLED_KINDS: &[(&str, HandlerMask)] = &[
    ("array_pattern", HandlerMask::AST_SKELETON),
    ("arrow_function", HandlerMask::SYMBOL),
    ("assignment_expression", HandlerMask::AST_SKELETON),
    ("assignment_pattern", HandlerMask::AST_SKELETON),
    ("augmented_assignment_expression", HandlerMask::AST_SKELETON),
    ("await_expression", HandlerMask::CFG_STMT),
    ("binary_expression", HandlerMask::CFG_STMT),
    ("break_statement", HandlerMask::CFG_STMT),
    ("call_expression", HandlerMask::RELATION),
    ("catch_clause", HandlerMask::CFG_STMT),
    ("class", HandlerMask::SYMBOL),
    ("class_declaration", HandlerMask::SYMBOL),
    ("class_heritage", HandlerMask::RELATION),
    ("class_static_block", HandlerMask::SYMBOL),
    ("continue_statement", HandlerMask::CFG_STMT),
    ("debugger_statement", HandlerMask::CFG_STMT),
    ("decorator", HandlerMask::RELATION),
    ("do_statement", HandlerMask::CFG_STMT),
    ("else_clause", HandlerMask::CFG_STMT),
    ("empty_statement", HandlerMask::CFG_STMT),
    ("export_clause", HandlerMask::RELATION),
    ("export_specifier", HandlerMask::RELATION),
    ("export_statement", HandlerMask::RELATION),
    ("field_definition", HandlerMask::SYMBOL),
    ("finally_clause", HandlerMask::CFG_STMT),
    ("for_in_statement", HandlerMask::CFG_STMT),
    ("for_statement", HandlerMask::CFG_STMT),
    ("formal_parameters", HandlerMask::AST_SKELETON),
    ("function_declaration", HandlerMask::SYMBOL),
    ("function_expression", HandlerMask::SYMBOL),
    ("generator_function", HandlerMask::SYMBOL),
    ("generator_function_declaration", HandlerMask::SYMBOL),
    ("if_statement", HandlerMask::CFG_STMT),
    ("import", HandlerMask::RELATION),
    ("import_attribute", HandlerMask::RELATION),
    ("import_clause", HandlerMask::RELATION),
    ("import_specifier", HandlerMask::RELATION),
    ("import_statement", HandlerMask::RELATION),
    ("jsx_element", HandlerMask::RELATION),
    ("jsx_expression", HandlerMask::AST_SKELETON),
    ("jsx_opening_element", HandlerMask::RELATION),
    ("jsx_self_closing_element", HandlerMask::RELATION),
    ("labeled_statement", HandlerMask::CFG_STMT),
    ("lexical_declaration", HandlerMask::AST_SKELETON),
    ("member_expression", HandlerMask::RELATION),
    ("method_definition", HandlerMask::SYMBOL),
    ("named_imports", HandlerMask::RELATION),
    ("namespace_export", HandlerMask::RELATION),
    ("namespace_import", HandlerMask::RELATION),
    ("new_expression", HandlerMask::RELATION),
    ("object_assignment_pattern", HandlerMask::AST_SKELETON),
    ("object_pattern", HandlerMask::AST_SKELETON),
    ("pair_pattern", HandlerMask::AST_SKELETON),
    ("regex_pattern", HandlerMask::AST_SKELETON),
    ("rest_pattern", HandlerMask::AST_SKELETON),
    ("return_statement", HandlerMask::CFG_STMT),
    ("sequence_expression", HandlerMask::CFG_STMT),
    (
        "shorthand_property_identifier_pattern",
        HandlerMask::AST_SKELETON,
    ),
    ("statement_block", HandlerMask::CFG_STMT),
    ("subscript_expression", HandlerMask::RELATION),
    ("super", HandlerMask::RELATION),
    ("switch_case", HandlerMask::CFG_STMT),
    ("switch_default", HandlerMask::CFG_STMT),
    ("switch_statement", HandlerMask::CFG_STMT),
    ("ternary_expression", HandlerMask::CFG_STMT),
    ("throw_statement", HandlerMask::CFG_STMT),
    ("try_statement", HandlerMask::CFG_STMT),
    ("unary_expression", HandlerMask::CFG_STMT),
    ("update_expression", HandlerMask::CFG_STMT),
    ("using_declaration", HandlerMask::AST_SKELETON),
    ("variable_declaration", HandlerMask::AST_SKELETON),
    ("variable_declarator", HandlerMask::AST_SKELETON),
    ("while_statement", HandlerMask::CFG_STMT),
    ("with_statement", HandlerMask::CFG_STMT),
    ("yield_expression", HandlerMask::CFG_STMT),
];

const AST_MAX_DEPTH: usize = 2048;

static HANDLERS: OnceLock<AstHandlerTable> = OnceLock::new();
static DISPATCH: OnceLock<KindDispatchTable> = OnceLock::new();

fn js_grammar() -> tree_sitter::Language {
    tree_sitter_javascript::LANGUAGE.into()
}

/// Process-wide AST handler table (coverage sync + introspection).
pub fn javascript_ast_handlers() -> &'static AstHandlerTable {
    HANDLERS.get_or_init(|| handler_table_from_kinds(&js_grammar(), HANDLED_KINDS))
}

fn js_dispatch() -> &'static KindDispatchTable {
    DISPATCH.get_or_init(|| dispatch_table_from_manifest(&js_grammar(), MANIFEST_JSON))
}

fn function_scope_kind(node: Node) -> ScopeKind {
    match node.kind() {
        "method_definition" => ScopeKind::Method,
        k if is_function_expression_kind(k)
            || (k == "function"
                && node.is_named()
                && node.child_by_field_name("name").is_none()) =>
        {
            ScopeKind::Lambda
        }
        _ => ScopeKind::Function,
    }
}

struct PendingCall<'a> {
    node: Node<'a>,
    from_symbol_idx: usize,
}

enum Visit<'a> {
    Pre(Node<'a>, usize),
    LeaveScope,
    LeaveGuard,
}

/// `Public` when the declaration is directly wrapped in an `export_statement`
/// (`export function …`, `export class …`, `export default …`) or bound via an
/// exported `const`/`let`/`var` declaration (`export const f = () => …`,
/// `export const f = function() {}`) — no allocation, parent hops only.
fn exported_visibility(node: Node) -> rgctl_plugin_api::SymbolVisibility {
    let mut current = node;
    for _ in 0..8 {
        let Some(parent) = current.parent() else {
            return rgctl_plugin_api::SymbolVisibility::Unknown;
        };
        match parent.kind() {
            "export_statement" => return rgctl_plugin_api::SymbolVisibility::Public,
            "variable_declarator" => {
                let is_exported = parent
                    .parent()
                    .filter(|decl| {
                        matches!(decl.kind(), "lexical_declaration" | "variable_declaration")
                    })
                    .and_then(|decl| decl.parent())
                    .is_some_and(|gp| gp.kind() == "export_statement");
                return if is_exported {
                    rgctl_plugin_api::SymbolVisibility::Public
                } else {
                    rgctl_plugin_api::SymbolVisibility::Unknown
                };
            }
            "parenthesized_expression" => {
                current = parent;
            }
            _ => return rgctl_plugin_api::SymbolVisibility::Unknown,
        }
    }
    rgctl_plugin_api::SymbolVisibility::Unknown
}

/// Single iterative DFS: symbols + deferred calls + heritage/new + complexity.
pub fn extract_all_single_pass(
    plugin: &JavaScriptPlugin,
    file_path: &Path,
    source: &[u8],
) -> Result<ExtractAllResult> {
    extract_all_single_pass_in_repo(plugin, file_path, None, source)
}

/// Single iterative DFS with an optional repository-relative `logical_path`.
pub fn extract_all_single_pass_in_repo(
    plugin: &JavaScriptPlugin,
    file_path: &Path,
    logical_path: Option<&Path>,
    source: &[u8],
) -> Result<ExtractAllResult> {
    let tree =
        parse_with_pool("javascript", js_grammar(), source).map_err(|e| Error::ParseError {
            file: file_path.to_path_buf(),
            line: 0,
            message: e,
        })?;
    let root = tree.root_node();
    let file_path_str = file_path.to_string_lossy();
    let dispatch = js_dispatch();

    let mut ctx = SinglePassCtx::new(dispatch);
    let mut lexical_targets =
        rgctl_plugin_api::LexicalCallTargets::with_semantics(&crate::semantics::SEMANTICS);
    let mut relations = Vec::new();
    let mut pending_calls: Vec<PendingCall<'_>> = Vec::new();
    let mut constructor_sites = Vec::new();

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

                if is_ecmascript_function_node(node) {
                    let mut sym = plugin.extract_function(node, source, &file_path_str)?;
                    sym.visibility = exported_visibility(node);
                    let params = sym.parameters.len() as u32;
                    let loc =
                        ((node.end_position().row - node.start_position().row) + 1).max(1) as u32;
                    let name = sym.name.clone();
                    let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
                    let sk = function_scope_kind(node);
                    ctx.symbols.push(sym);
                    ctx.enter_scope(sk, Some(name), qn, node.start_byte(), node.end_byte(), true);
                    if let Some(f) = ctx.scopes.current_function_mut() {
                        f.complexity.cyclomatic = 1;
                        f.complexity.param_count = params;
                        f.complexity.loc = loc;
                    }
                    pushed_scope = true;
                    plugin.emit_decorators_for_node(node, source, file_path, &mut relations);
                }

                match kind {
                    "class_declaration" | "class"
                        if kind != "class"
                            || (node.child_by_field_name("name").is_none()
                                && rgctl_plugin_helpers::ecmascript::default_export_class_name(node, source).is_some()) => {
                        let mut sym = plugin.extract_class(node, source, &file_path_str)?;
                        sym.visibility = exported_visibility(node);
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
                        extract_class_extends_relations(
                            node,
                            source,
                            file_path,
                            &name,
                            "javascript",
                            &mut relations,
                        );
                        plugin.emit_decorators_for_node(node, source, file_path, &mut relations);
                    }
                    "lexical_declaration"
                        if ctx.scopes.current_function().is_none()
                            && ctx.scopes.current_type().is_none()
                            && node.child(0).is_some_and(|k| k.kind() == "const") =>
                    {
                        let vis = exported_visibility(node);
                        let mut dc = node.walk();
                        for child in node.children(&mut dc) {
                            if child.kind() != "variable_declarator" {
                                continue;
                            }
                            let Some(name_node) = child
                                .child_by_field_name("name")
                                .filter(|n| n.kind() == "identifier")
                            else {
                                continue;
                            };
                            if child
                                .child_by_field_name("value")
                                .is_some_and(is_ecmascript_function_node)
                            {
                                continue;
                            }
                            let Ok(name) = name_node.utf8_text(source) else {
                                continue;
                            };
                            let name = name.trim();
                            if name.is_empty() {
                                continue;
                            }
                            let mut sym = Symbol {
                                name: name.to_string(),
                                symbol_type: SymbolType::Variable,
                                qualified_name: Some(name.to_string()),
                                location: source_location(child, &file_path_str),
                                signature: child
                                    .utf8_text(source)
                                    .ok()
                                    .map(|s| s.lines().next().unwrap_or(s).trim().to_string()),
                                modifiers: vec!["const".to_string()],
                                language: Some(std::borrow::Cow::Borrowed("javascript")),
                                visibility: vis,
                                ..Default::default()
                            };
                            rgctl_plugin_helpers::record_symbol_spans(
                                &mut sym,
                                child,
                                Some(name_node),
                            );
                            ctx.symbols.push(sym);
                        }
                    }
                    "import_statement" => {
                        ctx.symbols.extend(extract_import_symbols(
                            node,
                            source,
                            &file_path_str,
                            "javascript",
                        ));
                    }
                    "export_statement" => {
                        ctx.symbols.extend(
                            rgctl_plugin_helpers::ecmascript::extract_reexport_symbols(
                                node,
                                source,
                                &file_path_str,
                                "javascript",
                            ),
                        );
                        if let Some(sym) =
                            plugin.extract_export_symbol(node, source, &file_path_str)
                        {
                            ctx.symbols.push(sym);
                        }
                    }
                    "export_specifier" => {
                        plugin.collect_export_specifier_relations(
                            node,
                            source,
                            &file_path_str,
                            &mut relations,
                        );
                    }
                    "new_expression" => {
                        if let Some(from_fn) =
                            containing_function_from_scope(&ctx.scopes, &ctx.symbols)
                        {
                            let from = from_fn
                                .qualified_name
                                .clone()
                                .unwrap_or_else(|| from_fn.name.clone());
                            if let Some(ctor) = node.child_by_field_name("constructor") {
                                if let Some(target) = type_name_from_node(ctor, source) {
                                    let relation_start = relations.len();
                                    relations.push(Relation {
                                        from,
                                        to: simple_type_name(&target),
                                        relation_type: RelationType::Instantiates,
                                        location: source_location(node, &file_path_str),
                                        metadata: serde_json::json!({ "language": "javascript" }),
                                        to_qualified_hint: Some(target),
                                        to_type_hint: None,
                                        ..Default::default()
                                    });
                                    constructor_sites.push((node, relation_start..relations.len()));
                                }
                            }
                        }
                    }
                    _ => {}
                }

                if JS_CALL_KINDS.contains(&kind) {
                    if let Some(frame) = ctx.scopes.current_function() {
                        if let Some(idx) = frame.symbol_idx {
                            pending_calls.push(PendingCall {
                                node,
                                from_symbol_idx: idx,
                            });
                        }
                    }
                }

                if ctx.scopes.current_function().is_some() {
                    match kind {
                        "if_statement" | "switch_statement" | "while_statement"
                        | "for_statement" | "for_in_statement" | "catch_clause"
                        | "ternary_expression" => {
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
                        "case" => {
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

    // Flush calls (forward-ref safe). Prefer shared helper; enrich JS unresolved.
    let call_targets = crate::semantics::CallTargets::new(file_path, &ctx.symbols);
    let mut import_call_sites = Vec::with_capacity(pending_calls.len());
    for pending in pending_calls {
        let identity_relation_start = relations.len();
        let Some(from_fn) = ctx.symbols.get(pending.from_symbol_idx) else {
            continue;
        };
        let before = relations.len();
        plugin.emit_js_call(
            pending.node,
            source,
            file_path,
            &call_targets,
            from_fn,
            &mut relations,
        );
        // Fallback if custom emitter skipped — shared path for ordinary calls.
        if relations.len() == before {
            push_call_relation_from_indexed(
                pending.node,
                source,
                file_path,
                &ctx.symbols,
                &call_targets.file_index,
                from_fn,
                "javascript",
                &mut relations,
            );
        }
        rgctl_plugin_helpers::callable_identity::call(
            pending.node,
            source,
            rgctl_plugin_helpers::callable_identity::Policy::Javascript,
            ctx.symbols.get(pending.from_symbol_idx),
            &mut relations[identity_relation_start..],
        );
        import_call_sites.push((pending.node, identity_relation_start..relations.len()));
    }

    ctx.symbols.extend(extract_cjs_require_symbols(
        root,
        source,
        &file_path_str,
        "javascript",
    ));

    rgctl_plugin_helpers::apply_framework_catalog(
        "javascript",
        source,
        Some(root),
        &mut ctx.symbols,
        &mut relations,
    );

    let mut result = ExtractAllResult::from_parts(ctx.symbols, relations);
    result.file_namespace = rgctl_plugin_helpers::qualified_names::qualify_file_in_module(
        file_path,
        logical_path.unwrap_or(file_path),
        &mut result.symbols,
        &mut result.relations,
    );
    rgctl_plugin_helpers::callable_identity::finish(
        rgctl_plugin_helpers::callable_identity::Policy::Javascript,
        &mut result.symbols,
        &mut result.relations,
    );
    let values = lexical_targets.value_visibility();
    lexical_targets.apply_with_visibility(
        file_path,
        &result.symbols,
        &mut result.relations,
        &values,
    );
    let receivers = crate::semantics::ReceiverTargets::new(root, source, &result.symbols, &values);
    let import_index = rgctl_plugin_api::ImportCallIndex::new(&result.symbols);
    for (node, range) in constructor_sites {
        crate::semantics::annotate_import_call(
            node,
            source,
            &import_index,
            &values,
            &mut result.relations[range],
        );
    }
    for (node, range) in import_call_sites {
        receivers.annotate(node, source, &values, &mut result.relations[range.clone()]);
        crate::semantics::annotate_import_call(
            node,
            source,
            &import_index,
            &values,
            &mut result.relations[range],
        );
    }
    Ok(result)
}
