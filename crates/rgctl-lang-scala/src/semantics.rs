//! Scala term/type namespaces, source owners, and case-pattern visibility.
use rgctl_plugin_api::{
    BindingVisibility, CallBinding, CallDispatch, CallNamespace, DispatchKind, Error,
    LanguageSemantics, LexicalCallTargets, QualifiedNameOrigin, Relation, RelationType, Result,
    ScopeKind, SinglePassCtx, SymbolType,
};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 8,
    dispatch_policy: rgctl_plugin_api::DispatchPolicy::RightmostMixins,
    ..LanguageSemantics::new("scala", CallNamespace::Values, true, observe_bindings)
};

#[derive(Default)]
struct SiblingTypes {
    namespaces: HashMap<String, u8>,
    reserved: HashSet<String>,
}

/// Each parent's direct type headers are reserved before its children are visited.
/// This is part of the existing bounded walk, not a re-walk of declaration bodies.
#[derive(Default)]
pub(crate) struct SourceNamespaces {
    siblings: HashMap<usize, SiblingTypes>,
    objects: Vec<ObjectOwner>,
    visible_objects: HashMap<String, Vec<usize>>,
    object_scopes: Vec<ObjectScope>,
    pending_scopes: Vec<ObjectScope>,
    local_occurrences: HashMap<(usize, String, String), usize>,
    parameter_types: HashMap<(usize, usize), Option<String>>,
    package_scopes: Vec<(usize, String)>,
    type_bounds: HashMap<String, Vec<Option<String>>>,
    bound_scopes: Vec<(usize, usize, Vec<String>)>,
}
struct ObjectOwner {
    name: String,
    qualified_name: String,
    origin: QualifiedNameOrigin,
}
struct ObjectScope {
    start: usize,
    end: usize,
    bindings: Vec<usize>,
}
impl SourceNamespaces {
    pub(crate) fn package_namespace(&self) -> Option<&str> {
        self.package_scopes
            .last()
            .map(|(_, namespace)| namespace.as_str())
    }

    pub fn observe(&mut self, node: Node<'_>, source: &[u8], ctx: &SinglePassCtx) -> Result<()> {
        while self
            .package_scopes
            .last()
            .is_some_and(|(end, _)| *end <= node.start_byte())
        {
            self.package_scopes.pop();
        }
        if node.kind() == "package_clause" {
            if let Some(name) = node
                .child_by_field_name("name")
                .or_else(|| node.named_child(0))
                .and_then(|name| name.utf8_text(source).ok())
            {
                let namespace = self
                    .package_namespace()
                    .map_or_else(|| name.to_owned(), |prefix| format!("{prefix}.{name}"));
                let braced = node
                    .end_byte()
                    .checked_sub(1)
                    .and_then(|end| source.get(end))
                    == Some(&b'}');
                let end = if braced {
                    node.end_byte()
                } else {
                    node.parent()
                        .map_or(node.end_byte(), |parent| parent.end_byte())
                };
                self.package_scopes.push((end, namespace));
            }
        }
        self.observe_type_bounds(node, source);
        self.observe_parameter(node, source);
        while self
            .object_scopes
            .last()
            .is_some_and(|scope| node.start_byte() < scope.start || node.end_byte() > scope.end)
        {
            if let Some(scope) = self.object_scopes.pop() {
                for binding in scope.bindings {
                    let name = &self.objects[binding].name;
                    if let Some(values) = self.visible_objects.get_mut(name) {
                        values.pop();
                        if values.is_empty() {
                            self.visible_objects.remove(name);
                        }
                    }
                }
            }
        }
        while self
            .pending_scopes
            .last()
            .is_some_and(|scope| node.start_byte() >= scope.start)
        {
            if let Some(scope) = self.pending_scopes.pop() {
                if node.end_byte() <= scope.end {
                    self.activate(scope);
                }
            }
        }
        let mut siblings: Option<SiblingTypes> = None;
        let mut objects = Vec::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            let namespace = match child.kind() {
                "class_definition" | "trait_definition" | "enum_definition" => 1,
                "object_definition" => 2,
                "function_definition"
                | "function_declaration"
                | "type_definition"
                | "val_definition"
                | "var_definition"
                | "val_declaration"
                | "var_declaration"
                | "given_definition" => 0,
                _ => continue,
            };
            let Some(name) = child
                .child_by_field_name("name")
                .or_else(|| {
                    child
                        .child_by_field_name("pattern")
                        .filter(|pattern| pattern.kind() == "identifier")
                })
                .and_then(|name| name.utf8_text(source).ok())
            else {
                continue;
            };
            let siblings = siblings.get_or_insert_with(SiblingTypes::default);
            let semantic_name = unquote(name);
            if namespace != 0 {
                *siblings
                    .namespaces
                    .entry(semantic_name.to_owned())
                    .or_default() |= namespace;
            }
            siblings.reserved.insert(semantic_name.to_owned());
            siblings.reserved.insert(name.to_owned());
            if namespace == 2 {
                objects.push((child, name));
            }
        }
        if let Some(siblings) = siblings {
            self.siblings.insert(node.id(), siblings);
        }
        if !objects.is_empty() {
            let mut bindings = Vec::with_capacity(objects.len());
            for (object, name) in objects {
                let (base, origin) = declaration_name(ctx, name);
                let qualified_name = self.type_name(object, name, base)?;
                bindings.push(self.objects.len());
                self.objects.push(ObjectOwner {
                    name: unquote(name).to_owned(),
                    qualified_name,
                    origin,
                });
            }
            // A case body's declarations cannot shadow names in its guard.
            let start = if node.kind() == "case_clause" {
                node.child_by_field_name("body")
                    .map_or(node.end_byte(), |body| body.start_byte())
            } else {
                node.start_byte()
            };
            let scope = ObjectScope {
                start,
                end: node.end_byte(),
                bindings,
            };
            if start > node.start_byte() {
                self.pending_scopes.push(scope);
            } else {
                self.activate(scope);
            }
        }
        Ok(())
    }

    // Capture type-parameter proof while its declaration is visited. Every
    // binder, including an unbounded one, shadows outer bounds of the same name.
    fn observe_type_bounds(&mut self, node: Node<'_>, source: &[u8]) {
        while self
            .bound_scopes
            .last()
            .is_some_and(|(start, end, _)| node.start_byte() < *start || node.end_byte() > *end)
        {
            if let Some((_, _, names)) = self.bound_scopes.pop() {
                for name in names {
                    if let Some(bounds) = self.type_bounds.get_mut(&name) {
                        bounds.pop();
                        if bounds.is_empty() {
                            self.type_bounds.remove(&name);
                        }
                    }
                }
            }
        }
        if node.kind() == "type_parameters" {
            return;
        }
        let mut header_cursor = node.walk();
        let Some(parameters) = node
            .named_children(&mut header_cursor)
            .find(|child| child.kind() == "type_parameters")
        else {
            return;
        };
        let mut bindings = Vec::new();
        let mut current: Option<(String, Option<String>)> = None;
        let mut cursor = parameters.walk();
        for child in parameters.named_children(&mut cursor) {
            if matches!(
                child.kind(),
                "identifier" | "operator_identifier" | "wildcard"
            ) {
                if let Some(binding) = current.take() {
                    bindings.push(binding);
                }
                current = child
                    .utf8_text(source)
                    .ok()
                    .map(|name| (name.to_owned(), None));
            } else if child.kind() == "upper_bound" {
                if let Some((_, bound)) = current.as_mut() {
                    *bound = child
                        .child_by_field_name("type")
                        .and_then(|type_| nominal_type(type_, source));
                }
            } else if matches!(
                child.kind(),
                "covariant_type_parameter" | "contravariant_type_parameter"
            ) {
                if let Some(binding) = current.take() {
                    bindings.push(binding);
                }
                if let Some(name) = child
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(source).ok())
                {
                    let mut child_cursor = child.walk();
                    let bound = child
                        .children_by_field_name("bound", &mut child_cursor)
                        .find(|bound| bound.kind() == "upper_bound")
                        .and_then(|bound| bound.child_by_field_name("type"))
                        .and_then(|type_| nominal_type(type_, source));
                    bindings.push((name.to_owned(), bound));
                }
            }
        }
        if let Some(binding) = current {
            bindings.push(binding);
        }
        let mut names = Vec::with_capacity(bindings.len());
        for (name, bound) in bindings {
            // A bound may name an outer generic parameter; resolve only proof
            // already visible at this declaration, never another file's binder.
            let bound = bound.and_then(|bound| {
                self.type_bounds
                    .get(&bound)
                    .and_then(|bounds| bounds.last())
                    .cloned()
                    .unwrap_or(Some(bound))
            });
            self.type_bounds
                .entry(name.clone())
                .or_default()
                .push(bound);
            names.push(name);
        }
        if !names.is_empty() {
            self.bound_scopes
                .push((node.start_byte(), node.end_byte(), names));
        }
    }

    fn observe_parameter(&mut self, node: Node<'_>, source: &[u8]) {
        if node.kind() == "val_definition" {
            let Some(pattern) = node
                .child_by_field_name("pattern")
                .filter(|pattern| pattern.kind() == "identifier")
            else {
                return;
            };
            let type_node = node.child_by_field_name("type").or_else(|| {
                node.child_by_field_name("value")
                    .filter(|value| value.kind() == "instance_expression")
                    // An inferred anonymous subclass has its own member
                    // contracts; its parent spelling alone is not the target.
                    .filter(|value| {
                        !value
                            .named_children(&mut value.walk())
                            .any(|child| child.kind() == "template_body")
                    })
                    .and_then(|inst| {
                        inst.child_by_field_name("type")
                            .or_else(|| inst.named_child(0))
                    })
                    .map(|ty| {
                        if ty.kind() == "call_expression" {
                            ty.child_by_field_name("function").unwrap_or(ty)
                        } else {
                            ty
                        }
                    })
            });
            if let Some(type_) = type_node {
                let nominal = nominal_type(type_, source).and_then(|name| {
                    self.type_bounds
                        .get(&name)
                        .and_then(|bounds| bounds.last())
                        .cloned()
                        .unwrap_or(Some(name))
                });
                self.parameter_types
                    .insert((pattern.start_byte(), pattern.end_byte()), nominal);
            }
            return;
        }
        if !matches!(node.kind(), "parameter" | "binding") {
            return;
        }
        let Some(clause) = node
            .parent()
            .filter(|parent| matches!(parent.kind(), "parameters" | "bindings"))
        else {
            return;
        };
        if !clause.parent().is_some_and(|owner| {
            matches!(
                owner.kind(),
                "function_definition"
                    | "function_declaration"
                    | "given_definition"
                    | "lambda_expression"
            )
        }) {
            return;
        }
        let Some(name) = node.child_by_field_name("name") else {
            return;
        };
        let Some(type_) = node.child_by_field_name("type") else {
            return;
        };
        let nominal = nominal_type(type_, source).and_then(|name| {
            self.type_bounds
                .get(&name)
                .and_then(|bounds| bounds.last())
                .cloned()
                .unwrap_or(Some(name))
        });
        self.parameter_types
            .insert((name.start_byte(), name.end_byte()), nominal);
    }

    fn activate(&mut self, scope: ObjectScope) {
        for &binding in &scope.bindings {
            self.visible_objects
                .entry(self.objects[binding].name.clone())
                .or_default()
                .push(binding);
        }
        self.object_scopes.push(scope);
    }

    /// Capture an O(1) term-namespace binding during the existing walk. A stored
    /// symbol handle survives scope exit; calls do not scan scopes or declarations.
    pub fn object_receiver<'tree>(
        &self,
        node: Node<'tree>,
        source: &[u8],
    ) -> Option<(Option<usize>, Node<'tree>)> {
        let (receiver, _) = field_access(node)?;
        if receiver.kind() != "identifier" {
            return None;
        }
        let name = unquote(receiver.utf8_text(source).ok()?);
        Some((
            self.visible_objects
                .get(name)
                .and_then(|values| values.last())
                .copied(),
            receiver,
        ))
    }

    pub fn bind_object_receiver(
        &self,
        binding: (Option<usize>, Node<'_>),
        call: Node<'_>,
        source: &[u8],
        visibility: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        let (owner, receiver) = binding;
        let Some((_, member)) = field_access(call) else {
            return;
        };
        let Ok(receiver_name) = receiver.utf8_text(source) else {
            return;
        };
        if let Some(binding) = visibility.binding_at(receiver_name, receiver.start_byte()) {
            // The winning token, not a same-named parameter elsewhere, proves
            // receiver type provenance. Inner local/case binders stay unknown.
            match binding
                .identifier
                .and_then(|identifier| self.parameter_types.get(&identifier))
            {
                Some(Some(type_)) => {
                    let Ok(member) = member.utf8_text(source) else {
                        return;
                    };
                    for relation in relations
                        .iter_mut()
                        .filter(|relation| relation.relation_type == RelationType::Calls)
                    {
                        relation.call_binding = CallBinding::Receiver;
                        relation.dispatch = Some(Box::new(CallDispatch {
                            kind: DispatchKind::Receiver,
                            owner: type_.clone().into(),
                            selector: None,
                        }));
                        relation.to_type_hint = Some(type_.clone());
                        relation.to_qualified_hint = Some(format!("{type_}.{member}"));
                        relation.to_qualified_hint_origin = QualifiedNameOrigin::Native;
                        relation.to_identity_discriminator = None;
                        relation.inferred_callable_owner = false;
                        relation.indirect_call = false;
                    }
                }
                // A genuine but non-nominal typed parameter retains native
                // evidence; this adapter does not evaluate type expressions.
                Some(None) => {
                    for relation in relations
                        .iter_mut()
                        .filter(|relation| relation.relation_type == RelationType::Calls)
                    {
                        relation.dispatch = None;
                        relation.to_type_hint = None;
                        relation.to_qualified_hint = None;
                        relation.to_identity_discriminator = None;
                        relation.inferred_callable_owner = false;
                    }
                }
                None => {
                    for relation in relations
                        .iter_mut()
                        .filter(|relation| relation.relation_type == RelationType::Calls)
                    {
                        relation.indirect_call = true;
                        relation.dispatch = None;
                        relation.to_type_hint = None;
                        relation.to_qualified_hint = None;
                        relation.to_identity_discriminator = None;
                        relation.inferred_callable_owner = false;
                    }
                }
            }
            return;
        }
        let Ok(member) = member.utf8_text(source) else {
            return;
        };
        let Some(owner) = owner else {
            return;
        };
        let object = &self.objects[owner];
        for relation in relations
            .iter_mut()
            .filter(|relation| relation.relation_type == RelationType::Calls)
        {
            relation.call_binding = CallBinding::Qualified;
            relation.to_qualified_hint = Some(format!("{}.{}", object.qualified_name, member));
            relation.to_qualified_hint_origin = object.origin;
            relation.to_type_hint = Some(object.qualified_name.clone());
            relation.inferred_callable_owner = false;
        }
    }

    /// Same-name/signature locals in separate blocks of one callable are distinct
    /// source declarations. Only that declaration family advances its ordinal;
    /// unrelated blocks/names/overloads leave existing identities untouched.
    pub fn local_identity(
        &mut self,
        ctx: &SinglePassCtx,
        symbol: &mut rgctl_plugin_api::Symbol,
    ) -> Result<()> {
        if symbol.qualified_name_origin != QualifiedNameOrigin::Lexical {
            return Ok(());
        }
        let Some(owner) = ctx
            .scopes
            .current_function()
            .and_then(|function| function.symbol_idx)
        else {
            return Ok(());
        };
        let Some(identity) = symbol.identity_discriminator_str() else {
            return Ok(());
        };
        let count = self
            .local_occurrences
            .entry((owner, symbol.name.clone(), identity.to_owned()))
            .or_default();
        *count = count.checked_add(1).ok_or_else(|| {
            Error::PluginError("Scala local source occurrence overflow".to_owned())
        })?;
        if *count > 1 {
            // The generated facet has its own domain, separate from canonical
            // source type tuples/generic constraints. QN/display names stay intact.
            symbol.identity_discriminator =
                Some(format!("source-scope[{count}]:{identity}").into_boxed_str());
        }
        Ok(())
    }

    /// Standalone objects retain their historical QNs. Only a term/type collision
    /// generates an object-owner component; explicit source names reserve that spelling.
    pub fn type_name(&self, node: Node<'_>, name: &str, base: String) -> Result<String> {
        if node.kind() != "object_definition" {
            return Ok(base);
        }
        let Some(siblings) = node
            .parent()
            .and_then(|parent| self.siblings.get(&parent.id()))
        else {
            return Ok(base);
        };
        let semantic_name = name
            .strip_prefix('`')
            .and_then(|s| s.strip_suffix('`'))
            .unwrap_or(name);
        if siblings.namespaces.get(semantic_name) != Some(&3) {
            return Ok(base);
        }
        let mut ordinal = 1_usize;
        loop {
            let suffix = if ordinal == 1 {
                "$".to_owned()
            } else {
                format!("$object{ordinal}")
            };
            if !siblings.reserved.contains(&format!("{name}{suffix}")) {
                return Ok(format!("{base}{suffix}"));
            }
            ordinal = ordinal.checked_add(1).ok_or_else(|| {
                Error::PluginError("Scala companion identity overflow".to_owned())
            })?;
        }
    }
}

fn nominal_type(mut node: Node<'_>, source: &[u8]) -> Option<String> {
    if node.kind() == "generic_type" {
        node = node.child_by_field_name("type")?;
    }
    matches!(node.kind(), "type_identifier" | "stable_type_identifier")
        .then(|| node.utf8_text(source).ok().map(str::to_owned))
        .flatten()
}

pub(crate) fn call_binding(node: Node<'_>) -> CallBinding {
    if field_access(node).is_some() {
        CallBinding::Receiver
    } else {
        CallBinding::Named
    }
}

fn unquote(name: &str) -> &str {
    name.strip_prefix('`')
        .and_then(|name| name.strip_suffix('`'))
        .unwrap_or(name)
}

fn field_access(node: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    let mut field = node;
    for _ in 0..2048 {
        if !matches!(field.kind(), "call_expression" | "generic_function") {
            break;
        }
        field = field.child_by_field_name("function")?;
    }
    if field.kind() != "field_expression" {
        return None;
    }
    Some((
        field.child_by_field_name("value")?,
        field.child_by_field_name("field")?,
    ))
}

pub(crate) fn type_kind(kind: &str) -> Option<(SymbolType, &'static str, ScopeKind)> {
    Some(match kind {
        "class_definition" => (SymbolType::Class, "class", ScopeKind::Class),
        "object_definition" => (SymbolType::Class, "object", ScopeKind::Class),
        "package_object" => (SymbolType::Class, "package_object", ScopeKind::Class),
        "trait_definition" => (SymbolType::Interface, "trait", ScopeKind::Interface),
        "enum_definition" => (SymbolType::Enum, "enum", ScopeKind::Enum),
        "extension_definition" => (SymbolType::Class, "extension", ScopeKind::Class),
        _ => return None,
    })
}

/// Parameter types come from declaration syntax, never an expression body's
/// trailing call parentheses. Curried/using clauses are read independently;
/// generic type-parameter clauses are not value parameters.
pub(crate) fn parameters(node: Node<'_>, source: &[u8]) -> Vec<rgctl_plugin_api::Parameter> {
    let mut parameters = Vec::new();
    let mut clause_cursor = node.walk();
    for clause in node.children_by_field_name("parameters", &mut clause_cursor) {
        if !matches!(clause.kind(), "parameters" | "bindings") {
            continue;
        }
        let mut cursor = clause.walk();
        for parameter in clause.named_children(&mut cursor) {
            if !matches!(parameter.kind(), "parameter" | "binding") {
                continue;
            }
            let Some(name) = parameter
                .child_by_field_name("name")
                .and_then(|name| name.utf8_text(source).ok())
            else {
                continue;
            };
            parameters.push(rgctl_plugin_api::Parameter {
                name: name.to_owned(),
                param_type: parameter
                    .child_by_field_name("type")
                    .and_then(|type_| type_.utf8_text(source).ok())
                    .map(str::to_owned),
                default_value: parameter
                    .child_by_field_name("default_value")
                    .and_then(|value| value.utf8_text(source).ok())
                    .map(str::to_owned),
            });
        }
    }
    parameters
}

/// Local declarations use the nearest callable, not an outer type. The callable's
/// canonical overload facet is part of its children's owner, without changing that
/// callable's own QN or any standalone type/method UUID.
pub(crate) fn declaration_name(ctx: &SinglePassCtx, name: &str) -> (String, QualifiedNameOrigin) {
    let function = ctx.scopes.current_function();
    let type_ = ctx.scopes.current_type();
    if let Some(function) =
        function.filter(|function| type_.is_none_or(|type_| function.depth > type_.depth))
    {
        let mut owner = function.qualified_prefix.clone();
        if let Some(identity) = function
            .symbol_idx
            .and_then(|index| ctx.symbols.get(index))
            .and_then(|symbol| symbol.identity_discriminator_str())
            .filter(|value| !value.is_empty())
        {
            owner.push_str("::@overload[");
            encode_identity(identity, &mut owner);
            owner.push(']');
        }
        return (format!("{owner}.{name}"), QualifiedNameOrigin::Lexical);
    }
    (
        type_.map_or_else(
            || name.to_owned(),
            |type_| format!("{}.{}", type_.qualified_prefix, name),
        ),
        QualifiedNameOrigin::Native,
    )
}

/// Source containment uses the same nearest declaration owner as naming. Emit
/// after callable identity finalization so overloaded/local endpoints stay exact.
/// Block and guard frames do not introduce source declarations of their own.
pub(crate) fn callable_owner_relation(ctx: &SinglePassCtx) -> Option<Relation> {
    let child = ctx.symbols.last()?;
    let function = ctx.scopes.current_function();
    let type_ = ctx.scopes.current_type();
    let owner = match (function, type_) {
        (Some(function), Some(type_)) if function.depth > type_.depth => function,
        (_, Some(type_)) => type_,
        (Some(function), None) => function,
        (None, None) => return None,
    };
    let owner = ctx.symbols.get(owner.symbol_idx?)?;
    let owner_callable = matches!(owner.symbol_type, SymbolType::Function | SymbolType::Method);
    Some(Relation {
        from: owner.qualified_name.as_ref()?.clone(),
        to: child.qualified_name.as_ref()?.clone(),
        relation_type: RelationType::Defines,
        location: child.location.clone(),
        language: Some(std::borrow::Cow::Borrowed("scala")),
        from_identity_discriminator: owner_callable
            .then(|| owner.identity_discriminator.clone())
            .flatten(),
        to_identity_discriminator: child.identity_discriminator.clone(),
        to_qualified_hint: child.qualified_name.clone(),
        to_qualified_hint_origin: child.qualified_name_origin,
        ..Default::default()
    })
}

fn encode_identity(value: &str, output: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
            output.push(byte as char);
        } else {
            output.push('%');
            output.push(HEX[(byte >> 4) as usize] as char);
            output.push(HEX[(byte & 15) as usize] as char);
        }
    }
}

fn observe_bindings<'tree, 'source>(
    node: Node<'tree>,
    source: &'source [u8],
    targets: &mut LexicalCallTargets<'source>,
) {
    if node.kind() != "case_clause" {
        return;
    }
    let Some(pattern) = node.child_by_field_name("pattern") else {
        return;
    };
    // Pattern variables are visible in the guard and body, not in the scrutinee,
    // sibling clauses, or statements after the match.
    // https://scala-lang.org/files/archive/spec/2.13/08-pattern-matching.html
    let start = pattern.end_byte();
    let end = node.end_byte();
    let mut stack = vec![(pattern, 0_usize)];
    let mut warned = false;
    while let Some((pattern, depth)) = stack.pop() {
        if depth > 2048 {
            if !warned {
                tracing::warn!("Scala pattern binding depth exceeded 2048");
                warned = true;
            }
            continue;
        }
        match pattern.kind() {
            "identifier" => {
                let name = pattern.utf8_text(source).unwrap_or("");
                // Uppercase/backquoted names are stable identifier patterns.
                if name != "_"
                    && name
                        .chars()
                        .next()
                        .is_some_and(|ch| ch.is_lowercase() || ch == '_')
                {
                    targets.bind_value_in_range(pattern, pattern, source, start, end);
                }
            }
            "typed_pattern" | "repeat_pattern" => {
                if let Some(child) = pattern.child_by_field_name("pattern") {
                    stack.push((child, depth + 1));
                }
            }
            "capture_pattern" => {
                if let Some(name) = pattern.child_by_field_name("name") {
                    stack.push((name, depth + 1));
                }
                if let Some(child) = pattern.child_by_field_name("pattern") {
                    stack.push((child, depth + 1));
                }
            }
            "infix_pattern" => {
                for field in ["left", "right"] {
                    if let Some(child) = pattern.child_by_field_name(field) {
                        stack.push((child, depth + 1));
                    }
                }
            }
            "case_class_pattern" => {
                let mut cursor = pattern.walk();
                for child in pattern.children_by_field_name("pattern", &mut cursor) {
                    if child.is_named() {
                        stack.push((child, depth + 1));
                    }
                }
            }
            "tuple_pattern" | "named_tuple_pattern" => {
                let mut cursor = pattern.walk();
                for child in pattern.named_children(&mut cursor) {
                    stack.push((child, depth + 1));
                }
            }
            "named_pattern" => {
                // The first identifier is a named tuple/extractor field label.
                if let Some(child) =
                    pattern.named_child(pattern.named_child_count().saturating_sub(1))
                {
                    stack.push((child, depth + 1));
                }
            }
            // Types, extractor names, literals, qualified/backquoted constants,
            // and legal alternatives do not introduce variable identifiers.
            _ => {}
        }
    }
}

// Import visibility is established once at the declaration during extraction;
// call resolution uses the resulting per-file interval index, never AST parents.
fn binding_scope(node: tree_sitter::Node<'_>) -> Option<(u32, u32)> {
    let mut parent = node.parent();
    while let Some(scope) = parent {
        if matches!(
            scope.kind(),
            "source_file"
                | "program"
                | "compilation_unit"
                | "translation_unit"
                | "namespace_definition"
                | "namespace_declaration"
                | "file_scoped_namespace_declaration"
                | "declaration_list"
                | "field_declaration_list"
                | "template_body"
                | "class_body"
                | "block"
                | "compound_statement"
                | "do_block"
        ) {
            return Some((
                u32::try_from(node.end_byte()).ok()?,
                u32::try_from(scope.end_byte()).ok()?,
            ));
        }
        parent = scope.parent();
    }
    None
}

pub(crate) fn import_binding(
    node: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<Box<rgctl_plugin_api::ImportBinding>> {
    let text = node
        .utf8_text(source)
        .ok()?
        .trim()
        .strip_prefix("import ")?
        .trim()
        .trim_end_matches(';')
        .trim();
    let (target, local, original) = if let Some((prefix, selector)) = text.split_once(".{") {
        let selector = selector.strip_suffix('}')?.trim();
        if selector.contains(',') {
            return None;
        }
        let (original, local) = selector
            .split_once("=>")
            .or_else(|| selector.split_once(" as "))
            .unwrap_or((selector, selector));
        let (original, local) = (original.trim(), local.trim());
        (
            format!("{prefix}.{original}"),
            local.to_owned(),
            original.to_owned(),
        )
    } else {
        let (target, alias) = text.split_once(" as ").unwrap_or((text, ""));
        let original = target.rsplit('.').next()?.trim();
        (
            target.trim().to_owned(),
            if alias.is_empty() {
                original.to_owned()
            } else {
                alias.trim().to_owned()
            },
            original.to_owned(),
        )
    };
    if local.is_empty()
        || matches!(local.as_str(), "_" | "*")
        || matches!(original.as_str(), "_" | "*")
    {
        return None;
    }
    Some(Box::new(rgctl_plugin_api::ImportBinding {
        local: local.into(),
        module: target.rsplit_once('.').map(|(module, _)| module.into()),
        target: target.into(),
        imported: Some(original.into()),
        scope: binding_scope(node),
        ..Default::default()
    }))
}

/// Preserve the actual source callee before generic receiver inference can replace
/// it. Both the import and lexical value lookups are indexed once per file.
pub(crate) fn import_call(
    index: &rgctl_plugin_api::ImportCallIndex<'_>,
    visibility: &rgctl_plugin_api::BindingVisibility,
    node: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<rgctl_plugin_api::ImportCall> {
    let callee = if node.kind() == "field_expression" {
        node
    } else {
        node.child_by_field_name("function")
            .or_else(|| node.named_child(0))?
    };
    let text = callee.utf8_text(source).ok()?.trim();
    let text = text.trim_start_matches(".");
    let (local, member) = text
        .split_once(".")
        .map_or((text, None), |(local, member)| {
            (local.trim(), Some(member.trim()))
        });
    let at = u32::try_from(node.start_byte()).ok()?;
    if visibility.binding_at(local, node.start_byte()).is_some() {
        return None;
    }
    index.select(local, member, at)
}

/// Stable source declaration owner for binding identity; visibility coordinates
/// are deliberately excluded. Canonical overload facets distinguish callables.
pub(crate) fn import_scope_owner(ctx: &rgctl_plugin_api::SinglePassCtx) -> Option<Box<str>> {
    let frame = [
        ctx.scopes.current_function(),
        ctx.scopes.current_type(),
        ctx.scopes.current_module(),
    ]
    .into_iter()
    .flatten()
    .max_by_key(|frame| frame.depth)?;
    if frame.qualified_prefix.is_empty() {
        return None;
    }
    let mut owner = frame.qualified_prefix.clone();
    if let Some(symbol) = frame.symbol_idx.and_then(|index| ctx.symbols.get(index)) {
        if let Some(namespace) = symbol.resolution_namespace.as_deref() {
            if !owner
                .strip_prefix(namespace)
                .is_some_and(|suffix| suffix.starts_with('.'))
            {
                owner = format!("{namespace}.{owner}");
            }
        }
        if let Some(identity) = symbol
            .identity_discriminator_str()
            .filter(|identity| !identity.is_empty())
        {
            owner.push('\u{1f}');
            owner.push_str(identity);
        }
    }
    Some(owner.into_boxed_str())
}
