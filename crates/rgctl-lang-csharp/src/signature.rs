//! Typed signature evidence is separate from stable declaration identities.
use rgctl_plugin_api::{
    BindingVisibility, CallSignature, CallableSignature, Relation, RelationType, SignatureArgument,
    SignatureParameter, SignatureTypeParameter, Symbol, TypeEvidence,
};
use std::collections::HashMap;
use tree_sitter::Node;

const KOTLIN: bool = false;
fn child<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).find(|n| n.kind() == kind)
}
fn parameters(node: Node<'_>) -> Option<Node<'_>> {
    node.child_by_field_name("parameters").or_else(|| {
        child(
            node,
            if KOTLIN {
                "function_value_parameters"
            } else {
                "parameter_list"
            },
        )
    })
}
fn parameter_name(node: Node<'_>) -> Option<Node<'_>> {
    node.child_by_field_name("name")
        .or_else(|| child(node, "identifier"))
}
fn type_parameters(node: Node<'_>, source: &[u8], owner: &str) -> Vec<SignatureTypeParameter> {
    let Some(list) = child(
        node,
        if KOTLIN {
            "type_parameters"
        } else {
            "type_parameter_list"
        },
    ) else {
        return Vec::new();
    };
    // Constraints belong to this declaration, so a nested or sibling generic
    // parameter with the same spelling cannot supply its receiver contract.
    let mut constraints = HashMap::new();
    let mut cursor = node.walk();
    for clause in node
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "type_parameter_constraints_clause")
    {
        let Some(name) = child(clause, "identifier").and_then(|name| name.utf8_text(source).ok())
        else {
            continue;
        };
        let mut cursor = clause.walk();
        let bounds: Vec<Box<str>> = clause
            .named_children(&mut cursor)
            .filter(|constraint| constraint.kind() == "type_parameter_constraint")
            .filter_map(|constraint| constraint.child_by_field_name("type"))
            .filter_map(|ty| ty.utf8_text(source).ok().map(Into::into))
            .collect();
        constraints.insert(name, bounds);
    }
    let mut cursor = list.walk();
    list.named_children(&mut cursor)
        .filter(|n| n.kind() == "type_parameter")
        .filter_map(|p| {
            let name = p
                .child_by_field_name("name")
                .or_else(|| child(p, "identifier"))?
                .utf8_text(source)
                .ok()?;
            let mut bounds = constraints.remove(name).unwrap_or_default();
            if KOTLIN {
                let mut cursor = p.walk();
                bounds.extend(
                    p.named_children(&mut cursor)
                        .filter(|n| matches!(n.kind(), "user_type" | "nullable_type"))
                        .filter_map(|n| n.utf8_text(source).ok().map(Into::into)),
                );
            }
            Some(SignatureTypeParameter {
                name: name.into(),
                owner: owner.into(),
                bounds,
            })
        })
        .collect()
}
fn evidence(raw: &str, vars: &[SignatureTypeParameter]) -> TypeEvidence {
    // A qualified nominal leaf is never a reference to a same-spelled type variable.
    let mut result = TypeEvidence::in_scope(raw, vars);
    result.type_parameters.retain(|p| {
        raw.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '.' && c != ':')
            .any(|token| token == p.name.as_ref())
    });
    result
}
pub(crate) fn declaration(
    node: Node<'_>,
    source: &[u8],
    symbol: &Symbol,
) -> Box<CallableSignature> {
    let owner = format!(
        "{}\u{1f}{}",
        symbol.qualified_name.as_deref().unwrap_or(&symbol.name),
        symbol.identity_discriminator_str().unwrap_or("")
    );
    let method = type_parameters(node, source, &owner);
    let mut inherited = Vec::new();
    let mut ancestor = node.parent();
    let mut owners = Vec::new();
    let mut namespaces = Vec::new();
    let mut root = node;
    for _ in 0..2048 {
        let Some(parent) = ancestor else {
            break;
        };
        root = parent;
        if matches!(
            parent.kind(),
            "namespace_declaration" | "file_scoped_namespace_declaration"
        ) {
            if let Some(name) = parent
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(source).ok())
            {
                namespaces.push(name.trim());
            }
        }
        if matches!(
            parent.kind(),
            "class_declaration"
                | "struct_declaration"
                | "interface_declaration"
                | "function_declaration"
                | "method_declaration"
                | "local_function_statement"
        ) {
            if let Some(name) = parameter_name(parent).and_then(|n| n.utf8_text(source).ok()) {
                owners.push((parent, name));
            }
        }
        ancestor = parent.parent();
    }
    let type_path = owners
        .iter()
        .rev()
        .filter(|(n, _)| {
            matches!(
                n.kind(),
                "class_declaration" | "struct_declaration" | "interface_declaration"
            )
        })
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join(".");
    let suffix = if type_path.is_empty() {
        symbol.name.clone()
    } else {
        format!("{type_path}.{}", symbol.name)
    };
    // Existing declaration QNs may omit an outer nested type. When that
    // prevents suffix decomposition, use actual source namespaces rather than
    // assigning identically spelled generic owners across different namespaces.
    let namespace = symbol
        .qualified_name
        .as_deref()
        .and_then(|qn| qn.strip_suffix(&suffix));
    let mut qualified = if let Some(namespace) = namespace {
        namespace.to_owned()
    } else {
        if namespaces.is_empty() {
            if KOTLIN {
                if let Some(name) = child(root, "package_header")
                    .and_then(|header| header.named_child(0))
                    .and_then(|name| name.utf8_text(source).ok())
                {
                    namespaces.push(name.trim());
                }
            } else if let Some(name) = child(root, "file_scoped_namespace_declaration")
                .and_then(|scope| scope.child_by_field_name("name"))
                .and_then(|name| name.utf8_text(source).ok())
            {
                namespaces.push(name.trim());
            }
        }
        namespaces.into_iter().rev().collect::<Vec<_>>().join(".")
    };
    let mut scoped = Vec::new();
    for (parent, name) in owners.into_iter().rev() {
        if !qualified.is_empty() && !qualified.ends_with('.') {
            qualified.push('.');
        }
        qualified.push_str(name);
        let mut stable_owner = qualified.clone();
        if matches!(
            parent.kind(),
            "function_declaration" | "method_declaration" | "local_function_statement"
        ) {
            if let Some(params) = parameters(parent) {
                stable_owner.push('\u{1f}');
                let mut cursor = params.walk();
                for p in params
                    .named_children(&mut cursor)
                    .filter(|n| n.kind() == "parameter")
                {
                    let ty = p
                        .child_by_field_name("type")
                        .or_else(|| child(p, "user_type"))
                        .and_then(|n| n.utf8_text(source).ok())
                        .unwrap_or("?");
                    stable_owner.extend(ty.chars().filter(|c| !c.is_whitespace()));
                    stable_owner.push(',');
                }
            }
        }
        scoped.push(type_parameters(parent, source, &stable_owner));
    }
    for parameters in scoped.into_iter().rev() {
        for p in parameters {
            if !method
                .iter()
                .chain(&inherited)
                .any(|v: &SignatureTypeParameter| v.name == p.name)
            {
                inherited.push(p);
            }
        }
    }
    let vars: Vec<_> = method.iter().chain(&inherited).cloned().collect();
    let param_nodes: Vec<_> = parameters(node)
        .map(|list| {
            let mut c = list.walk();
            list.named_children(&mut c)
                .filter(|p| p.kind() == "parameter")
                .collect()
        })
        .unwrap_or_default();
    Box::new(CallableSignature {
        parameters: symbol
            .parameters
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let raw = param_nodes
                    .get(i)
                    .and_then(|n| n.utf8_text(source).ok())
                    .unwrap_or("");
                SignatureParameter {
                    name: Some(p.name.as_str().into()),
                    label: None,
                    ty: p.param_type.as_deref().map(|t| evidence(t, &vars)),
                    optional: p.default_value.is_some()
                        || param_nodes.get(i).is_some_and(|node| {
                            let mut c = node.walk();
                            node.children(&mut c).any(|n| n.kind() == "=")
                        }),
                    variadic: raw
                        .split_whitespace()
                        .any(|s| s == if KOTLIN { "vararg" } else { "params" }),
                }
            })
            .collect(),
        return_type: symbol.return_type.as_deref().map(|t| evidence(t, &vars)),
        type_parameters: method,
        owner_type_parameters: inherited,
        ..Default::default()
    })
}

/// Declaration-token index built once per file; a winning shadow binder cannot inherit
/// the type of an outer parameter merely because its spelling is the same.
pub(crate) struct Index {
    parameters: HashMap<(usize, usize), TypeEvidence>,
}
impl Index {
    pub(crate) fn new(root: Node<'_>, source: &[u8], symbols: &[Symbol]) -> Self {
        let owners: HashMap<_, _> = symbols
            .iter()
            .filter_map(|s| Some(((s.start_byte? as usize, s.end_byte? as usize), s)))
            .collect();
        let mut parameters_index = HashMap::new();
        let mut stack = vec![(root, 0usize, None::<&CallableSignature>)];
        while let Some((node, depth, mut context)) = stack.pop() {
            if depth > 2048 {
                continue;
            }
            if let Some(signature) = owners
                .get(&(node.start_byte(), node.end_byte()))
                .and_then(|s| s.callable_signature.as_deref())
            {
                context = Some(signature);
                if let Some(list) = parameters(node) {
                    let mut cursor = list.walk();
                    for (parameter, fact) in list
                        .named_children(&mut cursor)
                        .filter(|p| p.kind() == "parameter")
                        .zip(&signature.parameters)
                    {
                        if let (Some(name), Some(ty)) =
                            (parameter_name(parameter), fact.ty.as_ref())
                        {
                            parameters_index
                                .insert((name.start_byte(), name.end_byte()), ty.clone());
                        }
                    }
                }
            }
            if node.kind() == "variable_declaration"
                && let Some(signature) = context
                && let Some(declared_type) = node
                    .child_by_field_name("type")
                    .and_then(|node| node.utf8_text(source).ok())
            {
                let vars: Vec<_> = signature
                    .type_parameters
                    .iter()
                    .chain(&signature.owner_type_parameters)
                    .cloned()
                    .collect();
                let mut cursor = node.walk();
                for declaration in node
                    .named_children(&mut cursor)
                    .filter(|node| node.kind() == "variable_declarator")
                {
                    let Some(name) = parameter_name(declaration) else {
                        continue;
                    };
                    let ty = if declared_type != "var" {
                        Some(evidence(declared_type, &vars))
                    } else {
                        let mut cursor = declaration.walk();
                        declaration
                            .named_children(&mut cursor)
                            .find(|node| node.kind() == "object_creation_expression")
                            .and_then(|node| node.child_by_field_name("type"))
                            .and_then(|node| node.utf8_text(source).ok())
                            .map(|raw| evidence(raw, &vars))
                    };
                    if let Some(ty) = ty {
                        parameters_index.insert((name.start_byte(), name.end_byte()), ty);
                    }
                }
            }
            let mut cursor = node.walk();
            let start = stack.len();
            for child in node.named_children(&mut cursor) {
                stack.push((child, depth + 1, context));
            }
            stack[start..].reverse();
        }
        Self {
            parameters: parameters_index,
        }
    }
    pub(crate) fn binding_type(
        &self,
        name: &str,
        at: usize,
        visibility: &BindingVisibility<'_>,
    ) -> Option<&TypeEvidence> {
        self.parameters
            .get(&visibility.binding_at(name, at)?.identifier?)
    }

    fn expression(
        &self,
        mut node: Node<'_>,
        source: &[u8],
        visibility: &BindingVisibility<'_>,
        vars: &[SignatureTypeParameter],
    ) -> Option<TypeEvidence> {
        for _ in 0..2048 {
            if node.kind() != "parenthesized_expression" {
                break;
            }
            node = node.named_child(0)?;
        }
        let text = node.utf8_text(source).ok()?.trim();
        if KOTLIN && matches!(text, "true" | "false") {
            return Some(TypeEvidence::named("Boolean"));
        }
        if matches!(
            node.kind(),
            "integer_literal" | "real_literal" | "number_literal"
        ) {
            let lower = text.to_ascii_lowercase();
            if lower.ends_with('u') || lower.ends_with("ul") || lower.ends_with("lu") {
                return None;
            }
            if lower.ends_with('l') {
                return Some(TypeEvidence::named(if KOTLIN { "Long" } else { "long" }));
            }
            if node.kind() != "integer_literal" && !lower.starts_with("0x") && lower.ends_with('f')
            {
                return Some(TypeEvidence::named(if KOTLIN { "Float" } else { "float" }));
            }
            if !KOTLIN && lower.ends_with('m') {
                return Some(TypeEvidence::named("decimal"));
            }
        }
        let ty = match node.kind() {
            "integer_literal" | "number_literal" if !text.contains('.') => {
                if KOTLIN {
                    "Int"
                } else {
                    "int"
                }
            }
            "real_literal" | "number_literal" => {
                if KOTLIN {
                    "Double"
                } else {
                    "double"
                }
            }
            "string_literal" | "string_expression" | "verbatim_string_literal" => {
                if KOTLIN {
                    "String"
                } else {
                    "string"
                }
            }
            "boolean_literal" | "true" | "false" => {
                if KOTLIN {
                    "Boolean"
                } else {
                    "bool"
                }
            }
            "identifier" | "simple_identifier" => {
                let binding = visibility.binding_at(text, node.start_byte())?;
                return self.parameters.get(&binding.identifier?).cloned();
            }
            _ => return None,
        };
        Some(evidence(ty, vars))
    }
    pub(crate) fn annotate(
        &self,
        node: Node<'_>,
        source: &[u8],
        owner: &Symbol,
        visibility: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        let vars: Vec<_> = owner
            .callable_signature
            .as_deref()
            .filter(|s| !s.type_parameters.is_empty() || !s.owner_type_parameters.is_empty())
            .map(|s| {
                s.type_parameters
                    .iter()
                    .chain(&s.owner_type_parameters)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let args = node.child_by_field_name("arguments").or_else(|| {
            child(
                node,
                if KOTLIN {
                    "value_arguments"
                } else {
                    "argument_list"
                },
            )
        });
        let mut arguments = Vec::new();
        if let Some(args) = args {
            let mut cursor = args.walk();
            for argument in args
                .named_children(&mut cursor)
                .filter(|n| matches!(n.kind(), "argument" | "value_argument"))
            {
                let mut cursor = argument.walk();
                let mut first_child = None;
                let mut last_child = None;
                for child in argument.named_children(&mut cursor) {
                    if first_child.is_none() {
                        first_child = Some(child);
                    }
                    last_child = Some(child);
                }
                let expression = last_child;
                let raw = argument.utf8_text(source).unwrap_or("");
                let named = if KOTLIN {
                    let mut c = argument.walk();
                    argument.children(&mut c).any(|n| n.kind() == "=")
                } else {
                    child(argument, "name_colon").is_some()
                };
                let name = if named {
                    first_child
                        .and_then(|n| n.utf8_text(source).ok())
                        .map(|s| s.trim_end_matches(':').trim().into())
                } else {
                    None
                };
                arguments.push(SignatureArgument {
                    name,
                    ty: expression.and_then(|n| self.expression(n, source, visibility, &vars)),
                    spread: raw.trim_start().starts_with('*'),
                });
            }
        }
        let callee = node
            .child_by_field_name("function")
            .or_else(|| node.named_child(0));
        let type_list = child(node, "type_arguments").or_else(|| {
            callee.and_then(|c| {
                child(c, "type_argument_list")
                    .or_else(|| child(c, "type_arguments"))
                    .or_else(|| {
                        c.child_by_field_name("name")
                            .and_then(|name| child(name, "type_argument_list"))
                    })
            })
        });
        let type_arguments = type_list.map(|list| {
            let mut cursor = list.walk();
            list.named_children(&mut cursor)
                .filter_map(|n| n.utf8_text(source).ok().map(|s| evidence(s, &vars)))
                .collect()
        });
        let signature = CallSignature {
            arguments,
            type_arguments,
            ..Default::default()
        };
        for relation in relations
            .iter_mut()
            .filter(|r| r.relation_type == RelationType::Calls)
        {
            if relation.call_site_start_byte.is_none() {
                let head = node.child_by_field_name("function").unwrap_or(node);
                relation.call_site_start_byte = u32::try_from(head.start_byte()).ok();
                relation.call_site_byte_len =
                    u16::try_from(head.end_byte().saturating_sub(head.start_byte())).ok();
            }
            relation.call_signature = Some(Box::new(signature.clone()));
        }
    }
}
