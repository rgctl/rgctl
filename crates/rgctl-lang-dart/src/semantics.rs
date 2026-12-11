//! Dart collection and statement loop binding visibility.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, LexicalCallTargets};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = {
    let mut rules = LanguageSemantics::new("dart", CallNamespace::Values, true, observe);
    rules.lexical_scope = |kind| kind == "for_element";
    rules.version = 7;
    rules.dispatch_policy = rgctl_plugin_api::DispatchPolicy::RightmostMixins;
    rules
};

fn observe<'s>(node: Node<'_>, source: &'s [u8], bindings: &mut LexicalCallTargets<'s>) {
    if node.kind() == "local_function_declaration" {
        let signature = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "function_signature");
        if let Some(name) = signature.and_then(|signature| signature.child_by_field_name("name")) {
            let mut parent = node.parent();
            for _ in 0..2048 {
                let Some(scope) = parent else {
                    break;
                };
                if scope.kind() == "block" {
                    // A lexical callable must not become an implicit member.
                    // Its source owner identity is independent of this receiver proof.
                    bindings.bind_value_in_range(
                        name,
                        node,
                        source,
                        node.start_byte(),
                        scope.end_byte(),
                    );
                    break;
                }
                parent = scope.parent();
            }
        }
    }

    if !matches!(node.kind(), "for_element" | "for_statement")
        || node.child_by_field_name("value").is_none()
    {
        return;
    }
    let mut cursor = node.walk();
    let mut body = node.children_by_field_name("body", &mut cursor);
    let Some(first) = body.next() else { return };
    let start = first.start_byte();
    let end = body.last().map_or(first.end_byte(), |last| last.end_byte());
    if let Some(name) = node.child_by_field_name("name") {
        bindings.bind_value_in_range(name, name, source, start, end);
        return;
    }
    // Dart 3 destructuring: only grammar-proven variable patterns bind.
    // Constants, labels, property names and types are evaluated/matched instead.
    let mut pending = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.end_byte()
            <= node
                .child_by_field_name("value")
                .map_or(0, |value| value.start_byte())
        {
            pending.push((child, 0usize));
        }
    }
    while let Some((pattern, depth)) = pending.pop() {
        if depth > 2048 {
            continue;
        }
        if pattern.kind() == "variable_pattern" {
            if let Some(name) = pattern.child_by_field_name("name") {
                bindings.bind_value_in_range(name, name, source, start, end);
            }
        } else if matches!(
            pattern.kind(),
            "list_pattern" | "record_pattern" | "object_pattern" | "map_pattern" | "rest_pattern"
        ) {
            let mut cursor = pattern.walk();
            for child in pattern.named_children(&mut cursor) {
                pending.push((child, depth + 1));
            }
        }
    }
}

use rgctl_plugin_api::{
    BindingVisibility, ImportBinding, ImportCallIndex, Relation, SourceLocation, Symbol, SymbolType,
};

/// Pinned Dart import grammar supplies aliases and ordered combinators directly.
pub(crate) fn import_symbol(node: Node<'_>, source: &[u8], file: &str) -> Option<Symbol> {
    let mut specification = node;
    for _ in 0..4 {
        if specification.kind() == "import_specification" {
            break;
        }
        specification = specification
            .named_children(&mut specification.walk())
            .find(|child| matches!(child.kind(), "library_import" | "import_specification"))?;
    }
    if specification.kind() != "import_specification" {
        return None;
    }
    let uri_node = specification.child_by_field_name("uri")?;
    // Conditional imports have no unique statically selected library.
    let mut cursor = uri_node.walk();
    if uri_node
        .named_children(&mut cursor)
        .any(|child| child.kind() == "configuration_uri")
    {
        return None;
    }
    let module = uri_node
        .utf8_text(source)
        .ok()?
        .trim()
        .trim_matches(['\'', '"']);
    let alias_node = specification.child_by_field_name("alias");
    let local = alias_node
        .and_then(|name| name.utf8_text(source).ok())
        .unwrap_or("*");
    let mut show: Option<Vec<Box<str>>> = None;
    let mut hide: Vec<Box<str>> = Vec::new();
    for combinator in specification.named_children(&mut specification.walk()) {
        if combinator.kind() != "combinator" {
            continue;
        }
        let names: Vec<Box<str>> = combinator
            .named_children(&mut combinator.walk())
            .filter(|name| name.kind() == "identifier")
            .filter_map(|name| name.utf8_text(source).ok().map(Box::<str>::from))
            .collect();
        if combinator
            .child(0)
            .is_some_and(|keyword| keyword.kind() == "show")
        {
            if let Some(previous) = &mut show {
                previous.retain(|name| names.contains(name));
            } else {
                show = Some(names);
            }
        } else {
            hide.extend(names);
        }
    }
    let mut symbol = Symbol {
        name: local.to_owned(),
        symbol_type: SymbolType::Import,
        qualified_name: Some(module.to_owned()),
        import_binding: Some(Box::new(ImportBinding {
            local: local.into(),
            target: module.into(),
            module: Some(module.into()),
            has_show: show.is_some(),
            show: show.unwrap_or_default(),
            hide,
            ..Default::default()
        })),
        location: SourceLocation {
            file: file.to_owned(),
            start_line: node.start_position().row + 1,
            end_line: node.end_position().row + 1,
            start_column: node.start_position().column,
            end_column: node.end_position().column,
        },
        language: Some("dart".into()),
        ..Default::default()
    };
    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, alias_node);
    Some(symbol)
}

pub(crate) struct Imports<'a> {
    index: ImportCallIndex<'a>,
}
impl<'a> Imports<'a> {
    pub(crate) fn new(symbols: &'a [Symbol]) -> Self {
        Self {
            index: ImportCallIndex::new(symbols),
        }
    }
    pub(crate) fn heritage(
        &self,
        target: &str,
        at: usize,
    ) -> Option<Box<rgctl_plugin_api::ImportCall>> {
        let (prefix, member) = target.split_once('.')?;
        self.index
            .select(prefix, Some(member), u32::try_from(at).ok()?)
            .map(Box::new)
    }

    pub(crate) fn annotate(
        &self,
        call: Node<'_>,
        source: &[u8],
        visibility: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        let Some(function) = call.child_by_field_name("function") else {
            return;
        };
        if function.kind() != "member_expression" {
            return;
        }
        let Some(object) = function.child_by_field_name("object") else {
            return;
        };
        if object.kind() != "identifier" {
            return;
        }
        let Ok(local) = object.utf8_text(source) else {
            return;
        };
        if visibility.contains(local, object.start_byte()) {
            return;
        }
        let Some(member) = function
            .child_by_field_name("property")
            .and_then(|p| p.utf8_text(source).ok())
        else {
            return;
        };
        let Ok(at) = u32::try_from(function.start_byte()) else {
            return;
        };
        let Some(binding) = self.index.select(local, Some(member), at) else {
            return;
        };
        for relation in relations {
            if !relation.indirect_call {
                relation.import_call = Some(Box::new(binding.clone()));
                relation.call_binding = rgctl_plugin_api::CallBinding::Named;
            }
        }
    }
}

/// The pinned grammar aliases an outer `<...>` argument wrapper to `type`.
/// Only direct named-type headers belong to the heritage list; descendants of
/// an application are argument types, never additional parents.
pub(crate) fn heritage_targets(node: Node<'_>, source: &[u8]) -> Vec<(String, usize)> {
    let mut targets = Vec::new();
    for child in node.named_children(&mut node.walk()) {
        if child.kind() != "type" || child.child(0).is_some_and(|first| first.kind() == "<") {
            continue;
        }
        let mut qualified = String::new();
        for component in child.named_children(&mut child.walk()) {
            if component.kind() != "type_identifier" {
                continue;
            }
            let Ok(name) = component.utf8_text(source) else {
                continue;
            };
            if !qualified.is_empty() {
                qualified.push('.');
            }
            qualified.push_str(name);
        }
        if !qualified.is_empty() {
            targets.push((qualified, child.start_byte()));
        }
    }
    targets
}

/// Preserve lexical receiver intent; hierarchy lookup belongs to the shared resolver.
pub(crate) fn annotate_dispatch(
    call: Node<'_>,
    source: &[u8],
    receiver: Option<&Symbol>,
    visibility: &BindingVisibility<'_>,
    families: &MemberFamilies,
    relations: &mut [Relation],
) {
    use rgctl_plugin_api::{CallDispatch, DispatchKind, RelationType};
    let Some(receiver) = receiver else {
        return;
    };
    let owner = receiver.qualified_name.as_deref().unwrap_or(&receiver.name);
    let Some(function) = call.child_by_field_name("function") else {
        return;
    };
    let kind = match function.kind() {
        "identifier" => {
            let Ok(name) = function.utf8_text(source) else {
                return;
            };
            if visibility.binding_at(name, function.start_byte()).is_some()
                || !families.contains(owner, name)
            {
                return;
            }
            DispatchKind::SelfReceiver
        }
        "member_expression" => {
            // The pinned grammar leaves this/super unnamed rather than in
            // the object field. Same-spelled ordinary identifiers are not keywords.
            let mut cursor = function.walk();
            let keyword = function
                .children(&mut cursor)
                .find(|child| matches!(child.kind(), "super" | "this"));
            match keyword.map(|node| node.kind()) {
                Some("super") => DispatchKind::Parent,
                Some("this") => DispatchKind::SelfReceiver,
                _ => return,
            }
        }
        _ => return,
    };
    for relation in relations
        .iter_mut()
        .filter(|relation| relation.relation_type == RelationType::Calls)
    {
        if relation.import_call.is_some() || relation.indirect_call {
            continue;
        }
        relation.dispatch = Some(Box::new(CallDispatch {
            kind,
            owner: owner.into(),
            selector: None,
        }));
    }
}

/// Names proven to belong to a local source member family. This records only
/// existence; ordering, ambiguity and implementation choice remain in the shared resolver.
pub(crate) struct MemberFamilies {
    owners: std::collections::HashMap<Box<str>, std::collections::HashSet<Box<str>>>,
}
impl MemberFamilies {
    pub(crate) fn new(
        symbols: &[Symbol],
        relations: &[Relation],
        requests: &[(&str, &str)],
    ) -> Self {
        use std::collections::{HashMap, HashSet};
        let mut requested: HashMap<&str, HashSet<&str>> = HashMap::new();
        for &(owner, name) in requests {
            requested.entry(name).or_default().insert(owner);
        }
        let mut declarations: HashMap<&str, Vec<&str>> = HashMap::new();
        for symbol in symbols {
            if let Some(owner) = symbol.dispatch_owner.as_deref() {
                declarations.entry(&symbol.name).or_default().push(owner);
            }
        }
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for relation in relations.iter().filter(|relation| {
            matches!(
                relation.relation_type,
                rgctl_plugin_api::RelationType::Extends
                    | rgctl_plugin_api::RelationType::Implements
            )
        }) {
            children
                .entry(
                    relation
                        .to_qualified_hint
                        .as_deref()
                        .unwrap_or(&relation.to),
                )
                .or_default()
                .push(&relation.from);
        }
        let mut owners: HashMap<Box<str>, HashSet<Box<str>>> = HashMap::new();
        for (name, wanted) in requested {
            let mut pending: Vec<_> = declarations
                .get(name)
                .into_iter()
                .flatten()
                .map(|owner| (*owner, 0usize))
                .collect();
            let mut seen = HashSet::new();
            while let Some((owner, depth)) = pending.pop() {
                if depth > 2048 || !seen.insert(owner) {
                    continue;
                }
                if wanted.contains(owner) {
                    owners.entry(owner.into()).or_default().insert(name.into());
                }
                if let Some(derived) = children.get(owner) {
                    pending.extend(derived.iter().map(|child| (*child, depth + 1)));
                }
            }
        }
        Self { owners }
    }
    fn contains(&self, owner: &str, name: &str) -> bool {
        self.owners
            .get(owner)
            .is_some_and(|members| members.contains(name))
    }
}

/// Static members and constructors do not participate in Dart override contracts.
pub(crate) fn method_capability(symbol: &mut Symbol, node: Node<'_>, constructor: bool) {
    let header = node.child_by_field_name("signature").unwrap_or(node);
    let mut cursor = header.walk();
    if constructor
        || header
            .children(&mut cursor)
            .any(|child| child.kind() == "static")
    {
        symbol.override_capability = Some(rgctl_plugin_api::OverrideCapability::NONE);
    }
}

/// Type proof is keyed by the source identifier of the winning lexical binding,
/// never by a bare name or a scan of all symbols at each member call.
#[derive(Default)]
pub(crate) struct CascadeTypes {
    bindings: std::collections::HashMap<(usize, usize), Box<str>>,
}
impl CascadeTypes {
    pub(crate) fn observe(&mut self, node: Node<'_>, source: &[u8]) {
        if !matches!(
            node.kind(),
            "formal_parameter" | "initialized_variable_definition"
        ) {
            return;
        }
        let Some(name) = node.child_by_field_name("name") else {
            return;
        };
        let Some(ty) = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() == "type")
        else {
            return;
        };
        let Some(mut nominal) = nominal_type(ty, source) else {
            return;
        };
        // Check generic shadowing once at the binding declaration, not by an
        // ancestor walk at every use. A type parameter is not a global class.
        if !nominal.contains('.') {
            let mut parent = node.parent();
            for _ in 0..2048 {
                let Some(scope) = parent else { break };
                // Inspect declaration headers only. Scanning block/class-body
                // siblings for every binding would multiply work by file size.
                if matches!(
                    scope.kind(),
                    "function_signature"
                        | "class_declaration"
                        | "mixin_declaration"
                        | "enum_declaration"
                        | "extension_declaration"
                        | "extension_type_declaration"
                ) {
                    for parameters in scope
                        .named_children(&mut scope.walk())
                        .filter(|child| child.kind() == "type_parameters")
                    {
                        if let Some(parameter) = parameters
                            .named_children(&mut parameters.walk())
                            .find(|parameter| {
                                parameter
                                    .child_by_field_name("name")
                                    .and_then(|name| name.utf8_text(source).ok())
                                    == Some(nominal.as_str())
                            })
                        {
                            // The statically declared bound is the contract;
                            // its runtime implementations are not call targets.
                            let Some(bound) = parameter
                                .child_by_field_name("bound")
                                .and_then(|bound| nominal_type(bound, source))
                            else {
                                return;
                            };
                            nominal = bound;
                            self.bindings.insert(
                                (name.start_byte(), name.end_byte()),
                                nominal.into_boxed_str(),
                            );
                            return;
                        }
                    }
                }
                parent = scope.parent();
            }
            if parent.is_some() {
                return;
            }
        }
        self.bindings.insert(
            (name.start_byte(), name.end_byte()),
            nominal.into_boxed_str(),
        );
    }

    pub(crate) fn annotate(
        &self,
        call: Node<'_>,
        receiver: Option<Node<'_>>,
        source: &[u8],
        visibility: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        use rgctl_plugin_api::{CallDispatch, DispatchKind, RelationType};
        let receiver = if call.kind() == "cascade_call_expression" {
            receiver
        } else {
            call.child_by_field_name("function")
                .filter(|function| {
                    matches!(
                        function.kind(),
                        "member_expression" | "null_aware_member_expression"
                    )
                })
                .and_then(|function| function.child_by_field_name("object"))
        };
        let Some(receiver) = receiver.filter(|receiver| receiver.kind() == "identifier") else {
            return;
        };
        let Ok(name) = receiver.utf8_text(source) else {
            return;
        };
        let Some(binding) = visibility.binding_at(name, receiver.start_byte()) else {
            return;
        };
        let Some(identifier) = binding.identifier else {
            return;
        };
        let Some(owner) = self.bindings.get(&identifier) else {
            return;
        };
        for relation in relations
            .iter_mut()
            .filter(|relation| relation.relation_type == RelationType::Calls)
        {
            let selector = relation.to.rsplit('.').next().unwrap_or(&relation.to);
            relation.to_qualified_hint = Some(format!("{owner}.{selector}"));
            relation.to_type_hint = Some(owner.to_string());
            relation.to_identity_discriminator = None;
            relation.inferred_callable_owner = false;
            relation.indirect_call = false;
            relation.dispatch = Some(Box::new(CallDispatch {
                kind: DispatchKind::Receiver,
                owner: owner.clone(),
                selector: None,
            }));
        }
    }
}

/// Classify receiver syntax before the generic emitter can select a homonym.
pub(crate) fn call_binding(call: Node<'_>) -> rgctl_plugin_api::CallBinding {
    use rgctl_plugin_api::CallBinding;
    if call.kind() == "cascade_call_expression"
        || call
            .child_by_field_name("function")
            .is_some_and(|function| {
                matches!(
                    function.kind(),
                    "member_expression" | "null_aware_member_expression"
                )
            })
    {
        CallBinding::Receiver
    } else {
        CallBinding::Named
    }
}

/// Explicit source type qualifiers authorize only their full callable family.
pub(crate) fn annotate_qualified_type(
    call: Node<'_>,
    source: &[u8],
    visibility: &BindingVisibility<'_>,
    declared_types: &std::collections::HashSet<&str>,
    relations: &mut [Relation],
) {
    let Some(function) = call.child_by_field_name("function") else {
        return;
    };
    if function.kind() != "member_expression" {
        return;
    }
    let Some(object) = function.child_by_field_name("object") else {
        return;
    };
    if object.kind() != "identifier" {
        return;
    }
    let Ok(owner) = object.utf8_text(source) else {
        return;
    };
    if visibility.contains(owner, object.start_byte()) || !declared_types.contains(owner) {
        return;
    }
    let Some(selector) = function
        .child_by_field_name("property")
        .and_then(|property| property.utf8_text(source).ok())
    else {
        return;
    };
    for relation in relations {
        relation.call_binding = rgctl_plugin_api::CallBinding::Qualified;
        relation.to_qualified_hint = Some(format!("{owner}.{selector}"));
        relation.to_type_hint = Some(owner.to_owned());
        relation.inferred_callable_owner = false;
    }
}

fn nominal_type(ty: Node<'_>, source: &[u8]) -> Option<String> {
    let mut nominal = String::new();
    for child in ty.named_children(&mut ty.walk()) {
        match child.kind() {
            "type_identifier" => {
                if !nominal.is_empty() {
                    nominal.push('.');
                }
                nominal.push_str(child.utf8_text(source).ok()?);
            }
            "function_type" | "record_type" => return None,
            _ => {}
        }
    }
    (!nominal.is_empty() && !matches!(nominal.as_str(), "dynamic" | "void")).then_some(nominal)
}
