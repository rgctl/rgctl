//! JavaScript binding patterns and private function-expression names.
use rgctl_plugin_api::{
    CallFileIndex, CallNamespace, LanguageSemantics, LexicalCallTargets, QualifiedNameOrigin,
    Symbol, SymbolType,
};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 5,
    ..LanguageSemantics::new("javascript", CallNamespace::Values, true, observe)
};

fn observe<'s>(node: Node<'_>, source: &'s [u8], bindings: &mut LexicalCallTargets<'s>) {
    if node.kind() == "class_declaration" {
        if let (Some(name), Some((start, end))) = (
            node.child_by_field_name("name"),
            bindings.current_scope_range(),
        ) {
            bindings.bind_value_in_range(name, node, source, start, end);
        }
        return;
    }
    if node.kind() == "catch_clause" {
        if let Some(parameter) = node.child_by_field_name("parameter") {
            bind_pattern(parameter, node, source, bindings);
        }
        return;
    }
    if !matches!(
        node.kind(),
        "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
    ) || node.child_by_field_name("body").is_none()
    {
        return;
    }
    if matches!(node.kind(), "function_expression" | "generator_function") {
        if let Some(name) = node.child_by_field_name("name") {
            // This spelling is private to the expression, even when the graph
            // displays the outer assignment name for the same declaration.
            bindings.bind_callable_in_range(name, node, source, node.start_byte(), node.end_byte());
        }
    }
    if let Some(parameters) = node
        .child_by_field_name("parameters")
        .or_else(|| node.child_by_field_name("parameter"))
    {
        bind_pattern(parameters, node, source, bindings);
    }
}

/// Immutable constructor bindings retain their own lexical declaration identity.
/// A caller-level Instantiates relation alone does not prove any receiver type.
pub(crate) struct ReceiverTargets {
    classes: std::collections::HashMap<usize, String>,
    instances: std::collections::HashMap<(usize, usize), (String, usize)>,
    self_calls: std::collections::HashMap<usize, usize>,
    field_slots: std::collections::HashMap<String, std::collections::HashSet<String>>,
    prototype_self_calls: std::collections::HashMap<usize, String>,
    prototype_methods:
        std::collections::HashMap<(String, String), Option<(String, QualifiedNameOrigin)>>,
}

impl ReceiverTargets {
    pub(crate) fn new(
        root: Node<'_>,
        source: &[u8],
        symbols: &[Symbol],
        values: &rgctl_plugin_api::BindingVisibility<'_>,
    ) -> Self {
        let classes = symbols
            .iter()
            .filter(|symbol| symbol.symbol_type == SymbolType::Class)
            .filter_map(|symbol| {
                Some((
                    symbol.start_byte? as usize,
                    symbol
                        .qualified_name
                        .as_deref()
                        .unwrap_or(&symbol.name)
                        .to_owned(),
                ))
            })
            .collect::<std::collections::HashMap<_, _>>();
        // Instance fields and constructor this-assignments mask prototype
        // methods even when a same-named method declaration remains in source.
        let mut field_slots: std::collections::HashMap<_, std::collections::HashSet<_>> = symbols
            .iter()
            .filter(|symbol| symbol.symbol_type == SymbolType::Class && !symbol.fields.is_empty())
            .map(|symbol| {
                (
                    symbol
                        .qualified_name
                        .as_deref()
                        .unwrap_or(&symbol.name)
                        .to_owned(),
                    symbol
                        .fields
                        .iter()
                        .map(|field| field.name.clone())
                        .collect(),
                )
            })
            .collect();
        let mut instances = std::collections::HashMap::new();
        let mut self_calls = std::collections::HashMap::new();
        let mut prototype_self_calls = std::collections::HashMap::new();
        let mut prototype_methods: std::collections::HashMap<
            (String, String),
            Option<(String, QualifiedNameOrigin)>,
        > = std::collections::HashMap::new();
        let fn_symbols_by_start: std::collections::HashMap<usize, (&str, QualifiedNameOrigin)> =
            symbols
                .iter()
                .filter(|s| matches!(s.symbol_type, SymbolType::Function | SymbolType::Method))
                .filter_map(|s| {
                    Some((
                        s.start_byte? as usize,
                        (
                            s.qualified_name.as_deref().unwrap_or(s.name.as_str()),
                            s.qualified_name_origin,
                        ),
                    ))
                })
                .collect();
        let mut replacing_constructors = std::collections::HashSet::new();
        let mut method_slots = std::collections::HashSet::new();
        let mut declared_fields = std::collections::HashSet::new();
        let mut assignments = std::collections::HashMap::new();
        let mut mutated_instances = std::collections::HashSet::new();
        let mut pending = vec![(root, 0usize, None, None, None::<&str>)];
        while let Some((node, depth, inherited_owner, inherited_constructor, inherited_fn)) =
            pending.pop()
        {
            if depth > 2048 {
                continue;
            }
            // A const binding fixes the object identity, not its properties.
            // Any explicit slot mutation invalidates this conservative proof,
            // including computed slots whose selector cannot be determined.
            if let Some(object) = Self::mutated_object(node, source)
                && let Some(binding) = object
                    .utf8_text(source)
                    .ok()
                    .and_then(|name| values.binding_at(name, node.start_byte()))
                && let Some(identifier) = binding.identifier
            {
                mutated_instances.insert(identifier);
            }
            // Arrows inherit their lexical this. Ordinary functions and object
            // methods establish another receiver and cannot inherit class proof.
            let self_owner = match node.kind() {
                "function_declaration"
                | "function_expression"
                | "generator_function"
                | "generator_function_declaration" => None,
                "method_definition" => node
                    .parent()
                    .filter(|body| body.kind() == "class_body")
                    .and_then(|body| body.parent())
                    .map(|class| class.start_byte())
                    .filter(|owner| classes.contains_key(owner)),
                _ => inherited_owner,
            };
            if node.kind() == "method_definition"
                && let Some(owner) = self_owner
                && let Some(name) = node
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(source).ok())
            {
                method_slots.insert((owner, name.to_owned()));
            }
            if matches!(node.kind(), "field_definition" | "public_field_definition")
                && let Some(owner) = node
                    .parent()
                    .filter(|body| body.kind() == "class_body")
                    .and_then(|body| body.parent())
                    .map(|class| class.start_byte())
                && let Some(name) = node
                    .child_by_field_name("property")
                    .and_then(|name| name.utf8_text(source).ok())
            {
                declared_fields.insert((owner, name.to_owned()));
            }
            if node.kind() == "assignment_expression"
                && let Some(owner) = self_owner
                && let Some(property) = node
                    .child_by_field_name("left")
                    .and_then(|left| Self::this_property(left, source))
            {
                let proven_bind = Self::same_method_bind(node, source, property);
                assignments
                    .entry((owner, property.to_owned()))
                    .and_modify(|all_proven| *all_proven &= proven_bind)
                    .or_insert(proven_bind);
            }
            let constructor_owner = match node.kind() {
                "function_declaration"
                | "function_expression"
                | "generator_function"
                | "generator_function_declaration"
                | "arrow_function" => None,
                "method_definition" => self_owner.filter(|_| {
                    node.child_by_field_name("name")
                        .and_then(|name| name.utf8_text(source).ok())
                        == Some("constructor")
                }),
                _ => inherited_constructor,
            };
            // A constructor may replace the newly allocated instance with an
            // object. Only definitely primitive or empty returns preserve proof.
            if node.kind() == "return_statement"
                && let Some(owner) = constructor_owner
                && node.named_child(0).is_some_and(|value| {
                    !(matches!(
                        value.kind(),
                        "number" | "string" | "true" | "false" | "null" | "this"
                    ) || (value.utf8_text(source).ok() == Some("undefined")
                        && !values.contains("undefined", value.start_byte())))
                })
            {
                replacing_constructors.insert(owner);
            }
            let fn_owner = match node.kind() {
                "function_declaration"
                | "function_expression"
                | "generator_function"
                | "generator_function_declaration" => node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok()),
                "method_definition" => None,
                _ => inherited_fn,
            };
            if node.kind() == "assignment_expression"
                && let Some(left) = node.child_by_field_name("left")
                && let Some(right) = node.child_by_field_name("right")
                && matches!(
                    right.kind(),
                    "function_expression" | "generator_function" | "arrow_function"
                )
                && left.kind() == "member_expression"
                && let Some(proto) = left.child_by_field_name("object")
                && proto.kind() == "member_expression"
                && proto
                    .child_by_field_name("property")
                    .and_then(|p| p.utf8_text(source).ok())
                    == Some("prototype")
                && let Some(ctor) = proto
                    .child_by_field_name("object")
                    .filter(|o| o.kind() == "identifier")
                    .and_then(|o| o.utf8_text(source).ok())
                && let Some(prop) = left
                    .child_by_field_name("property")
                    .and_then(|p| p.utf8_text(source).ok())
                && let Some(&(qn, origin)) = fn_symbols_by_start
                    .get(&right.start_byte())
                    .or_else(|| fn_symbols_by_start.get(&node.start_byte()))
            {
                let key = (ctor.to_owned(), prop.to_owned());
                let val = (qn.to_owned(), origin);
                prototype_methods
                    .entry(key)
                    .and_modify(|slot| {
                        if slot.as_ref() != Some(&val) {
                            *slot = None;
                        }
                    })
                    .or_insert(Some(val));
            }
            if node.kind() == "call_expression"
                && node
                    .child_by_field_name("function")
                    .filter(|member| member.kind() == "member_expression")
                    .and_then(|member| member.child_by_field_name("object"))
                    .is_some_and(|object| object.kind() == "this")
            {
                if let Some(owner) = self_owner {
                    self_calls.insert(node.start_byte(), owner);
                } else if let Some(ctor) = fn_owner {
                    prototype_self_calls.insert(node.start_byte(), ctor.to_owned());
                }
            }
            if node.kind() == "variable_declarator" {
                if let Some((identifier, owner)) =
                    Self::constructor_binding(node, source, values, &classes)
                {
                    instances.insert(identifier, (owner, node.end_byte()));
                }
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                pending.push((child, depth + 1, self_owner, constructor_owner, fn_owner));
            }
        }
        let replacing_owners: std::collections::HashSet<_> = replacing_constructors
            .iter()
            .filter_map(|owner| classes.get(owner).map(String::as_str))
            .collect();
        instances.retain(|identifier, (owner, _)| {
            !replacing_owners.contains(owner.as_str()) && !mutated_instances.contains(identifier)
        });
        for ((owner, property), all_proven) in assignments {
            let Some(owner_name) = classes.get(&owner) else {
                continue;
            };
            let proven_method = all_proven
                && method_slots.contains(&(owner, property.clone()))
                && !declared_fields.contains(&(owner, property.clone()));
            let slots = field_slots.entry(owner_name.clone()).or_default();
            if proven_method {
                slots.remove(&property);
            } else {
                slots.insert(property);
            }
        }
        Self {
            classes,
            instances,
            self_calls,
            field_slots,
            prototype_self_calls,
            prototype_methods,
        }
    }

    fn mutated_object<'tree>(node: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
        let target = match node.kind() {
            "assignment_expression" | "augmented_assignment_expression" => {
                node.child_by_field_name("left")?
            }
            "update_expression" => node.child_by_field_name("argument")?,
            "unary_expression"
                if node
                    .child_by_field_name("operator")
                    .and_then(|operator| operator.utf8_text(source).ok())
                    == Some("delete") =>
            {
                node.child_by_field_name("argument")?
            }
            _ => return None,
        };
        let target = Self::unparenthesized(target)?;
        if !matches!(target.kind(), "member_expression" | "subscript_expression") {
            return None;
        }
        let object = Self::unparenthesized(target.child_by_field_name("object")?)?;
        (object.kind() == "identifier").then_some(object)
    }

    fn unparenthesized(mut node: Node<'_>) -> Option<Node<'_>> {
        for _ in 0..64 {
            if node.kind() != "parenthesized_expression" {
                return Some(node);
            }
            node = node.named_child(0)?;
        }
        None
    }

    fn this_property<'s>(member: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
        if member.kind() != "member_expression"
            || member.child_by_field_name("object")?.kind() != "this"
        {
            return None;
        }
        member
            .child_by_field_name("property")?
            .utf8_text(source)
            .ok()
    }

    fn same_method_bind(assignment: Node<'_>, source: &[u8], property: &str) -> bool {
        let Some(call) = assignment.child_by_field_name("right") else {
            return false;
        };
        if call.kind() != "call_expression" {
            return false;
        }
        let Some(bind) = call.child_by_field_name("function") else {
            return false;
        };
        if bind.kind() != "member_expression"
            || bind
                .child_by_field_name("property")
                .and_then(|name| name.utf8_text(source).ok())
                != Some("bind")
            || bind
                .child_by_field_name("object")
                .and_then(|member| Self::this_property(member, source))
                != Some(property)
        {
            return false;
        }
        call.child_by_field_name("arguments")
            .is_some_and(|arguments| {
                arguments.named_child_count() == 1
                    && arguments
                        .named_child(0)
                        .is_some_and(|argument| argument.kind() == "this")
            })
    }

    fn constructor_binding(
        node: Node<'_>,
        source: &[u8],
        values: &rgctl_plugin_api::BindingVisibility<'_>,
        classes: &std::collections::HashMap<usize, String>,
    ) -> Option<((usize, usize), String)> {
        // Mutable assignments require flow evidence beyond this conservative index.
        let declaration = node.parent()?;
        if declaration
            .child_by_field_name("kind")?
            .utf8_text(source)
            .ok()?
            != "const"
        {
            return None;
        }
        let identifier = node.child_by_field_name("name")?;
        let value = node.child_by_field_name("value")?;
        if identifier.kind() != "identifier" || value.kind() != "new_expression" {
            return None;
        }
        let constructor = value.child_by_field_name("constructor")?;
        if constructor.kind() != "identifier" {
            return None;
        }
        let binding = values.binding_at(constructor.utf8_text(source).ok()?, value.start_byte())?;
        let owner = classes.get(&binding.declaration.0)?.clone();
        Some(((identifier.start_byte(), identifier.end_byte()), owner))
    }

    pub(crate) fn annotate(
        &self,
        call: Node<'_>,
        source: &[u8],
        values: &rgctl_plugin_api::BindingVisibility<'_>,
        relations: &mut [rgctl_plugin_api::Relation],
    ) {
        let Some(member) = call.child_by_field_name("function") else {
            return;
        };
        if member.kind() != "member_expression" {
            return;
        }
        let Some(object) = member.child_by_field_name("object") else {
            return;
        };
        let owner = if object.kind() == "identifier" {
            object
                .utf8_text(source)
                .ok()
                .and_then(|name| values.binding_at(name, call.start_byte()))
                .and_then(|binding| self.instances.get(&binding.identifier?))
                .filter(|(_, initialized)| *initialized <= call.start_byte())
                .map(|(owner, _)| owner.as_str())
        } else if object.kind() == "this" {
            self.self_calls
                .get(&call.start_byte())
                .and_then(|owner| self.classes.get(owner))
                .map(String::as_str)
        } else {
            None
        };
        let Some(owner) = owner else {
            if object.kind() == "this"
                && let Some(ctor) = self.prototype_self_calls.get(&call.start_byte())
                && let Some(property) = member
                    .child_by_field_name("property")
                    .and_then(|p| p.utf8_text(source).ok())
                && let Some(Some((target_qn, origin))) = self
                    .prototype_methods
                    .get(&(ctor.clone(), property.to_owned()))
            {
                for relation in relations {
                    if relation.relation_type == rgctl_plugin_api::RelationType::Calls
                        && relation.call_binding == rgctl_plugin_api::CallBinding::Receiver
                    {
                        relation.call_binding = rgctl_plugin_api::CallBinding::Qualified;
                        relation.to_qualified_hint = Some(target_qn.clone());
                        relation.to_qualified_hint_origin = *origin;
                    }
                }
            }
            return;
        };
        let Some(property) = member
            .child_by_field_name("property")
            .and_then(|property| property.utf8_text(source).ok())
        else {
            return;
        };
        if self
            .field_slots
            .get(owner)
            .is_some_and(|slots| slots.contains(property))
        {
            return;
        }
        for relation in relations {
            if relation.relation_type == rgctl_plugin_api::RelationType::Calls
                && relation.call_binding == rgctl_plugin_api::CallBinding::Receiver
            {
                relation.dispatch = Some(Box::new(rgctl_plugin_api::CallDispatch {
                    kind: if object.kind() == "this" {
                        rgctl_plugin_api::DispatchKind::SelfReceiver
                    } else {
                        rgctl_plugin_api::DispatchKind::Receiver
                    },
                    owner: owner.into(),
                    selector: None,
                }));
            }
        }
    }
}

/// Visit binding positions only: property keys, default expressions, computed
/// accesses, and callback type syntax do not introduce values into this scope.
fn bind_pattern<'s>(
    pattern: Node<'_>,
    scope: Node<'_>,
    source: &'s [u8],
    bindings: &mut LexicalCallTargets<'s>,
) {
    let mut pending = vec![(pattern, 0usize)];
    while let Some((node, depth)) = pending.pop() {
        if depth > 2048 {
            continue;
        }
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                bindings.bind_value_in_range(
                    node,
                    node,
                    source,
                    scope.start_byte(),
                    scope.end_byte(),
                );
            }
            "pair_pattern" => {
                if let Some(value) = node.child_by_field_name("value") {
                    pending.push((value, depth + 1));
                }
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                if let Some(left) = node.child_by_field_name("left") {
                    pending.push((left, depth + 1));
                }
            }
            "rest_pattern" => {
                if let Some(argument) = node.named_child(0) {
                    pending.push((argument, depth + 1));
                }
            }
            "formal_parameters" | "object_pattern" | "array_pattern" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    pending.push((child, depth + 1));
                }
            }
            _ => {}
        }
    }
}

/// Per-file dispatch evidence, built once rather than scanning symbols per call.
pub(crate) struct CallTargets<'a> {
    pub(crate) file_index: CallFileIndex<'a>,
    class_owners: std::collections::HashSet<&'a str>,
}

impl<'a> CallTargets<'a> {
    pub(crate) fn new(file: &'a std::path::Path, symbols: &'a [Symbol]) -> Self {
        let mut class_owners = std::collections::HashSet::new();
        for symbol in symbols {
            if symbol.symbol_type == SymbolType::Class {
                class_owners.insert(symbol.name.as_str());
                if let Some(name) = symbol.qualified_name.as_deref() {
                    class_owners.insert(name);
                }
            }
        }
        Self {
            file_index: CallFileIndex::new(file, symbols),
            class_owners,
        }
    }

    /// `#` belongs to the private property name, not an owner separator.
    /// Only a caller with a known lexical class owner supplies this hint.
    pub(crate) fn private_this_target(
        &self,
        call: Node<'_>,
        source: &[u8],
        caller: &Symbol,
    ) -> Option<String> {
        if caller.qualified_name_origin != QualifiedNameOrigin::Native {
            return None;
        }
        let member = call.child_by_field_name("function")?;
        if member.kind() != "member_expression"
            || member.child_by_field_name("object")?.kind() != "this"
        {
            return None;
        }
        let property = member.child_by_field_name("property")?;
        if property.kind() != "private_property_identifier" {
            return None;
        }
        let name = property.utf8_text(source).ok()?;
        let (owner, _) = caller.qualified_name.as_deref()?.rsplit_once('.')?;
        self.class_owners
            .contains(owner)
            .then(|| format!("{owner}.{name}"))
    }
}

/// Preserve source alias provenance before graph resolution. Lexical local
/// bindings win over imports, including known local callable declarations.
pub(crate) fn annotate_import_call(
    call: Node<'_>,
    source: &[u8],
    index: &rgctl_plugin_api::ImportCallIndex<'_>,
    values: &rgctl_plugin_api::BindingVisibility<'_>,
    relations: &mut [rgctl_plugin_api::Relation],
) {
    let constructing = call.kind() == "new_expression";
    let Some(function) = call.child_by_field_name(if constructing {
        "constructor"
    } else {
        "function"
    }) else {
        return;
    };
    let (local, member) = match function.kind() {
        "identifier" => {
            let Ok(local) = function.utf8_text(source) else {
                return;
            };
            (local, None)
        }
        "member_expression" => {
            let Some(object) = function.child_by_field_name("object") else {
                return;
            };
            if object.kind() != "identifier" {
                return;
            }
            let Some(property) = function.child_by_field_name("property") else {
                return;
            };
            if property.kind() != "property_identifier" {
                return;
            }
            let (Ok(local), Ok(member)) = (object.utf8_text(source), property.utf8_text(source))
            else {
                return;
            };
            (local, Some(member))
        }
        _ => return,
    };
    if values.binding_at(local, call.start_byte()).is_some() {
        if constructing {
            for relation in relations {
                if relation.relation_type == rgctl_plugin_api::RelationType::Instantiates {
                    relation.indirect_call = true;
                    relation.call_binding = rgctl_plugin_api::CallBinding::Unresolved;
                    relation.import_call = None;
                }
            }
        }
        return;
    }
    let selected = index.select(local, member, call.start_byte() as u32);
    for relation in relations {
        if relation.relation_type
            == if constructing {
                rgctl_plugin_api::RelationType::Instantiates
            } else {
                rgctl_plugin_api::RelationType::Calls
            }
        {
            relation.import_call = if relation.indirect_call {
                None
            } else {
                selected.clone().map(Box::new)
            };
            if relation.import_call.is_some() {
                relation.call_binding = rgctl_plugin_api::CallBinding::Named;
            }
        }
    }
}
