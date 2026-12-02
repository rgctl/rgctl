//! Ruby ownership and dispatch policy, shared by native and legacy extraction.
use rgctl_plugin_api::{
    CallFileIndex, CallNamespace, LanguageSemantics, QualifiedNameOrigin, Relation, Symbol,
    no_additional_bindings, push_call_relation_from_indexed, ruby_call_callee,
};
use std::path::Path;
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 3,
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

/// Reuse shared call span/metadata mechanics, then supply native Ruby evidence
/// before callable finalization. The per-file index avoids symbol scans per call.
pub(crate) fn emit_call(
    node: Node<'_>,
    source: &[u8],
    file: &Path,
    symbols: &[Symbol],
    index: &CallFileIndex<'_>,
    from: &Symbol,
    relations: &mut Vec<Relation>,
) {
    let Some(callee) = ruby_call_callee(node, source) else {
        return;
    };
    let first = relations.len();
    push_call_relation_from_indexed(node, source, file, symbols, index, from, "ruby", relations);
    for relation in &mut relations[first..] {
        let (owner, target) = call_hints(node, source, from, &callee);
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
