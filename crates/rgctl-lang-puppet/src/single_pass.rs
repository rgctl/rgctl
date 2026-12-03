//! Single-pass AST extraction for Puppet (`ScopeStack` + `KindDispatchTable`).

use crate::plugin::{PUPPET_BRANCH_KINDS, PuppetPlugin};
use rgctl_plugin_api::*;
use rgctl_plugin_api::{Error, Result};
use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::Node;

const MANIFEST_JSON: &str = include_str!("../puppet-ast-coverage.json");

/// Plugin-handled AST kinds (source of truth for declared_ast_handlers).
const HANDLED_KINDS: &[(&str, HandlerMask)] = &[
    ("assignment", HandlerMask::AST_SKELETON),
    ("binary_expression", HandlerMask::CFG_STMT),
    ("block", HandlerMask::CFG_STMT),
    ("case_item", HandlerMask::CFG_STMT),
    ("case_statement", HandlerMask::CFG_STMT),
    ("class_definition", HandlerMask::SYMBOL),
    ("class_inherits", HandlerMask::RELATION),
    ("default_case", HandlerMask::CFG_STMT),
    ("defined_resource_type", HandlerMask::SYMBOL),
    ("else_statement", HandlerMask::CFG_STMT),
    ("elsif_statement", HandlerMask::CFG_STMT),
    ("field_expression", HandlerMask::AST_SKELETON),
    ("function_call", HandlerMask::RELATION),
    ("function_declaration", HandlerMask::SYMBOL),
    ("if_statement", HandlerMask::CFG_STMT),
    ("include_statement", HandlerMask::RELATION),
    ("iterator_statement", HandlerMask::CFG_STMT),
    ("lambda", HandlerMask::SYMBOL),
    ("node_definition", HandlerMask::SYMBOL),
    ("relation", HandlerMask::RELATION),
    ("require_statement", HandlerMask::RELATION),
    ("resource_collector", HandlerMask::RELATION),
    ("resource_declaration", HandlerMask::SYMBOL),
    ("resource_default", HandlerMask::RELATION),
    ("resource_reference", HandlerMask::RELATION),
    ("search_expression", HandlerMask::RELATION),
    ("selector", HandlerMask::CFG_STMT),
    ("tag_statement", HandlerMask::RELATION),
    ("type_declaration", HandlerMask::SYMBOL),
    ("unary_expression", HandlerMask::AST_SKELETON),
    ("unless_statement", HandlerMask::CFG_STMT),
    ("variable", HandlerMask::SYMBOL),
];

const AST_MAX_DEPTH: usize = 2048;

static HANDLERS: OnceLock<AstHandlerTable> = OnceLock::new();
static DISPATCH: OnceLock<KindDispatchTable> = OnceLock::new();

fn puppet_grammar() -> tree_sitter::Language {
    tree_sitter_puppet::LANGUAGE.into()
}

/// Process-wide AST handler table (coverage sync + introspection).
pub fn puppet_ast_handlers() -> &'static AstHandlerTable {
    HANDLERS.get_or_init(|| handler_table_from_kinds(&puppet_grammar(), HANDLED_KINDS))
}

fn puppet_dispatch() -> &'static KindDispatchTable {
    DISPATCH.get_or_init(|| dispatch_table_from_manifest(&puppet_grammar(), MANIFEST_JSON))
}

enum Visit<'a> {
    Pre(Node<'a>, usize),
    LeaveScope,
    LeaveGuard,
}

/// Single iterative DFS: symbols + relations + complexity on CFG hosts.
pub fn extract_all_single_pass(
    plugin: &PuppetPlugin,
    file_path: &Path,
    source: &[u8],
) -> Result<ExtractAllResult> {
    let tree =
        parse_with_pool("puppet", puppet_grammar(), source).map_err(|e| Error::ParseError {
            file: file_path.to_path_buf(),
            line: 0,
            message: e,
        })?;
    let root = tree.root_node();
    let file_path_str = file_path.to_string_lossy();
    let dispatch = puppet_dispatch();

    let mut ctx = SinglePassCtx::new(dispatch);
    let mut lexical_targets =
        rgctl_plugin_api::LexicalCallTargets::with_semantics(&crate::semantics::SEMANTICS);
    let mut relations = Vec::new();
    let mut depth_warned = false;
    let mut lambda_ordinals = std::collections::HashMap::<Option<usize>, usize>::new();
    let mut dynamic_resource_ordinals = std::collections::HashMap::<Option<usize>, usize>::new();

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
                let before = ctx.symbols.len();
                plugin.collect_symbol_at(node, source, &file_path_str, &mut ctx.symbols);
                if kind == "lambda" && before < ctx.symbols.len() {
                    let parent = ctx
                        .scopes
                        .current_function()
                        .and_then(|frame| frame.symbol_idx);
                    let ordinal = lambda_ordinals.entry(parent).or_default();
                    *ordinal += 1;
                    let owner = parent
                        .map(|index| {
                            ctx.symbols[index]
                                .qualified_name
                                .as_deref()
                                .unwrap_or(&ctx.symbols[index].name)
                        })
                        .unwrap_or(&file_path_str);
                    let (name, qualified) = crate::semantics::lambda_name(owner, *ordinal);
                    let lambda = &mut ctx.symbols[before];
                    lambda.name = name;
                    lambda.qualified_name = Some(qualified.clone());
                    lambda.qualified_name_origin = QualifiedNameOrigin::Lexical;
                    if let Some(index) = parent {
                        relations.push(Relation {
                            from: ctx.symbols[index]
                                .qualified_name
                                .clone()
                                .unwrap_or_else(|| ctx.symbols[index].name.clone()),
                            to: qualified.clone(),
                            to_qualified_hint: Some(qualified),
                            to_qualified_hint_origin: QualifiedNameOrigin::Lexical,
                            relation_type: RelationType::Defines,
                            location: ctx.symbols[before].location.clone(),
                            language: Some("puppet".into()),
                            ..Default::default()
                        });
                    }
                }

                if kind == "resource_declaration"
                    && ctx.symbols[before..].iter().any(|resource| {
                        resource.symbol_type == SymbolType::PuppetResource
                            && resource.name.starts_with("$dynamic$")
                    })
                {
                    let parent = ctx
                        .scopes
                        .current_function()
                        .and_then(|frame| frame.symbol_idx);
                    let owner = parent.map(|index| {
                        let owner = &ctx.symbols[index];
                        (
                            owner
                                .qualified_name
                                .as_deref()
                                .unwrap_or(&owner.name)
                                .to_owned(),
                            owner.identity_discriminator_str().unwrap_or("").to_owned(),
                        )
                    });
                    for resource in &mut ctx.symbols[before..] {
                        if resource.symbol_type == SymbolType::PuppetResource
                            && resource.name.starts_with("$dynamic$")
                        {
                            let ordinal = dynamic_resource_ordinals.entry(parent).or_default();
                            *ordinal += 1;
                            if let Some((resource_type, _)) = resource.name.split_once('[') {
                                resource.name = format!("{resource_type}[{ordinal}]");
                            }
                            let (name, identity) = owner
                                .as_ref()
                                .map(|(name, identity)| (name.as_str(), identity.as_str()))
                                .unwrap_or(("", ""));
                            resource.qualified_name = Some(format!(
                                "$dynamic${}:{name}{}:{identity}::{ordinal}",
                                name.len(),
                                identity.len()
                            ));
                            resource.qualified_name_origin = QualifiedNameOrigin::Lexical;
                        }
                    }
                }

                let mut pushed_scope = false;
                // Bind function scope to CFG host / function / lambda just pushed.
                if matches!(
                    kind,
                    "class_definition"
                        | "defined_resource_type"
                        | "node_definition"
                        | "function_declaration"
                        | "lambda"
                ) {
                    // CFG host is the last Function symbol pushed for this node (if any).
                    if let Some((idx, sym)) = ctx.symbols[before..]
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, s)| s.symbol_type == SymbolType::Function)
                        .map(|(i, s)| (before + i, s))
                    {
                        let params = sym.parameters.len() as u32;
                        let loc = ((node.end_position().row - node.start_position().row) + 1).max(1)
                            as u32;
                        let name = sym.name.clone();
                        let qn = sym.qualified_name.clone().unwrap_or_else(|| name.clone());
                        let depth_s = ctx.scopes.depth();
                        let mut frame = ScopeFrame::new(
                            ScopeKind::Function,
                            Some(name),
                            qn,
                            node.start_byte(),
                            node.end_byte(),
                            depth_s,
                        );
                        frame.symbol_idx = Some(idx);
                        frame.complexity.cyclomatic = 1;
                        frame.complexity.param_count = params;
                        frame.complexity.loc = loc;
                        ctx.scopes.push(frame);
                        pushed_scope = true;
                    }
                }

                let relation_start = relations.len();
                let call_owner = (kind == "function_call")
                    .then(|| {
                        ctx.scopes
                            .current_function()
                            .and_then(|frame| frame.symbol_idx)
                    })
                    .flatten()
                    .map(|index| {
                        ctx.symbols[index]
                            .qualified_name
                            .as_deref()
                            .unwrap_or(&ctx.symbols[index].name)
                    });
                plugin.collect_relation_at(
                    node,
                    source,
                    &file_path_str,
                    &mut relations,
                    call_owner,
                );
                if kind == "function_call"
                    && let Some(index) = ctx
                        .scopes
                        .current_function()
                        .and_then(|frame| frame.symbol_idx)
                {
                    let owner = &ctx.symbols[index];
                    for relation in &mut relations[relation_start..] {
                        if relation.relation_type == RelationType::Calls {
                            relation.from = owner
                                .qualified_name
                                .clone()
                                .unwrap_or_else(|| owner.name.clone());
                            relation.from_identity_discriminator =
                                owner.identity_discriminator_str().map(Into::into);
                        }
                    }
                }

                if ctx.scopes.current_function().is_some() {
                    if PUPPET_BRANCH_KINDS.contains(&kind) {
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

    // Build roles after the native walk so forward declarations and aliases
    // participate, without scanning all symbols at each reference site.
    let resource_types = crate::semantics::ResourceTypes::new(&ctx.symbols);
    relations.retain(|relation| resource_types.retain(relation));

    plugin.maybe_module_from_metadata(file_path, &mut ctx.symbols, &mut relations);
    crate::semantics::bind_global_functions(&ctx.symbols, &mut relations);
    rgctl_plugin_helpers::callable_identity::finish(
        rgctl_plugin_helpers::callable_identity::Policy::Puppet,
        &mut ctx.symbols,
        &mut relations,
    );

    lexical_targets.apply(file_path, &ctx.symbols, &mut relations);
    Ok(ExtractAllResult::from_parts(ctx.symbols, relations))
}
