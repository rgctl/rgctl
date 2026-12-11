//! go ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = {
    let mut rules =
        LanguageSemantics::new("go", CallNamespace::Values, true, no_additional_bindings);
    rules.version = 5;
    rules.dispatch_policy = rgctl_plugin_api::DispatchPolicy::GoPromotion;
    rules.signature_matcher = Some(|declaration, call| {
        rgctl_plugin_api::match_call(rgctl_plugin_api::SignatureDialect::Go, declaration, call)
    });
    rules
};

use rgctl_plugin_api::{CallFileIndex, ImportCallIndex, Relation, Symbol};
use tree_sitter::Node;

/// File-local package aliases, preserving ambiguity instead of selecting a winner.
pub(crate) struct Imports<'a> {
    index: ImportCallIndex<'a>,
}
impl<'a> Imports<'a> {
    pub(crate) fn new(symbols: &'a [Symbol]) -> Self {
        Self {
            index: ImportCallIndex::new(symbols),
        }
    }

    pub(crate) fn annotate(
        &self,
        call: Node<'_>,
        source: &[u8],
        index: &CallFileIndex<'_>,
        relations: &mut [Relation],
    ) {
        let Some(mut function) = call.child_by_field_name("function") else {
            return;
        };
        // Instantiated package functions retain their selector before type arguments.
        for _ in 0..32 {
            if !matches!(
                function.kind(),
                "index_expression" | "type_instantiation_expression" | "parenthesized_expression"
            ) {
                break;
            }
            let Some(inner) = function
                .child_by_field_name("operand")
                .or_else(|| function.named_child(0))
            else {
                return;
            };
            function = inner;
        }
        if function.kind() != "selector_expression" {
            return;
        }
        let Some(operand) = function.child_by_field_name("operand") else {
            return;
        };
        if operand.kind() != "identifier" {
            return;
        }
        let Ok(local) = operand.utf8_text(source) else {
            return;
        };
        if index.go_binding_contains(local, operand.start_byte()) {
            return;
        }
        let Some(member) = function
            .child_by_field_name("field")
            .and_then(|field| field.utf8_text(source).ok())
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
            }
        }
    }
}

use rgctl_plugin_api::{
    CallSignature, CallableSignature, GoBindingRole, SignatureArgument, SignatureParameter,
    SignatureTypeParameter, TypeEvidence,
};
use std::collections::HashMap;

pub(crate) fn callable_signature(
    node: Node<'_>,
    source: &[u8],
    symbol: &Symbol,
) -> CallableSignature {
    let owner = format!(
        "{}\u{1f}{}\u{1f}{}",
        symbol.location.file,
        symbol.qualified_name.as_deref().unwrap_or(&symbol.name),
        symbol.identity_discriminator_str().unwrap_or("")
    );
    let mut signature = CallableSignature::default();
    if let Some(parameters) = node.child_by_field_name("type_parameters") {
        for declaration in parameters.named_children(&mut parameters.walk()) {
            let bounds = declaration
                .child_by_field_name("type")
                .and_then(|bound| bound.utf8_text(source).ok())
                .map(|bound| vec![Box::<str>::from(bound)])
                .unwrap_or_default();
            for name in declaration.children_by_field_name("name", &mut declaration.walk()) {
                if let Ok(name) = name.utf8_text(source) {
                    signature.type_parameters.push(SignatureTypeParameter {
                        name: name.into(),
                        owner: owner.clone().into(),
                        bounds: bounds.clone(),
                    });
                }
            }
        }
    }
    if let Some(receiver) = node.child_by_field_name("receiver") {
        for parameter in receiver.named_children(&mut receiver.walk()) {
            let mut ty = parameter.child_by_field_name("type");
            for _ in 0..32 {
                let Some(current) = ty else { break };
                if current.kind() != "pointer_type" {
                    break;
                }
                ty = current.named_child(0);
            }
            if let Some(arguments) = ty.and_then(|ty| ty.child_by_field_name("type_arguments")) {
                for argument in arguments.named_children(&mut arguments.walk()) {
                    if let Ok(name) = argument.utf8_text(source) {
                        signature
                            .owner_type_parameters
                            .push(SignatureTypeParameter {
                                name: name.into(),
                                owner: owner.clone().into(),
                                bounds: Vec::new(),
                            });
                    }
                }
            }
        }
    }
    let mut scope = signature.owner_type_parameters.clone();
    scope.extend(signature.type_parameters.iter().cloned());
    if let Some(parameters) = node.child_by_field_name("parameters") {
        for parameter in parameters.named_children(&mut parameters.walk()) {
            if !matches!(
                parameter.kind(),
                "parameter_declaration" | "variadic_parameter_declaration"
            ) {
                continue;
            }
            let ty = parameter
                .child_by_field_name("type")
                .and_then(|ty| ty.utf8_text(source).ok())
                .map(|ty| TypeEvidence::in_scope(ty, &scope));
            let mut count = 0;
            for name in parameter.children_by_field_name("name", &mut parameter.walk()) {
                count += 1;
                signature.parameters.push(SignatureParameter {
                    name: name.utf8_text(source).ok().map(Into::into),
                    ty: ty.clone(),
                    variadic: parameter.kind() == "variadic_parameter_declaration",
                    ..Default::default()
                });
            }
            if count == 0 {
                signature.parameters.push(SignatureParameter {
                    ty,
                    variadic: parameter.kind() == "variadic_parameter_declaration",
                    ..Default::default()
                });
            }
        }
    }
    signature.return_type = node
        .child_by_field_name("result")
        .and_then(|ty| ty.utf8_text(source).ok())
        .map(|ty| TypeEvidence::in_scope(ty, &scope));
    signature
}

pub(crate) struct Calls<'a> {
    generic: HashMap<&'a str, Option<&'a Symbol>>,
    parameters: HashMap<(usize, &'a str), &'a TypeEvidence>,
    bodies: HashMap<usize, usize>,
}
impl<'a> Calls<'a> {
    pub(crate) fn new(symbols: &'a [Symbol], root: Node<'_>) -> Self {
        let by_start: HashMap<_, _> = symbols
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.start_byte.map(|start| (start as usize, i)))
            .collect();
        let mut bodies = HashMap::new();
        let mut pending = vec![(root, 0usize)];
        while let Some((node, depth)) = pending.pop() {
            if depth >= 2048 {
                continue;
            }
            if matches!(
                node.kind(),
                "function_declaration" | "method_declaration" | "func_literal"
            ) {
                if let (Some(index), Some(body)) = (
                    by_start.get(&node.start_byte()),
                    node.child_by_field_name("body"),
                ) {
                    bodies.insert(*index, body.start_byte());
                }
            }
            pending.extend(
                node.named_children(&mut node.walk())
                    .map(|child| (child, depth + 1)),
            );
        }
        let mut generic = HashMap::new();
        let mut parameters = HashMap::new();
        for (index, symbol) in symbols.iter().enumerate() {
            let Some(signature) = &symbol.callable_signature else {
                continue;
            };
            if !signature.type_parameters.is_empty() {
                generic
                    .entry(symbol.name.as_str())
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some(symbol));
            }
            for parameter in &signature.parameters {
                if let (Some(name), Some(ty)) = (parameter.name.as_deref(), parameter.ty.as_ref()) {
                    parameters.insert((index, name), ty);
                }
            }
        }
        Self {
            generic,
            parameters,
            bodies,
        }
    }

    pub(crate) fn head<'tree>(
        &self,
        call: Node<'tree>,
        source: &[u8],
        index: &CallFileIndex<'_>,
    ) -> Option<(Node<'tree>, bool, Option<Node<'tree>>)> {
        let conversion = call.kind() == "type_conversion_expression";
        let function = if conversion {
            call.child_by_field_name("type")?
        } else {
            call.child_by_field_name("function")?
        };
        let (head, arguments, indexed) = match function.kind() {
            "generic_type" if conversion => (
                function.child_by_field_name("type")?,
                function.child_by_field_name("type_arguments"),
                true,
            ),
            "index_expression" => (
                function.child_by_field_name("operand")?,
                function.child_by_field_name("index"),
                true,
            ),
            _ if conversion => return None, // An actual named type conversion is not a function call.
            _ => (function, call.child_by_field_name("type_arguments"), false),
        };
        if matches!(head.kind(), "identifier" | "type_identifier") {
            let name = head.utf8_text(source).ok()?;
            match index.go_binding_role(name, head.start_byte()) {
                Some(GoBindingRole::Value) => return Some((head, true, None)),
                Some(GoBindingRole::Type | GoBindingRole::Ambiguous) => return None,
                None => {}
            }
            if indexed && !self.generic.get(name).is_some_and(Option::is_some) {
                return None;
            }
        } else if indexed {
            return None;
        }
        Some((head, false, arguments))
    }

    fn evidence(
        &self,
        mut node: Node<'_>,
        source: &[u8],
        owner: usize,
        bindings: &CallFileIndex<'_>,
    ) -> Option<TypeEvidence> {
        for _ in 0..2048 {
            return match node.kind() {
                "int_literal" => Some(TypeEvidence::named("int")),
                "float_literal" => Some(TypeEvidence::named("float64")),
                "interpreted_string_literal" | "raw_string_literal" => {
                    Some(TypeEvidence::named("string"))
                }
                "rune_literal" => Some(TypeEvidence::named("rune")),
                "true" | "false" => Some(TypeEvidence::named("bool")),
                "identifier" => {
                    let name = node.utf8_text(source).ok()?;
                    if bindings.go_binding_origin(name, node.start_byte())
                        != self.bodies.get(&owner).copied()
                    {
                        return None;
                    }
                    self.parameters.get(&(owner, name)).map(|ty| (*ty).clone())
                }
                "parenthesized_expression" => {
                    node = node.named_child(0)?;
                    continue;
                }
                _ => None,
            };
        }
        None
    }

    pub(crate) fn signature(
        &self,
        call: Node<'_>,
        source: &[u8],
        owner: usize,
        declaration: &Symbol,
        head: (Option<Node<'_>>, bool),
        bindings: &CallFileIndex<'_>,
    ) -> CallSignature {
        let (arguments, indirect) = head;
        let mut signature = CallSignature::default();
        let scope = declaration
            .callable_signature
            .as_deref()
            .map(|sig| {
                let mut scope = sig.owner_type_parameters.clone();
                scope.extend(sig.type_parameters.iter().cloned());
                scope
            })
            .unwrap_or_default();
        if !indirect {
            if let Some(arguments) = arguments {
                signature.type_arguments = Some(if arguments.kind() == "type_arguments" {
                    arguments
                        .named_children(&mut arguments.walk())
                        .filter_map(|ty| ty.utf8_text(source).ok())
                        .map(|ty| TypeEvidence::in_scope(ty, &scope))
                        .collect()
                } else {
                    arguments
                        .utf8_text(source)
                        .ok()
                        .map(|ty| vec![TypeEvidence::in_scope(ty, &scope)])
                        .unwrap_or_default()
                });
            }
        }
        if let Some(arguments) = call.child_by_field_name("arguments") {
            for argument in arguments.named_children(&mut arguments.walk()) {
                let spread = argument.kind() == "variadic_argument";
                let value = if spread {
                    argument.named_child(0).unwrap_or(argument)
                } else {
                    argument
                };
                signature.arguments.push(SignatureArgument {
                    ty: self.evidence(value, source, owner, bindings),
                    spread,
                    ..Default::default()
                });
            }
        } else if let Some(operand) = call.child_by_field_name("operand") {
            signature.arguments.push(SignatureArgument {
                ty: self.evidence(operand, source, owner, bindings),
                ..Default::default()
            });
        }
        signature
    }
}
