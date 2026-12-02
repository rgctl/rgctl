//! Python ownership and lexical-binding rules.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, LexicalCallTargets};
use tree_sitter::Node;
pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    dispatch_policy: rgctl_plugin_api::DispatchPolicy::PythonC3,
    version: 5,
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
    let statements: Vec<_> = body.named_children(&mut cursor).collect();
    let limit = statements
        .iter()
        .position(|statement| !linear_statement(*statement));
    let end = limit.map_or(function.end_byte(), |index| statements[index].start_byte());
    for statement in statements.iter().take(limit.unwrap_or(statements.len())) {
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
    if !matches!(
        statement.kind(),
        "expression_statement"
            | "import_statement"
            | "import_from_statement"
            | "return_statement"
            | "raise_statement"
            | "assert_statement"
            | "pass_statement"
            | "comment"
    ) {
        return false;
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
            relation.import_call = if relation.indirect_call {
                None
            } else {
                selected.clone().map(Box::new)
            };
        }
    }
}
