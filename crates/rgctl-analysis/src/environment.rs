//! Native lexical binding links between separately lowered procedures.
//! Source is indexed through the cached tree; the origin query consumes only facts.
use crate::call_bindings::ValueRef;
use crate::cfg_builder::ParsedSourceFile;
use crate::operands::*;
use rgctl_error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;
use uuid::Uuid;

#[path = "java_fields.rs"]
mod java_fields;

#[path = "environment_program.rs"]
mod program;
pub use program::{
    EnvironmentExport, EnvironmentExternalRead, EnvironmentExternalStore, EnvironmentModule,
    link_environment_modules,
};

/// A declaration-qualified storage identity, independent of its read spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EnvironmentBinding {
    /// Owning module or procedure in this immutable analysis revision.
    pub owner: Uuid,
    /// Canonical first declaration in the lexical scope.
    pub declaration: OperandSpan,
}
/// One possible store/read dependency across procedure environments.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct EnvironmentTransfer {
    /// Canonical owning declaration.
    pub binding: EnvironmentBinding,
    /// Parameter entry or explicit initializer/assignment value.
    pub from: ValueRef,
    /// Exact native reference to this binding.
    pub to: ValueRef,
}
/// An implicit Java member read resolved to its native receiver.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentMemberRead {
    /// Function-qualified this value.
    pub receiver: ValueRef,
    /// Canonical declared member's name, scoped by the receiver object.
    pub member: String,
    /// Bare field reference requiring a member load.
    pub value: ValueRef,
}
/// A native literal/definition expression whose body has a separate graph identity.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct EnvironmentCallable {
    /// Callable creation/definition value in its enclosing procedure.
    pub value: ValueRef,
    /// Canonical separately lowered body.
    pub callee: Uuid,
}
/// Missing environment coverage; none of these means absence of impact.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum EnvironmentDiagnostic {
    /// No visible source declaration was established for this native read.
    UnresolvedRead {
        /// Exact native read expression.
        value: ValueRef,
        /// Unresolved source name.
        name: String,
    },
    /// A declaration was found but no modeled parameter/initializer/store supplies it.
    MissingProducer(EnvironmentBinding),
    /// A static field has an assignment whose RHS was not captured. Known
    /// producers remain possible, but cannot support a complete exclusion.
    IncompleteStorage(EnvironmentBinding),
    /// An implicit member needs a receiver not supplied by this procedure.
    MissingMemberReceiver(ValueRef),
    /// Literal syntax had no prepared canonical callable body/identity.
    MissingCallableDefinition(OperandSpan),
    /// Syntax/declaration/link/candidate budget was exhausted.
    LimitReached,
    /// A source import/package binding had no modeled source export.
    UnresolvedImport {
        /// Native consumer reference.
        value: ValueRef,
        /// Source module/package spelling.
        module: String,
        /// Imported declaration/member name.
        name: String,
    },
}
/// Native query-local environment facts; no source parsing occurs in the solver.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct EnvironmentFacts {
    /// Module-level producers available to canonical import/package linking.
    pub exports: Vec<EnvironmentExport>,
    /// Imported or same-package reads requiring program-level linking.
    pub external_reads: Vec<EnvironmentExternalRead>,
    /// Qualified static-field assignments, resolved with the complete source inventory.
    #[serde(default)]
    pub external_stores: Vec<EnvironmentExternalStore>,
    /// Go package clause, when present, for directory-qualified package identity.
    pub package_name: Option<String>,
    /// Possible stores joined to reads by owning binding.
    pub transfers: Vec<EnvironmentTransfer>,
    /// Explicit receiver-qualified field loads for bare member reads.
    pub member_reads: Vec<EnvironmentMemberRead>,
    /// Definition/literal values tied to canonical callable bodies.
    pub callables: Vec<EnvironmentCallable>,
    /// Partial or missing coverage evidence.
    pub diagnostics: Vec<EnvironmentDiagnostic>,
}
/// One prepared procedure, including the module initializer record.
#[derive(Clone, Copy)]
pub struct EnvironmentProcedure<'a> {
    /// Canonical function or query-local module UUID.
    pub id: Uuid,
    /// Native operands from the same cached tree and source revision.
    pub operands: &'a FunctionOperands,
}
/// Bounded source indexing and cross-procedure joins.
#[derive(Debug, Clone, Copy)]
pub struct EnvironmentLimits {
    /// Maximum inspected syntax nodes.
    pub max_nodes: usize,
    /// Maximum declaration/write records.
    pub max_declarations: usize,
    /// Maximum reference candidates and emitted links.
    pub max_checks: usize,
}
impl Default for EnvironmentLimits {
    fn default() -> Self {
        Self {
            max_nodes: 1_000_000,
            max_declarations: 50_000,
            max_checks: 250_000,
        }
    }
}
#[derive(Clone)]
struct Declaration {
    name: String,
    scope: OperandSpan,
    /// Native binding visibility can begin after its enclosing lexical scope.
    visibility: Option<OperandSpan>,
    function_declaration: bool,
    owner: Uuid,
    at: OperandSpan,
    field: bool,
    class: Option<OperandSpan>,
}
struct Write {
    name: String,
    at: OperandSpan,
    rhs: OperandSpan,
    owner: Uuid,
    declare: bool,
    scope: OperandSpan,
    field: bool,
    class: Option<OperandSpan>,
}
fn span(node: Node<'_>) -> Result<OperandSpan> {
    Ok(OperandSpan {
        start: u32::try_from(node.start_byte())
            .map_err(|_| Error::SerdeError("environment source exceeds u32".into()))?,
        end: u32::try_from(node.end_byte())
            .map_err(|_| Error::SerdeError("environment source exceeds u32".into()))?,
    })
}
fn contains(outer: OperandSpan, inner: OperandSpan) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}
fn environment_children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut cursor = node.walk();
    let mut first = true;
    let mut done = false;
    std::iter::from_fn(move || {
        while !done {
            let exists = if first {
                first = false;
                cursor.goto_first_child()
            } else {
                cursor.goto_next_sibling()
            };
            if !exists {
                done = true;
                return None;
            }
            let child = cursor.node();
            if child.is_named() {
                return Some(child);
            }
        }
        None
    })
}
#[path = "environment_scopes.rs"]
mod scopes;
use scopes::EnvironmentScopes;
#[path = "environment_bindings.rs"]
mod native_bindings;
fn is_class(kind: &str) -> bool {
    matches!(
        kind,
        "class_declaration"
            | "class_definition"
            | "class_body"
            | "interface_declaration"
            | "interface_body"
            | "enum_declaration"
            | "enum_body"
            | "record_declaration"
    )
}
fn is_block(kind: &str) -> bool {
    matches!(kind, "block" | "statement_block" | "compound_statement")
}
fn environment_name<'a>(mut node: Node<'_>, source: &'a [u8], language: &str) -> Option<&'a str> {
    for _ in 0..64 {
        if matches!(
            node.kind(),
            "identifier"
                | "simple_identifier"
                | "variable_name"
                | "variable"
                | "global_variable"
                | "name"
                | "word"
        ) {
            let text = node.utf8_text(source).ok()?;
            return Some(if language == "ruby" && node.kind() == "global_variable" {
                text
            } else {
                text.trim_start_matches('$')
            });
        }
        if matches!(
            node.kind(),
            "field_access"
                | "member_expression"
                | "field_expression"
                | "attribute"
                | "element_reference"
                | "index_expression"
                | "subscript_expression"
        ) {
            return None;
        }
        node = node
            .child_by_field_name("declarator")
            .or_else(|| node.child_by_field_name("name"))
            .or_else(|| {
                (node.named_child_count() == 1)
                    .then(|| node.named_child(0))
                    .flatten()
            })?;
    }
    None
}
struct DeclarationLookup<'declarations, 'native, 'source> {
    declarations: &'declarations [Declaration],
    by_name: &'declarations HashMap<String, Vec<usize>>,
    native: Option<&'native native_bindings::NativeBindings<'native, 'source>>,
}

fn resolve<'a>(
    name: &str,
    at: OperandSpan,
    language: &str,
    lookup: &DeclarationLookup<'a, '_, '_>,
    checks: &mut usize,
    limit: usize,
) -> Option<&'a Declaration> {
    let mut best: Option<&Declaration> = None;
    let native = lookup.native.and_then(|native| native.winning(name, at));
    for &i in lookup.by_name.get(name).into_iter().flatten() {
        if *checks >= limit {
            return None;
        }
        *checks += 1;
        let d = &lookup.declarations[i];
        if native.is_some_and(|native| {
            d.at != native.at
                && !(d.owner == native.owner
                    && d.scope == native.scope
                    && d.visibility == Some(native.visibility))
        }) {
            continue;
        }
        if d.field && language != "java" {
            continue;
        }
        let visibility = d.visibility.unwrap_or(d.scope);
        if contains(d.scope, at)
            && contains(visibility, at)
            && best.is_none_or(|old| {
                let old_visibility = old.visibility.unwrap_or(old.scope);
                (visibility.end - visibility.start, d.at.start)
                    < (old_visibility.end - old_visibility.start, old.at.start)
            })
        {
            best = Some(d)
        }
    }
    best
}
impl ParsedSourceFile {
    /// Resolve local/module/enclosing bindings using the cached native parse.
    /// Procedures and module must belong to these exact source bytes. Caller
    /// contexts and captured cells merge; no closure-instance exclusion is claimed.
    pub fn environment_facts(
        &self,
        language: &str,
        source: &[u8],
        module: Uuid,
        procedures: &[EnvironmentProcedure<'_>],
        limits: EnvironmentLimits,
    ) -> Result<EnvironmentFacts> {
        let mut procedures = procedures.to_vec();
        procedures.sort_by_key(|p| p.id);
        let procedures = &procedures;
        let root = self.tree().root_node();
        let root_span = span(root)?;
        let ids: HashMap<_, _> = procedures
            .iter()
            .filter(|p| p.id != module)
            .filter_map(|p| p.operands.span.map(|s| (s, p.id)))
            .collect();
        let mut output = EnvironmentFacts::default();
        let semantics = self.semantics().filter(|rules| rules.id == language);
        let scopes =
            EnvironmentScopes::build(root, source, language, &ids, module, limits, semantics)?;
        if scopes.limited {
            output.diagnostics.push(EnvironmentDiagnostic::LimitReached);
            return Ok(output);
        }
        let (imported, imports_limited) =
            program::imports(root, source, language, &scopes, limits.max_nodes)?;
        if imports_limited {
            output.diagnostics.push(EnvironmentDiagnostic::LimitReached);
        }
        // Capture permissions belong to the native body, not its read spelling.
        // Build once per prepared procedure rather than walking ancestors per use.
        let mut captures = HashMap::<Uuid, Option<HashSet<String>>>::new();
        if matches!(language, "php" | "ruby" | "cpp") {
            for (&at, &id) in &ids {
                let Some(node) =
                    root.named_descendant_for_byte_range(at.start as usize, at.end as usize)
                else {
                    continue;
                };
                let allowed = match (language, node.kind()) {
                    ("ruby", "method" | "singleton_method")
                    | ("php", "function_definition" | "method_declaration") => Some(HashSet::new()),
                    ("php", "anonymous_function") => {
                        let mut names = HashSet::new();
                        for clause in environment_children(node)
                            .filter(|n| n.kind() == "anonymous_function_use_clause")
                        {
                            for name in environment_children(clause) {
                                let name = if name.kind() == "by_ref" {
                                    name.named_child(0).unwrap_or(name)
                                } else {
                                    name
                                };
                                if let Some(name) = environment_name(name, source, language) {
                                    names.insert(name.to_owned());
                                }
                            }
                        }
                        Some(names)
                    }
                    ("cpp", "lambda_expression") => {
                        let capture = node.child_by_field_name("captures").or_else(|| {
                            environment_children(node)
                                .find(|n| n.kind() == "lambda_capture_specifier")
                        });
                        let text = capture
                            .and_then(|n| n.utf8_text(source).ok())
                            .unwrap_or("[]");
                        let parts: Vec<_> = text
                            .trim_matches(['[', ']'])
                            .split(',')
                            .map(str::trim)
                            .collect();
                        if parts.iter().any(|p| matches!(*p, "&" | "=")) {
                            None
                        } else {
                            Some(
                                parts
                                    .into_iter()
                                    .filter(|p| !p.contains('='))
                                    .map(|p| p.trim_start_matches('&').to_owned())
                                    .collect(),
                            )
                        }
                    }
                    _ => None,
                };
                captures.insert(id, allowed);
            }
        }
        output.package_name = environment_children(root)
            .find(|n| n.kind() == "package_clause")
            .and_then(|n| n.named_child(0))
            .and_then(|n| n.utf8_text(source).ok())
            .map(str::to_owned);

        let mut decls = Vec::new();
        let mut writes = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        let mut nodes = 0usize;
        // Python directives choose an existing cell/module binding, never a new local.
        let mut directives: HashMap<(Uuid, String), bool> = HashMap::new();
        while let Some(node) = stack.pop() {
            nodes += 1;
            if nodes > limits.max_nodes {
                output.diagnostics.push(EnvironmentDiagnostic::LimitReached);
                break;
            }
            if matches!(node.kind(), "global_statement" | "nonlocal_statement")
                || (language == "php" && node.kind() == "global_declaration")
            {
                let owner = scopes.owner(node);
                for name in environment_children(node)
                    .filter(|n| matches!(n.kind(), "identifier" | "variable_name" | "variable"))
                {
                    directives.insert(
                        (
                            owner,
                            environment_name(name, source, language)
                                .unwrap_or("")
                                .to_owned(),
                        ),
                        node.kind() != "nonlocal_statement",
                    );
                }
            }
            stack.extend(environment_children(node));
        }
        for p in procedures {
            if p.id == module {
                continue;
            }
            let Some(scope) = p.operands.span else {
                continue;
            };
            for f in &p.operands.formals {
                let Some(at) = p
                    .operands
                    .expressions
                    .get(f.value.0 as usize)
                    .and_then(|e| e.span)
                else {
                    continue;
                };
                let Some(name) = p.operands.operand_name(f.name) else {
                    continue;
                };
                let scope = if matches!(language, "go" | "java") {
                    root.named_descendant_for_byte_range(scope.start as usize, scope.end as usize)
                        .and_then(|n| n.child_by_field_name("body"))
                        .and_then(|n| span(n).ok())
                        .unwrap_or(scope)
                } else {
                    scope
                };
                decls.push(Declaration {
                    name: name.into(),
                    scope,
                    visibility: None,
                    function_declaration: false,
                    owner: p.id,
                    at,
                    field: false,
                    class: None,
                });
            }
        }
        stack = vec![root];
        nodes = 0;
        while let Some(node) = stack.pop() {
            nodes += 1;
            if nodes > limits.max_nodes || decls.len() + writes.len() >= limits.max_declarations {
                output.diagnostics.push(EnvironmentDiagnostic::LimitReached);
                break;
            }
            let node_span = span(node)?;
            if (crate::language_profile::native_callable_literal(language, node.kind())
                || matches!(
                    node.kind(),
                    "func_literal"
                        | "function_literal"
                        | "arrow_function"
                        | "lambda"
                        | "lambda_expression"
                        | "closure_expression"
                ))
                && !ids.contains_key(&node_span)
            {
                output
                    .diagnostics
                    .push(EnvironmentDiagnostic::MissingCallableDefinition(node_span));
            }

            if ids.get(&node_span).is_some_and(|id| *id != module)
                && !is_class(node.kind())
                && let Some(name) = node.child_by_field_name("name")
                && name.kind() == "identifier"
            {
                let owner = scopes.owner(node.parent().unwrap_or(root));
                let (scope, field) = scopes.scope(node, false);
                let text = name.utf8_text(source)?.to_owned();
                decls.push(Declaration {
                    name: text.clone(),
                    scope,
                    visibility: None,
                    function_declaration: true,
                    owner,
                    at: span(name)?,
                    field,
                    class: scopes.class(node),
                });
                writes.push(Write {
                    name: text,
                    at: span(name)?,
                    rhs: node_span,
                    owner,
                    declare: true,
                    scope,
                    field,
                    class: scopes.class(node),
                });
            }
            for (target, value) in crate::operands::local_write_sources(node) {
                let Some(name) = environment_name(target, source, language) else {
                    continue;
                };
                let at = span(target)?;
                if !seen.insert(at) {
                    continue;
                }
                let name = name.to_owned();
                let owner = scopes.owner(target);
                let variable_decl = matches!(
                    node.kind(),
                    "variable_declarator"
                        | "field_declaration"
                        | "constant_declaration"
                        | "variable_declaration"
                        | "lexical_declaration"
                        | "local_variable_declaration"
                        | "var_spec"
                        | "var_declaration"
                        | "short_var_declaration"
                        | "let_declaration"
                        | "let_statement"
                        | "declaration"
                        | "init_declarator"
                        | "static_item"
                        | "const_item"
                        | "property_declaration"
                        | "val_definition"
                        | "var_definition"
                        | "local_declaration_statement"
                        | "top_level_variable_declaration"
                        | "initialized_identifier"
                );
                let assignment_decl = matches!(
                    language,
                    "python" | "ruby" | "php" | "puppet" | "lua" | "bash" | "elixir"
                );
                let declare = variable_decl
                    || (assignment_decl && !directives.contains_key(&(owner, name.clone())));
                let global_cell = (language == "ruby" && name.starts_with('$'))
                    || (language == "lua" && node.kind() != "variable_declaration")
                    || (language == "bash" && owner == module);
                let function_scoped = matches!(language, "python" | "ruby" | "php" | "bash")
                    || (matches!(language, "javascript" | "typescript")
                        && (node.kind() == "variable_declaration"
                            || node
                                .parent()
                                .is_some_and(|n| n.kind() == "variable_declaration")));
                let (scope, field) = if global_cell {
                    (root_span, false)
                } else {
                    scopes.scope(target, function_scoped)
                };
                if declare {
                    decls.push(Declaration {
                        name: name.clone(),
                        scope,
                        visibility: None,
                        function_declaration: false,
                        owner: if global_cell { module } else { owner },
                        at,
                        field,
                        class: scopes.class(target),
                    });
                }
                if let Some(rhs) = value {
                    writes.push(Write {
                        name,
                        at,
                        rhs: span(rhs)?,
                        owner,
                        declare,
                        scope,
                        field,
                        class: scopes.class(target),
                    });
                }
            }
            stack.extend(environment_children(node));
        }
        let native = (!scopes.native_bindings.is_empty())
            .then(|| {
                native_bindings::NativeBindings::build(
                    &scopes,
                    &ids,
                    module,
                    root_span,
                    &directives,
                )
            })
            .transpose()?;
        if let Some(native) = native.as_ref() {
            if !native.reconcile(&mut decls, &mut writes, limits) {
                output.diagnostics.push(EnvironmentDiagnostic::LimitReached);
                return Ok(output);
            }
        }
        // Same scope/name/visibility is one cell; distinct native shadowing
        // declarations retain their source identities and visibility intervals.
        decls.sort_by(|a, b| {
            (
                a.scope.start,
                a.scope.end,
                &a.name,
                a.visibility.map(|s| (s.start, s.end)),
                a.owner,
                a.field,
                a.class.map(|s| (s.start, s.end)),
                a.at.start,
            )
                .cmp(&(
                    b.scope.start,
                    b.scope.end,
                    &b.name,
                    b.visibility.map(|s| (s.start, s.end)),
                    b.owner,
                    b.field,
                    b.class.map(|s| (s.start, s.end)),
                    b.at.start,
                ))
        });
        decls.dedup_by(|a, b| {
            a.scope == b.scope
                && a.name == b.name
                && a.visibility == b.visibility
                && a.owner == b.owner
                && a.field == b.field
                && a.class == b.class
        });
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, d) in decls.iter().enumerate() {
            by_name.entry(d.name.clone()).or_default().push(i);
        }
        let lookup = DeclarationLookup {
            declarations: &decls,
            by_name: &by_name,
            native: native.as_ref(),
        };
        let mut values = HashMap::new();
        let mut callable_spans = HashMap::new();
        for p in procedures {
            if p.id != module
                && let Some(s) = p.operands.span
            {
                callable_spans.insert(s, p.id);
            }
            for (i, e) in p.operands.expressions.iter().enumerate() {
                if let Some(s) = e.span {
                    values.entry((p.id, s)).or_insert(ExpressionId(i as u32));
                }
            }
        }
        let mut stores: HashMap<EnvironmentBinding, Vec<ValueRef>> = HashMap::new();
        let mut reads: HashMap<EnvironmentBinding, Vec<ValueRef>> = HashMap::new();
        let mut checks = 0usize;
        for p in procedures {
            for f in &p.operands.formals {
                if let Some(at) = p
                    .operands
                    .expressions
                    .get(f.value.0 as usize)
                    .and_then(|e| e.span)
                    && let Some(name) = p.operands.operand_name(f.name)
                    && let Some(d) = by_name
                        .get(name)
                        .into_iter()
                        .flatten()
                        .map(|&i| &decls[i])
                        .find(|d| d.owner == p.id && (d.at == at || contains(at, d.at)))
                {
                    stores
                        .entry(EnvironmentBinding {
                            owner: d.owner,
                            declaration: d.at,
                        })
                        .or_default()
                        .push(ValueRef {
                            function: p.id,
                            expression: f.value,
                        });
                }
            }
        }
        for w in writes {
            if checks >= limits.max_checks {
                break;
            }
            let d = if let Some(global) = directives.get(&(w.owner, w.name.clone())) {
                by_name
                    .get(&w.name)
                    .into_iter()
                    .flatten()
                    .map(|&i| &decls[i])
                    .filter(|d| {
                        if *global {
                            d.owner == module && !d.field
                        } else {
                            d.owner != w.owner && !d.field && contains(d.scope, w.at)
                        }
                    })
                    .min_by_key(|d| d.scope.end - d.scope.start)
            } else if w.declare {
                by_name
                    .get(&w.name)
                    .into_iter()
                    .flatten()
                    .map(|&i| &decls[i])
                    .find(|d| d.scope == w.scope && d.field == w.field && d.class == w.class)
            } else {
                resolve(
                    &w.name,
                    w.at,
                    language,
                    &lookup,
                    &mut checks,
                    limits.max_checks,
                )
            };
            if let Some(d) = d
                && language == "java"
                && d.field
                && scopes.is_static(d.at)
                && !values.contains_key(&(w.owner, w.rhs))
            {
                output
                    .diagnostics
                    .push(EnvironmentDiagnostic::IncompleteStorage(
                        EnvironmentBinding {
                            owner: d.owner,
                            declaration: d.at,
                        },
                    ));
            }
            if let Some(d) = d
                && (!d.field || (language == "java" && scopes.is_static(d.at)))
                && let Some(&value) = values.get(&(w.owner, w.rhs))
            {
                stores
                    .entry(EnvironmentBinding {
                        owner: d.owner,
                        declaration: d.at,
                    })
                    .or_default()
                    .push(ValueRef {
                        function: w.owner,
                        expression: value,
                    });
            }
        }
        for p in procedures {
            for (i, e) in p.operands.expressions.iter().enumerate() {
                if checks >= limits.max_checks {
                    break;
                }
                let value = ValueRef {
                    function: p.id,
                    expression: ExpressionId(i as u32),
                };
                let Some(at) = e.span else { continue };
                if let Some(&callee) = callable_spans.get(&at)
                    && callee != p.id
                {
                    output.callables.push(EnvironmentCallable { value, callee });
                }
                checks = checks.saturating_add(1);
                if let ExpressionKind::Member(member) = e.kind
                    && let Some(&base) = e.inputs.slice(&p.operands.inputs).and_then(|s| s.first())
                    && let Some(base_expr) = p.operands.expressions.get(base.0 as usize)
                    && let ExpressionKind::Name(name) = base_expr.kind
                    && let Some(name) = p.operands.operand_name(name)
                    && let Some(base_at) = base_expr.span
                    && resolve(
                        name,
                        base_at,
                        language,
                        &lookup,
                        &mut checks,
                        limits.max_checks,
                    )
                    .is_none()
                    && let Some(import) = program::imported(name, base_at, &imported)
                    && import.name.is_none()
                    && let Some(member) = p.operands.operand_name(member)
                {
                    output.external_reads.push(EnvironmentExternalRead {
                        value,
                        module: import.module.clone(),
                        name: member.into(),
                    });
                }
                let ExpressionKind::Name(n) = e.kind else {
                    continue;
                };
                let Some(name) = p.operands.operand_name(n) else {
                    continue;
                };
                let force_global = directives.get(&(p.id, name.to_owned())).copied() == Some(true)
                    || (language == "puppet" && name.starts_with("::"));
                let name = if language == "puppet" {
                    name.trim_start_matches("::")
                } else {
                    name
                };
                let resolved = resolve(name, at, language, &lookup, &mut checks, limits.max_checks);
                let resolved = if force_global {
                    by_name
                        .get(name)
                        .into_iter()
                        .flatten()
                        .map(|&i| &decls[i])
                        .find(|d| d.owner == module && !d.field)
                } else {
                    resolved
                };
                let resolved = resolved.filter(|d| {
                    scopes.can_capture(p.id, d, module)
                        && !(d.owner != p.id
                            && !force_global
                            && captures
                                .get(&p.id)
                                .and_then(Option::as_ref)
                                .is_some_and(|names| !names.contains(name))
                            && !(language == "cpp" && d.owner == module)
                            && !(language == "ruby" && name.starts_with('$')))
                        && !(language == "php"
                            && p.id != module
                            && d.owner == module
                            && !force_global)
                        && !(language == "ruby"
                            && p.id != module
                            && d.owner == module
                            && !name.starts_with('$'))
                });
                if let Some(d) = resolved {
                    if d.field && !(language == "java" && scopes.is_static(d.at)) {
                        let node = root
                            .named_descendant_for_byte_range(at.start as usize, at.end as usize);
                        if language == "java"
                            && node.and_then(|node| scopes.class(node)) == d.class
                            && let Some(receiver) = p
                                .operands
                                .formals
                                .iter()
                                .find(|f| f.kind == FormalKind::Receiver)
                        {
                            output.member_reads.push(EnvironmentMemberRead {
                                receiver: ValueRef {
                                    function: p.id,
                                    expression: receiver.value,
                                },
                                member: d.name.clone(),
                                value,
                            });
                        } else {
                            output
                                .diagnostics
                                .push(EnvironmentDiagnostic::MissingMemberReceiver(value));
                        }
                    } else {
                        reads
                            .entry(EnvironmentBinding {
                                owner: d.owner,
                                declaration: d.at,
                            })
                            .or_default()
                            .push(value);
                    }
                } else if !p
                    .operands
                    .formals
                    .iter()
                    .any(|f| p.operands.operand_name(f.name) == Some(name))
                {
                    if let Some(import) = program::imported(name, at, &imported) {
                        if let Some(imported_name) = &import.name {
                            output.external_reads.push(EnvironmentExternalRead {
                                value,
                                module: import.module.clone(),
                                name: imported_name.clone(),
                            });
                        }
                    } else if language == "go" {
                        output.external_reads.push(EnvironmentExternalRead {
                            value,
                            module: "@package".into(),
                            name: name.into(),
                        });
                    }
                    output
                        .diagnostics
                        .push(EnvironmentDiagnostic::UnresolvedRead {
                            value,
                            name: name.into(),
                        });
                }
            }
        }
        for d in decls
            .iter()
            .filter(|d| d.owner == module && !d.field && d.scope == root_span)
        {
            let binding = EnvironmentBinding {
                owner: d.owner,
                declaration: d.at,
            };
            let mut values = stores.get(&binding).cloned().unwrap_or_default();
            values.sort_by_key(|v| (v.function, v.expression.0));
            values.dedup();
            output.exports.push(EnvironmentExport {
                name: d.name.clone(),
                binding,
                values,
            });
        }
        if language == "java" {
            java_fields::index(
                root,
                source,
                &scopes,
                &decls,
                &by_name,
                &stores,
                &values,
                limits,
                &mut output,
            )?;
        }
        if language == "java" {
            let mut by_export = HashMap::<&str, Vec<&EnvironmentExport>>::new();
            for export in &output.exports {
                by_export.entry(&export.name).or_default().push(export);
            }
            'java_reads: for read in &output.external_reads {
                if read.module != "@java" {
                    continue;
                }
                for export in by_export.get(read.name.as_str()).into_iter().flatten() {
                    for &from in &export.values {
                        if checks >= limits.max_checks {
                            break 'java_reads;
                        }
                        checks += 1;
                        output.transfers.push(EnvironmentTransfer {
                            binding: export.binding,
                            from,
                            to: read.value,
                        });
                    }
                }
            }
        }
        let callable_values: HashSet<_> = output.callables.iter().map(|c| c.value).collect();
        let mut ordered: Vec<_> = reads.into_iter().collect();
        ordered.sort_by_key(|(b, _)| (b.owner, b.declaration.start, b.declaration.end));
        'bindings: for (binding, mut uses) in ordered {
            let mut sources = stores.remove(&binding).unwrap_or_default();
            // Ordinary local RD stays authoritative unless this cell crosses a procedure boundary.
            if !uses
                .iter()
                .chain(&sources)
                .any(|v| v.function != binding.owner)
                && !sources
                    .iter()
                    .any(|source| callable_values.contains(source))
            {
                continue;
            }
            uses.sort_by_key(|v| (v.function, v.expression.0));
            uses.dedup();
            sources.sort_by_key(|v| (v.function, v.expression.0));
            sources.dedup();
            if sources.is_empty() {
                output
                    .diagnostics
                    .push(EnvironmentDiagnostic::MissingProducer(binding));
            }
            for &from in &sources {
                for &to in &uses {
                    if checks >= limits.max_checks {
                        break 'bindings;
                    }
                    checks += 1;
                    if from != to {
                        output
                            .transfers
                            .push(EnvironmentTransfer { binding, from, to });
                    }
                }
            }
        }
        if checks >= limits.max_checks {
            output.diagnostics.push(EnvironmentDiagnostic::LimitReached);
        }
        output
            .callables
            .sort_by_key(|c| (c.value.function, c.value.expression.0, c.callee));
        output
            .member_reads
            .sort_by_key(|r| (r.value.function, r.value.expression.0));
        Ok(output)
    }
}
#[cfg(test)]
#[path = "tests/environment_tests.rs"]
mod tests;
