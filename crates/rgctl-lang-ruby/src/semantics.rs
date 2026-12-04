//! Ruby ownership and dispatch policy, shared by native and legacy extraction.
use rgctl_plugin_api::{
    CallBinding, CallDispatch, CallFileIndex, CallNamespace, DispatchKind, LanguageSemantics,
    QualifiedNameOrigin, Relation, Symbol, SymbolType, no_additional_bindings,
    push_call_relation_from_indexed_with_binding, ruby_call_callee,
};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 6,
    dispatch_policy: rgctl_plugin_api::DispatchPolicy::RubyModules,
    ..LanguageSemantics::new(
        "ruby",
        CallNamespace::NamedCallables,
        true,
        no_additional_bindings,
    )
};

/// A normal `def` inside an eigenclass defines a class-side method. Nested
/// ordinary class/module bodies restore their own instance-method namespace.
pub(crate) fn singleton_method(node: Node<'_>, singleton_body: bool) -> bool {
    node.kind() == "singleton_method" || singleton_body
}

pub(crate) fn method_name(owner: &str, name: &str, singleton: bool) -> String {
    if singleton {
        format!("{owner}.{name}")
    } else {
        format!("{owner}#{name}")
    }
}

fn call_hints(
    call: Node<'_>,
    source: &[u8],
    from: &Symbol,
    callee: &str,
) -> (Option<String>, Option<String>) {
    if matches!(
        callee,
        "require"
            | "require_relative"
            | "include"
            | "prepend"
            | "extend"
            | "attr_reader"
            | "attr_writer"
            | "attr_accessor"
            | "private"
            | "protected"
            | "public"
            | "raise"
            | "puts"
            | "print"
    ) {
        return (None, None);
    }
    match call.child_by_field_name("receiver") {
        None => own_receiver(from, callee),
        Some(receiver) if receiver.kind() == "self" => own_receiver(from, callee),
        Some(receiver) if matches!(receiver.kind(), "constant" | "scope_resolution") => {
            let Some(owner) = receiver
                .utf8_text(source)
                .ok()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return (None, None);
            };
            (
                Some(owner.to_owned()),
                Some(method_name(owner, callee, true)),
            )
        }
        _ => (None, None),
    }
}

fn own_receiver(from: &Symbol, callee: &str) -> (Option<String>, Option<String>) {
    let Some(qualified) = from.qualified_name.as_deref() else {
        return (None, None);
    };
    let Some((owner, singleton)) = qualified
        .rsplit_once('#')
        .map(|(owner, _)| (owner, false))
        .or_else(|| {
            qualified.rsplit_once('.').map(|(owner, name)| {
                // Instance constructors retain their established `.<init>` identity.
                (owner, name != "<init>")
            })
        })
    else {
        return (None, None);
    };
    (
        Some(owner.to_owned()),
        Some(method_name(owner, callee, singleton)),
    )
}

/// Source-ordered constructor/local association, independent of repository-wide
/// selector matches or the caller's unrelated `Instantiates` relations.
#[derive(Default)]
pub(crate) struct ReceiverBindings {
    owners: HashMap<usize, String>,
}

impl ReceiverBindings {
    pub(crate) fn new(root: Node<'_>, source: &[u8], symbols: &[Symbol]) -> Self {
        struct Scope<'s> {
            locals: HashMap<&'s str, String>,
            namespace: String,
            branch_writes: Vec<HashSet<&'s str>>,
        }
        enum Visit<'t, 's> {
            Enter(Node<'t>, usize),
            Assign(&'s str, Option<String>),
            LeaveScope,
            LeaveBranch(HashMap<&'s str, String>),
        }
        fn collect_assigned_locals<'s>(
            node: Node<'_>,
            source: &'s [u8],
            out: &mut HashSet<&'s str>,
        ) {
            let mut work = vec![(node, 0usize)];
            while let Some((cur, depth)) = work.pop() {
                if depth > 2048 {
                    continue;
                }
                let binding = match cur.kind() {
                    "assignment" | "operator_assignment" => cur.child_by_field_name("left"),
                    // Ruby for-loop patterns rebind locals in the enclosing
                    // scope even without an assignment node in the body.
                    "for" => cur.child_by_field_name("pattern"),
                    _ => None,
                };
                if let Some(left) = binding {
                    let mut lefts = vec![(left, 0usize)];
                    while let Some((lhs, ldepth)) = lefts.pop() {
                        if ldepth > 2048 {
                            continue;
                        }
                        if lhs.kind() == "identifier" {
                            if let Ok(name) = lhs.utf8_text(source) {
                                out.insert(name);
                            }
                        } else if matches!(
                            lhs.kind(),
                            "left_assignment_list"
                                | "destructured_left_assignment"
                                | "rest_assignment"
                        ) {
                            let mut c = lhs.walk();
                            for ch in lhs.named_children(&mut c) {
                                lefts.push((ch, ldepth + 1));
                            }
                        }
                    }
                }
                let mut c = cur.walk();
                for ch in cur.named_children(&mut c) {
                    work.push((ch, depth + 1));
                }
            }
        }
        let declared: HashSet<_> = symbols
            .iter()
            .filter(|symbol| matches!(symbol.symbol_type, SymbolType::Class | SymbolType::Module))
            .filter_map(|symbol| symbol.qualified_name.as_deref())
            .collect();
        let mut bindings = Self::default();
        let mut scopes = vec![Scope {
            locals: HashMap::new(),
            namespace: String::new(),
            branch_writes: Vec::new(),
        }];
        let mut stack = vec![Visit::Enter(root, 0)];
        while let Some(visit) = stack.pop() {
            match visit {
                Visit::LeaveScope => {
                    scopes.pop();
                }
                Visit::LeaveBranch(pre_branch) => {
                    if let Some(scope) = scopes.last_mut() {
                        let written = scope.branch_writes.pop().unwrap_or_default();
                        scope.locals = pre_branch;
                        for name in &written {
                            scope.locals.remove(name);
                        }
                        if let Some(parent_writes) = scope.branch_writes.last_mut() {
                            parent_writes.extend(written);
                        }
                    }
                }
                Visit::Assign(name, owner) => {
                    if let Some(scope) = scopes.last_mut() {
                        if let Some(writes) = scope.branch_writes.last_mut() {
                            writes.insert(name);
                        }
                        if let Some(owner) = owner {
                            scope.locals.insert(name, owner);
                        } else {
                            scope.locals.remove(name);
                        }
                    }
                }
                Visit::Enter(node, depth) => {
                    if depth > 2048 {
                        continue;
                    }
                    let Some(scope) = scopes.last_mut() else {
                        continue;
                    };
                    let kind = node.kind();
                    if matches!(
                        kind,
                        "class"
                            | "module"
                            | "method"
                            | "singleton_method"
                            | "singleton_class"
                            | "lambda"
                            | "block"
                            | "do_block"
                    ) {
                        let mut namespace = scope.namespace.clone();
                        if matches!(kind, "class" | "module") {
                            if let Some(name) = node
                                .child_by_field_name("name")
                                .and_then(|name| name.utf8_text(source).ok())
                            {
                                namespace = if name.starts_with("::") || namespace.is_empty() {
                                    name.trim_start_matches("::").to_owned()
                                } else {
                                    format!("{namespace}::{name}")
                                };
                            }
                        }
                        // Blocks can mutate captured Ruby locals. Do not carry
                        // their writes or shadowed parameters across scopes.
                        if matches!(kind, "lambda" | "block" | "do_block") {
                            let mut assigned = HashSet::new();
                            collect_assigned_locals(node, source, &mut assigned);
                            for name in assigned {
                                scope.locals.remove(name);
                                if let Some(writes) = scope.branch_writes.last_mut() {
                                    writes.insert(name);
                                }
                            }
                        }
                        scopes.push(Scope {
                            locals: HashMap::new(),
                            namespace,
                            branch_writes: Vec::new(),
                        });
                        stack.push(Visit::LeaveScope);
                    }
                    let Some(scope) = scopes.last_mut() else {
                        continue;
                    };
                    if matches!(
                        kind,
                        "while" | "until" | "for" | "while_modifier" | "until_modifier"
                    ) {
                        // Invalidate any local assigned inside a loop before entering,
                        // while preserving untouched locals.
                        let mut assigned = HashSet::new();
                        collect_assigned_locals(node, source, &mut assigned);
                        for name in &assigned {
                            scope.locals.remove(name);
                        }
                        let pre_branch = scope.locals.clone();
                        scope.branch_writes.push(assigned);
                        stack.push(Visit::LeaveBranch(pre_branch));
                    } else if matches!(
                        kind,
                        "if" | "unless"
                            | "case"
                            | "when"
                            | "in"
                            | "else"
                            | "elsif"
                            | "rescue"
                            | "ensure"
                            | "conditional"
                            | "if_modifier"
                            | "unless_modifier"
                    ) {
                        // No branch join is claimed as a proven value, but locals
                        // never written inside the branch retain their proven owner.
                        let pre_branch = scope.locals.clone();
                        scope.branch_writes.push(HashSet::new());
                        stack.push(Visit::LeaveBranch(pre_branch));
                    }
                    if matches!(kind, "assignment" | "operator_assignment") {
                        if let Some(left) = node.child_by_field_name("left") {
                            let mut lefts = vec![(left, 0usize)];
                            while let Some((left, ldepth)) = lefts.pop() {
                                if ldepth > 2048 {
                                    continue;
                                }
                                if left.kind() == "identifier" {
                                    if let Ok(name) = left.utf8_text(source) {
                                        scope.locals.remove(name);
                                        if let Some(writes) = scope.branch_writes.last_mut() {
                                            writes.insert(name);
                                        }
                                    }
                                } else if matches!(
                                    left.kind(),
                                    "left_assignment_list"
                                        | "destructured_left_assignment"
                                        | "rest_assignment"
                                ) {
                                    let mut c = left.walk();
                                    let start = lefts.len();
                                    for child in left.named_children(&mut c) {
                                        lefts.push((child, ldepth + 1));
                                    }
                                    lefts[start..].reverse();
                                }
                            }
                            if kind == "assignment" && left.kind() == "identifier" {
                                if let Ok(name) = left.utf8_text(source) {
                                    let owner =
                                        node.child_by_field_name("right").and_then(|right| {
                                            constructor_owner(
                                                right,
                                                source,
                                                &scope.namespace,
                                                &declared,
                                            )
                                        });
                                    // The right-hand side executes before the local is bound.
                                    stack.push(Visit::Assign(name, owner));
                                }
                            }
                        }
                    }
                    if kind == "call" {
                        if let Some(receiver) = node.child_by_field_name("receiver") {
                            let owner = if receiver.kind() == "identifier" {
                                receiver
                                    .utf8_text(source)
                                    .ok()
                                    .and_then(|name| scope.locals.get(name))
                                    .cloned()
                            } else {
                                constructor_owner(receiver, source, &scope.namespace, &declared)
                            };
                            if let Some(owner) = owner {
                                bindings.owners.insert(node.id(), owner);
                            }
                        }
                    }
                    let mut c = node.walk();
                    let start = stack.len();
                    for child in node.named_children(&mut c) {
                        stack.push(Visit::Enter(child, depth + 1));
                    }
                    stack[start..].reverse();
                }
            }
        }
        bindings
    }
}

fn constructor_owner(
    call: Node<'_>,
    source: &[u8],
    namespace: &str,
    declared: &HashSet<&str>,
) -> Option<String> {
    if call.kind() != "call" || ruby_call_callee(call, source).as_deref() != Some("new") {
        return None;
    }
    let receiver = call.child_by_field_name("receiver")?;
    if !matches!(receiver.kind(), "constant" | "scope_resolution") {
        return None;
    }
    let written = receiver.utf8_text(source).ok()?.trim();
    if written.starts_with("::") {
        return Some(written.trim_start_matches("::").to_owned());
    }
    let mut enclosing = namespace;
    while !enclosing.is_empty() {
        let candidate = format!("{enclosing}::{written}");
        if declared.contains(candidate.as_str()) {
            return Some(candidate);
        }
        enclosing = enclosing.rsplit_once("::").map_or("", |(parent, _)| parent);
    }
    Some(written.to_owned())
}

/// Reuse shared call span/metadata mechanics, then supply native Ruby evidence
/// before callable finalization. The per-file index avoids symbol scans per call.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_call(
    node: Node<'_>,
    source: &[u8],
    file: &Path,
    symbols: &[Symbol],
    index: &CallFileIndex<'_>,
    from: &Symbol,
    receivers: &ReceiverBindings,
    relations: &mut Vec<Relation>,
) {
    let Some(callee) = ruby_call_callee(node, source) else {
        return;
    };
    let binding = match node.child_by_field_name("receiver") {
        None => CallBinding::Named,
        Some(receiver) if receiver.kind() == "self" => CallBinding::Named,
        Some(receiver) if matches!(receiver.kind(), "constant" | "scope_resolution") => {
            CallBinding::Qualified
        }
        Some(_) => CallBinding::Receiver,
    };
    let first = relations.len();
    push_call_relation_from_indexed_with_binding(
        node, source, file, symbols, index, from, "ruby", binding, relations,
    );
    for relation in &mut relations[first..] {
        let (owner, target) = if let Some(owner) = receivers.owners.get(&node.id()) {
            relation.dispatch = Some(Box::new(CallDispatch {
                kind: DispatchKind::Receiver,
                owner: owner.clone().into_boxed_str(),
                selector: None,
            }));
            (
                Some(owner.clone()),
                Some(method_name(owner, &callee, false)),
            )
        } else {
            call_hints(node, source, from, &callee)
        };
        relation.to_type_hint = owner;
        if target.is_some() {
            // A unique bare method in another dispatch namespace is not evidence
            // that it is callable on this receiver. Preserve the name for MRO.
            relation.to.clone_from(&callee);
        }
        relation.to_qualified_hint = target;
        relation.to_qualified_hint_origin = QualifiedNameOrigin::Native;
        relation.inferred_callable_owner = false;
    }
}
