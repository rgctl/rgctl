//! Python ownership and lexical-binding rules.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, LexicalCallTargets};
use tree_sitter::Node;
pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    dispatch_policy: rgctl_plugin_api::DispatchPolicy::PythonC3,
    version: 7,
    ..LanguageSemantics::new("python", CallNamespace::Values, true, observe)
};

fn observe<'s>(node: Node<'_>, source: &'s [u8], bindings: &mut LexicalCallTargets<'s>) {
    if node.kind() == "function_definition" {
        observe_linear_bindings(node, source, bindings);
    }
    if !matches!(
        node.kind(),
        "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression"
    ) {
        return;
    }
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    let mut cursor = node.walk();
    let clauses: Vec<_> = node.named_children(&mut cursor).collect();
    for (index, clause) in clauses.iter().enumerate() {
        if clause.kind() != "for_in_clause" {
            continue;
        }
        let Some(pattern) = clause.child_by_field_name("left") else {
            continue;
        };
        let mut pending = vec![pattern];
        while let Some(name) = pending.pop() {
            if name.kind() == "identifier" {
                bindings.bind_value_in_range(
                    name,
                    pattern,
                    source,
                    body.start_byte(),
                    body.end_byte(),
                );
                for later in &clauses[index + 1..] {
                    bindings.bind_value_in_range(
                        name,
                        pattern,
                        source,
                        later.start_byte(),
                        later.end_byte(),
                    );
                }
            } else if matches!(
                name.kind(),
                "pattern_list" | "tuple_pattern" | "list_pattern" | "list_splat_pattern"
            ) {
                let mut c = name.walk();
                pending.extend(name.named_children(&mut c));
            }
        }
    }
}

/// A local import executes in the same environment as parameters and local
/// assignments. Model only the initial straight-line region: branches, nested
/// declarations and explicit environment changes require control-flow proof.
fn observe_linear_bindings<'s>(
    function: Node<'_>,
    source: &'s [u8],
    bindings: &mut LexicalCallTargets<'s>,
) {
    let Some(body) = function.child_by_field_name("body") else {
        return;
    };
    let mut cursor = body.walk();
    let mut prefix: Vec<Node<'_>> = Vec::new();
    let mut end = function.end_byte();
    for statement in body.named_children(&mut cursor) {
        if !linear_statement(statement) {
            end = statement.start_byte();
            break;
        }
        if matches!(
            statement.kind(),
            "import_statement" | "import_from_statement" | "expression_statement"
        ) {
            prefix.push(statement);
        }
    }
    for statement in prefix {
        if matches!(
            statement.kind(),
            "import_statement" | "import_from_statement"
        ) {
            let mut cursor = statement.walk();
            for clause in statement.named_children(&mut cursor) {
                if Some(clause) == statement.child_by_field_name("module_name") {
                    continue;
                }
                if !matches!(clause.kind(), "aliased_import" | "dotted_name") {
                    continue;
                }
                let name = clause
                    .child_by_field_name("alias")
                    .or_else(|| clause.child_by_field_name("name"))
                    .unwrap_or(clause);
                let Ok(written) = name.utf8_text(source) else {
                    continue;
                };
                let local = if statement.kind() == "import_statement"
                    && clause.child_by_field_name("alias").is_none()
                {
                    written.split('.').next().unwrap_or(written)
                } else {
                    written
                };
                bindings.bind_value_name_in_range(local, clause, statement.end_byte(), end);
            }
        } else if statement.kind() == "expression_statement" {
            if let Some(assignment) = statement
                .named_child(0)
                .filter(|node| node.kind() == "assignment")
            {
                if let Some(name) = assignment.child_by_field_name("left") {
                    // Keep the existing hoisted binder for unbound-local reads,
                    // and record when this assignment replaces an earlier import.
                    bindings.bind_value_in_range(
                        name,
                        assignment,
                        source,
                        assignment.end_byte(),
                        end,
                    );
                }
            }
        }
    }
}

fn linear_statement(statement: Node<'_>) -> bool {
    match statement.kind() {
        "import_statement" | "import_from_statement" | "pass_statement" | "comment" => {
            return true;
        }
        "expression_statement" | "return_statement" | "raise_statement" | "assert_statement" => {}
        _ => return false,
    }
    if let Some(assignment) = statement
        .named_child(0)
        .filter(|node| node.kind() == "assignment")
    {
        if !assignment
            .child_by_field_name("left")
            .is_some_and(|node| node.kind() == "identifier")
            || assignment
                .child_by_field_name("right")
                .is_some_and(|node| node.kind() == "assignment")
        {
            return false;
        }
    }
    let mut pending = vec![(statement, 0usize)];
    while let Some((node, depth)) = pending.pop() {
        if depth > 2048 {
            return false;
        }
        if matches!(
            node.kind(),
            "named_expression"
                | "augmented_assignment"
                | "yield"
                | "yield_from"
                | "await"
                | "delete_statement"
        ) {
            return false;
        }
        if matches!(node.kind(), "lambda" | "generator_expression") {
            return false;
        }
        let mut cursor = node.walk();
        pending.extend(
            node.named_children(&mut cursor)
                .map(|node| (node, depth + 1)),
        );
    }
    true
}

/// Preserve source alias provenance before graph resolution. Lexical local
/// bindings win over imports, including known local callable declarations.
pub(crate) fn annotate_import_call(
    call: Node<'_>,
    source: &[u8],
    index: &rgctl_plugin_api::ImportCallIndex<'_>,
    values: &rgctl_plugin_api::BindingVisibility<'_>,
    caller: &rgctl_plugin_api::Symbol,
    relations: &mut [rgctl_plugin_api::Relation],
) {
    let Some(function) = call.child_by_field_name("function") else {
        return;
    };
    let (local, member) = match function.kind() {
        "identifier" => {
            let Ok(local) = function.utf8_text(source) else {
                return;
            };
            (local, None)
        }
        "attribute" => {
            let Some(object) = function.child_by_field_name("object") else {
                return;
            };
            if object.kind() != "identifier" {
                return;
            }
            let Some(property) = function.child_by_field_name("attribute") else {
                return;
            };
            let (Ok(local), Ok(member)) = (object.utf8_text(source), property.utf8_text(source))
            else {
                return;
            };
            (local, Some(member))
        }
        _ => return,
    };
    let selected = index.select(local, member, call.start_byte() as u32);
    let binding = values.binding_at(local, call.start_byte());
    let replaces_local = selected
        .as_ref()
        .zip(binding)
        .is_some_and(|(selected, binding)| {
            binding.declaration.0 == selected.binding_start as usize
                && binding
                    .function
                    .is_some_and(|owner| caller.start_byte == u32::try_from(owner).ok())
        });
    if binding.is_some() && !replaces_local {
        return;
    }
    for relation in relations {
        if relation.relation_type == rgctl_plugin_api::RelationType::Calls {
            if replaces_local {
                relation.indirect_call = false;
                relation.to = local.to_owned();
                relation.to_qualified_hint = None;
                relation.to_identity_discriminator = None;
                relation.to_type_hint = None;
                relation.inferred_callable_owner = false;
            }
            if selected.is_some() && !relation.indirect_call {
                relation.call_binding = rgctl_plugin_api::CallBinding::Named;
            }
            relation.import_call = if relation.indirect_call {
                None
            } else {
                selected.clone().map(Box::new)
            };
        }
    }
}

/// Attribute syntax is not permission to resolve the selector as a free name.
pub(crate) fn call_binding(call: Node<'_>) -> rgctl_plugin_api::CallBinding {
    if call
        .child_by_field_name("function")
        .is_some_and(|f| f.kind() == "attribute")
    {
        rgctl_plugin_api::CallBinding::Receiver
    } else {
        rgctl_plugin_api::CallBinding::Named
    }
}

/// Source classes indexed once per file. A type hint alone is not a declaration
/// binding; only an unshadowed implicit receiver can authorize its use here.
pub(crate) struct ReceiverBindings<'a> {
    classes: std::collections::HashMap<&'a str, Option<&'a rgctl_plugin_api::Symbol>>,
    fields: std::collections::HashMap<&'a str, std::collections::HashSet<&'a str>>,
    methods: std::collections::HashSet<u32>,
    constructed_fields: std::collections::HashMap<
        &'a str,
        std::collections::HashMap<String, Option<&'a rgctl_plugin_api::Symbol>>,
    >,
}
impl<'a> ReceiverBindings<'a> {
    pub(crate) fn new(
        root: Node<'_>,
        source: &[u8],
        symbols: &'a [rgctl_plugin_api::Symbol],
        values: &rgctl_plugin_api::BindingVisibility<'_>,
    ) -> Self {
        let mut classes = std::collections::HashMap::new();
        for symbol in symbols
            .iter()
            .filter(|s| s.symbol_type == rgctl_plugin_api::SymbolType::Class)
        {
            for name in [
                symbol.name.as_str(),
                symbol.qualified_name.as_deref().unwrap_or(&symbol.name),
            ] {
                classes
                    .entry(name)
                    .and_modify(|old: &mut Option<&rgctl_plugin_api::Symbol>| {
                        if old.is_some_and(|previous| !std::ptr::eq(previous, symbol)) {
                            *old = None;
                        }
                    })
                    .or_insert(Some(symbol));
            }
        }
        let fields = symbols
            .iter()
            .filter(|s| s.symbol_type == rgctl_plugin_api::SymbolType::Class)
            .map(|s| {
                (
                    s.qualified_name.as_deref().unwrap_or(&s.name),
                    s.fields.iter().map(|f| f.name.as_str()).collect(),
                )
            })
            .collect();
        let mut index = Self {
            classes,
            fields,
            methods: std::collections::HashSet::new(),
            constructed_fields: std::collections::HashMap::new(),
        };
        let mut module_classes = std::collections::HashSet::new();
        let mut cursor = root.walk();
        for statement in root.named_children(&mut cursor) {
            if statement.kind() == "class_definition" {
                module_classes.insert(statement.start_byte() as u32);
            }
        }
        let declarations: std::collections::HashMap<_, _> = symbols
            .iter()
            .filter(|s| s.symbol_type == rgctl_plugin_api::SymbolType::Class)
            .filter_map(|s| s.start_byte.map(|start| (start as usize, s)))
            .collect();
        // One bounded preorder pass proves method ownership and constructor
        // writes. Native field hints are retained, but never promoted to proof.
        let mut shadowed_module_classes = std::collections::HashSet::new();
        let mut pending = vec![(root, None, None, 0usize)];
        while let Some((node, mut class, mut function, depth)) = pending.pop() {
            if depth > 2048 {
                continue;
            }
            if class.is_none() && function.is_none() {
                if node.kind() == "function_definition" {
                    if let Some(name) = node
                        .child_by_field_name("name")
                        .and_then(|n| n.utf8_text(source).ok())
                    {
                        shadowed_module_classes.insert(name.to_owned());
                    }
                }
                if matches!(node.kind(), "import_statement" | "import_from_statement") {
                    let mut cursor = node.walk();
                    for clause in node.named_children(&mut cursor) {
                        if Some(clause) == node.child_by_field_name("module_name") {
                            continue;
                        }
                        if let Some(name) = clause
                            .child_by_field_name("alias")
                            .or_else(|| clause.child_by_field_name("name"))
                            .or(Some(clause))
                            .and_then(|n| n.utf8_text(source).ok())
                        {
                            shadowed_module_classes
                                .insert(name.split('.').next().unwrap_or(name).to_owned());
                        }
                    }
                }
                if matches!(
                    node.kind(),
                    "assignment" | "augmented_assignment" | "named_expression"
                ) {
                    if let Some(left) = node
                        .child_by_field_name("left")
                        .or_else(|| node.child_by_field_name("name"))
                    {
                        let mut names = vec![left];
                        while let Some(name) = names.pop() {
                            if name.kind() == "identifier" {
                                if let Ok(name) = name.utf8_text(source) {
                                    shadowed_module_classes.insert(name.to_owned());
                                }
                            } else if matches!(
                                name.kind(),
                                "pattern_list" | "tuple_pattern" | "list_pattern"
                            ) {
                                let mut cursor = name.walk();
                                names.extend(name.named_children(&mut cursor));
                            }
                        }
                    }
                }
            }
            if node.kind() == "class_definition" {
                class = declarations.get(&node.start_byte()).copied();
                function = None;
            } else if node.kind() == "function_definition" {
                let direct = direct_class_method(node);
                let eligible = direct && implicit_method(node, source);
                if eligible {
                    index.methods.insert(node.start_byte() as u32);
                }
                function = Some((node, eligible));
            }
            if matches!(
                node.kind(),
                "assignment" | "augmented_assignment" | "delete_statement"
            ) {
                if let Some(owner) = class {
                    let left = node
                        .child_by_field_name("left")
                        .or_else(|| node.named_child(0));
                    if let Some(left) = left.filter(|n| n.kind() == "attribute") {
                        let receiver = left
                            .child_by_field_name("object")
                            .and_then(|n| n.utf8_text(source).ok());
                        let field = left
                            .child_by_field_name("attribute")
                            .and_then(|n| n.utf8_text(source).ok());
                        if matches!(receiver, Some("self" | "cls")) {
                            if let Some(field) = field {
                                let proof = function.and_then(|(method, eligible)| {
                                    if !eligible
                                        || node.kind() != "assignment"
                                        || method
                                            .child_by_field_name("name")
                                            .and_then(|n| n.utf8_text(source).ok())
                                            != Some("__init__")
                                        || !direct_function_assignment(node, method)
                                    {
                                        return None;
                                    }
                                    let parameter =
                                        method.child_by_field_name("parameters")?.named_child(0)?;
                                    let param_ident = match parameter.kind() {
                                        "identifier" => parameter,
                                        "typed_parameter" | "default_parameter" => parameter
                                            .child_by_field_name("name")
                                            .or_else(|| parameter.named_child(0))?,
                                        "typed_default_parameter" => parameter
                                            .child_by_field_name("name")
                                            .or_else(|| parameter.named_child(0))?,
                                        _ => parameter,
                                    };
                                    if param_ident.utf8_text(source).ok()? != receiver? {
                                        return None;
                                    }
                                    let binding =
                                        values.binding_at(receiver?, node.start_byte())?;
                                    if binding.function != Some(method.start_byte())
                                        || binding.identifier != Some(binding.declaration)
                                    {
                                        return None;
                                    }
                                    let call = node
                                        .child_by_field_name("right")
                                        .filter(|n| n.kind() == "call")?;
                                    let name = call
                                        .child_by_field_name("function")
                                        .filter(|n| n.kind() == "identifier")?;
                                    let written = name.utf8_text(source).ok()?;
                                    let declared = index.classes.get(written).copied().flatten()?;
                                    // A local parameter/import/assignment replaces the
                                    // constructor even when its spelling is a class name.
                                    if values.binding_at(written, call.start_byte()).is_some_and(
                                        |b| {
                                            declared.start_byte
                                                != u32::try_from(b.declaration.0).ok()
                                        },
                                    ) {
                                        return None;
                                    }
                                    // Restrict constructors to module classes. Class-body
                                    // names and nested classes require additional lookup proof.
                                    if !module_classes.contains(&declared.start_byte?) {
                                        return None;
                                    }
                                    Some(declared)
                                });
                                let fields = index
                                    .constructed_fields
                                    .entry(owner.qualified_name.as_deref().unwrap_or(&owner.name))
                                    .or_default();
                                // Any second write loses the single-constructor proof.
                                fields
                                    .entry(field.to_owned())
                                    .and_modify(|old| *old = None)
                                    .or_insert(proof);
                            }
                        }
                    }
                }
            }
            let mut cursor = node.walk();
            let start = pending.len();
            for child in node.named_children(&mut cursor) {
                pending.push((child, class, function, depth + 1));
            }
            pending[start..].reverse();
        }
        for fields in index.constructed_fields.values_mut() {
            for proof in fields.values_mut() {
                if proof.is_some_and(|class| shadowed_module_classes.contains(&class.name)) {
                    *proof = None;
                }
            }
        }
        index
    }
    pub(crate) fn annotate(
        &self,
        call: Node<'_>,
        source: &[u8],
        values: &rgctl_plugin_api::BindingVisibility<'_>,
        caller: &rgctl_plugin_api::Symbol,
        relations: &mut [rgctl_plugin_api::Relation],
    ) {
        let Some(function) = call
            .child_by_field_name("function")
            .filter(|f| f.kind() == "attribute")
        else {
            return;
        };
        let Some(object) = function.child_by_field_name("object") else {
            return;
        };
        let receiver = if object.kind() == "attribute" {
            object.child_by_field_name("object")
        } else {
            Some(object)
        };
        let receiver_name = receiver.and_then(|n| n.utf8_text(source).ok());
        let self_parameter = self
            .methods
            .contains(&caller.start_byte.unwrap_or(u32::MAX))
            && receiver_name
                .filter(|name| matches!(*name, "self" | "cls"))
                .filter(|name| caller.parameters.first().is_some_and(|p| p.name == *name))
                .and_then(|name| values.binding_at(name, call.start_byte()))
                .is_some_and(|binding| {
                    binding.function.and_then(|at| u32::try_from(at).ok()) == caller.start_byte
                        && binding.identifier == Some(binding.declaration)
                });
        let lexical_owner = caller
            .qualified_name
            .as_deref()
            .and_then(|q| q.rsplit_once('.').map(|(owner, _)| owner))
            .and_then(|owner| self.classes.get(owner))
            .and_then(|entry| *entry);
        for relation in relations
            .iter_mut()
            .filter(|r| r.relation_type == rgctl_plugin_api::RelationType::Calls)
        {
            if relation.import_call.is_some() {
                continue;
            }
            relation.call_binding = rgctl_plugin_api::CallBinding::Receiver;
            relation.to_identity_discriminator = None;
            relation.inferred_callable_owner = false;
            relation.dispatch = None;
            // A field with the selector's name is a value, not a method binding.
            let selector = function
                .child_by_field_name("attribute")
                .and_then(|n| n.utf8_text(source).ok());
            let field_value = object.kind() == "identifier"
                && lexical_owner.is_some_and(|owner| {
                    self.fields
                        .get(owner.qualified_name.as_deref().unwrap_or(&owner.name))
                        .is_some_and(|fields| selector.is_some_and(|name| fields.contains(name)))
                });
            let declared = if self_parameter && lexical_owner.is_some() && !field_value {
                if object.kind() == "identifier" {
                    lexical_owner
                } else {
                    lexical_owner.and_then(|owner| {
                        let field = object
                            .child_by_field_name("attribute")?
                            .utf8_text(source)
                            .ok()?;
                        self.constructed_fields
                            .get(owner.qualified_name.as_deref().unwrap_or(&owner.name))?
                            .get(field)
                            .copied()
                            .flatten()
                    })
                }
            } else {
                None
            };
            if let Some(declared) = declared.filter(|declared| {
                !self
                    .fields
                    .get(declared.qualified_name.as_deref().unwrap_or(&declared.name))
                    .is_some_and(|fields| selector.is_some_and(|name| fields.contains(name)))
            }) {
                relation.dispatch = Some(Box::new(rgctl_plugin_api::CallDispatch {
                    kind: rgctl_plugin_api::DispatchKind::Receiver,
                    owner: declared
                        .qualified_name
                        .as_deref()
                        .unwrap_or(&declared.name)
                        .into(),
                    selector: None,
                }));
            }
        }
    }
}

// These parent checks run only during index construction, never per call.
fn direct_class_method(node: Node<'_>) -> bool {
    let declaration = node
        .parent()
        .filter(|p| p.kind() == "decorated_definition")
        .unwrap_or(node);
    declaration
        .parent()
        .filter(|p| p.kind() == "block")
        .and_then(|p| p.parent())
        .is_some_and(|p| p.kind() == "class_definition")
}

fn implicit_method(node: Node<'_>, source: &[u8]) -> bool {
    let Some(decorated) = node.parent().filter(|p| p.kind() == "decorated_definition") else {
        return true;
    };
    let mut cursor = decorated.walk();
    decorated
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "decorator")
        .all(|decorator| {
            decorator
                .named_child(0)
                .and_then(|n| n.utf8_text(source).ok())
                == Some("classmethod")
        })
}

fn direct_function_assignment(node: Node<'_>, method: Node<'_>) -> bool {
    node.parent()
        .filter(|p| p.kind() == "expression_statement")
        .and_then(|p| p.parent())
        .filter(|p| p.kind() == "block")
        .and_then(|p| p.parent())
        .is_some_and(|p| p.id() == method.id())
}
