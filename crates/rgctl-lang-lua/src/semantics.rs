//! Lua locals are values with declaration-ordered visibility, not hoisted items.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, LexicalCallTargets};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = {
    let mut rules = LanguageSemantics::new("lua", CallNamespace::Values, true, observe_bindings);
    rules.native_bindings = true;
    rules.version = 3;
    rules
};

pub(crate) fn is_local_function(node: Node<'_>) -> bool {
    node.kind() == "function_declaration"
        && node.child(0).is_some_and(|child| child.kind() == "local")
}

fn local_scope_end(declaration: Node<'_>) -> Option<usize> {
    let block = declaration.parent()?;
    if !matches!(block.kind(), "block" | "chunk") {
        return None;
    }
    // Lua's repeat block includes its condition in the scope of body locals.
    Some(
        block
            .parent()
            .filter(|parent| parent.kind() == "repeat_statement")
            .unwrap_or(block)
            .end_byte(),
    )
}

fn bind<'s>(
    targets: &mut LexicalCallTargets<'s>,
    name: Node<'_>,
    declaration: Node<'_>,
    source: &'s [u8],
    start: usize,
    end: usize,
    callable: bool,
) {
    if name.kind() != "identifier" {
        return;
    }
    if callable {
        targets.bind_callable_in_range(name, declaration, source, start, end);
    } else {
        targets.bind_value_in_range(name, declaration, source, start, end);
    }
    if name.utf8_text(source).ok() == Some("_ENV") {
        targets.redirect_unbound_calls_in_range(start, end);
    }
}

fn observe_bindings<'s>(node: Node<'_>, source: &'s [u8], targets: &mut LexicalCallTargets<'s>) {
    match node.kind() {
        "parameters" => {
            let Some(function) = node.parent() else {
                return;
            };
            let Some(body) = function.child_by_field_name("body") else {
                return;
            };
            if function
                .child_by_field_name("name")
                .is_some_and(|name| name.kind() == "method_index_expression")
            {
                targets.bind_value_name_in_range(
                    "self",
                    function,
                    body.start_byte(),
                    function.end_byte(),
                );
            }
            let mut cursor = node.walk();
            for name in node.children_by_field_name("name", &mut cursor) {
                bind(
                    targets,
                    name,
                    name,
                    source,
                    body.start_byte(),
                    function.end_byte(),
                    false,
                );
            }
        }
        "function_declaration" if is_local_function(node) => {
            if let Some(name) = node.child_by_field_name("name")
                && let Some(end) = local_scope_end(node)
            {
                // `local function f` binds before its body, allowing recursion;
                // earlier statements in the block do not see the new binding.
                bind(targets, name, node, source, node.start_byte(), end, true);
            }
        }
        "variable_declaration" => {
            let Some(end) = local_scope_end(node) else {
                return;
            };
            let mut children = node.walk();
            let Some(declaration) = node
                .named_children(&mut children)
                .find(|child| matches!(child.kind(), "assignment_statement" | "variable_list"))
            else {
                return;
            };
            let (variables, expressions) = if declaration.kind() == "assignment_statement" {
                let mut cursor = declaration.walk();
                let mut variables = None;
                let mut expressions = None;
                for child in declaration.named_children(&mut cursor) {
                    match child.kind() {
                        "variable_list" => variables = Some(child),
                        "expression_list" => expressions = Some(child),
                        _ => {}
                    }
                }
                let Some(variables) = variables else { return };
                (variables, expressions)
            } else {
                (declaration, None)
            };
            let mut names = variables.walk();
            let mut values = expressions.map(|expressions| expressions.walk());
            let mut value_nodes = expressions
                .zip(values.as_mut())
                .map(|(expressions, cursor)| {
                    expressions
                        .named_children(cursor)
                        .filter(|child| child.kind() != "comment")
                });
            for name in variables.children_by_field_name("name", &mut names) {
                let value = value_nodes.as_mut().and_then(Iterator::next);
                let callable = value.is_some_and(|value| value.kind() == "function_definition");
                // All RHS expressions are evaluated before *any* of the local
                // names becomes visible, including function-literal bodies.
                bind(
                    targets,
                    name,
                    value.filter(|_| callable).unwrap_or(name),
                    source,
                    node.end_byte(),
                    end,
                    callable,
                );
            }
        }
        "for_statement" => {
            let Some(body) = node.child_by_field_name("body") else {
                return;
            };
            let Some(clause) = node.child_by_field_name("clause") else {
                return;
            };
            match clause.kind() {
                "for_numeric_clause" => {
                    if let Some(name) = clause.child_by_field_name("name") {
                        bind(
                            targets,
                            name,
                            name,
                            source,
                            body.start_byte(),
                            body.end_byte(),
                            false,
                        );
                    }
                }
                "for_generic_clause" => {
                    let mut cursor = clause.walk();
                    if let Some(variables) = clause
                        .named_children(&mut cursor)
                        .find(|child| child.kind() == "variable_list")
                    {
                        let mut names = variables.walk();
                        for name in variables.children_by_field_name("name", &mut names) {
                            bind(
                                targets,
                                name,
                                name,
                                source,
                                body.start_byte(),
                                body.end_byte(),
                                false,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}
