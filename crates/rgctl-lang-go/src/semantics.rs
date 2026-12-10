//! go ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = {
    let mut rules =
        LanguageSemantics::new("go", CallNamespace::Values, true, no_additional_bindings);
    rules.version = 13;
    rules.path_sensitive_facts = true;
    rules.dispatch_policy = rgctl_plugin_api::DispatchPolicy::EmbeddingPromotion;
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
    reflect_import: Option<u32>,
    // A package's default name is declared in another file. Keep a source
    // anchor for selectors whose qualifier is unknown at per-file extraction.
    default_import: Option<u32>,
}
impl<'a> Imports<'a> {
    pub(crate) fn new(symbols: &'a [Symbol]) -> Self {
        let mut reflect_import = None;
        let mut default_import = None;
        for symbol in symbols {
            let (Some(binding), Some(start)) = (&symbol.import_binding, symbol.start_byte) else {
                continue;
            };
            if reflect_import.is_none() && binding.module.as_deref() == Some("reflect") {
                reflect_import = Some(start);
            }
            if default_import.is_none() && !binding.explicit_alias {
                default_import = Some(start);
            }
            if reflect_import.is_some() && default_import.is_some() {
                break;
            }
        }
        Self {
            index: ImportCallIndex::new(symbols),
            reflect_import,
            default_import,
        }
    }

    pub(crate) fn is_reflect_package(
        &self,
        name: &str,
        at: usize,
        bindings: &CallFileIndex<'_>,
    ) -> bool {
        let Some(reflect) = self.reflect_import else {
            return false;
        };
        !bindings.go_binding_contains(name, at)
            && u32::try_from(at)
                .ok()
                .and_then(|at| self.index.select(name, Some("ValueOf"), at))
                .is_some_and(|import| !import.unresolved && import.binding_start == reflect)
    }

    pub(crate) fn has_reflect_package(&self) -> bool {
        self.reflect_import.is_some()
    }

    pub(crate) fn annotate(
        &self,
        function: Node<'_>,
        source: &[u8],
        index: &CallFileIndex<'_>,
        relations: &mut [Relation],
    ) {
        // The grammar represents an instantiated call with one value argument
        // as a conversion of a qualified type. The admitted package declaration
        // determines whether the selector names a callable or a conversion.
        let (receiver, member) = match function.kind() {
            "selector_expression" => ("operand", "field"),
            "qualified_type" => ("package", "name"),
            _ => return,
        };
        let Some(operand) = function.child_by_field_name(receiver) else {
            return;
        };
        if !matches!(operand.kind(), "identifier" | "package_identifier") {
            return;
        }
        let Ok(local) = operand.utf8_text(source) else {
            return;
        };
        if index.go_binding_contains(local, operand.start_byte()) {
            return;
        }
        let Some(member) = function
            .child_by_field_name(member)
            .and_then(|field| field.utf8_text(source).ok())
        else {
            return;
        };
        let Ok(at) = u32::try_from(function.start_byte()) else {
            return;
        };
        let binding = self.index.select(local, Some(member), at).or_else(|| {
            if !member.starts_with(char::is_uppercase) {
                return None;
            }
            Some(rgctl_plugin_api::ImportCall {
                binding_start: self.default_import?,
                local: local.into(),
                member: Some(member.into()),
                unresolved: false,
            })
        });
        let Some(mut binding) = binding else {
            return;
        };
        // Two imports can share a path suffix while their declared names differ.
        // Pass two resolves the actual qualifier in this file's imports.
        if self.default_import.is_some() {
            binding.unresolved = false;
        }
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
    let interface_parameters = (node.kind() == "method_elem")
        .then(|| {
            node.parent()?
                .parent()?
                .child_by_field_name("type_parameters")
        })
        .flatten();
    if let Some(parameters) = node
        .child_by_field_name("type_parameters")
        .or(interface_parameters)
    {
        let scope = if interface_parameters.is_some() {
            &mut signature.owner_type_parameters
        } else {
            &mut signature.type_parameters
        };
        for declaration in parameters.named_children(&mut parameters.walk()) {
            let bounds = declaration
                .child_by_field_name("type")
                .and_then(|bound| bound.utf8_text(source).ok())
                .map(|bound| vec![Box::<str>::from(bound)])
                .unwrap_or_default();
            for name in declaration.children_by_field_name("name", &mut declaration.walk()) {
                if let Ok(name) = name.utf8_text(source) {
                    scope.push(SignatureTypeParameter {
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

pub(crate) fn unparen(mut node: Node<'_>) -> Node<'_> {
    while node.kind() == "parenthesized_expression" {
        let Some(inner) = node.named_child(0) else {
            break;
        };
        node = inner;
    }
    node
}

pub(crate) fn returned_identifier(node: Node<'_>) -> Option<Node<'_>> {
    if node.child_by_field_name("result")?.kind() != "function_type" {
        return None;
    }
    let body = node.child_by_field_name("body")?;
    let list = body
        .named_children(&mut body.walk())
        .find(|n| n.kind() == "statement_list")?;
    let mut cursor = list.walk();
    let mut statements = list
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment");
    let ret = statements.next()?;
    if ret.kind() != "return_statement" || statements.next().is_some() {
        return None;
    }
    let values = ret.named_child(0)?;
    let value = unparen(values.named_child(0)?);
    (values.named_child_count() == 1 && value.kind() == "identifier").then_some(value)
}

pub(crate) struct Calls<'a> {
    generic: HashMap<&'a str, Option<&'a Symbol>>,
    parameters: HashMap<(usize, &'a str), &'a TypeEvidence>,
    bodies: HashMap<usize, usize>,
}
impl<'a> Calls<'a> {
    pub(crate) fn new(symbols: &'a [Symbol], bodies: HashMap<usize, usize>) -> Self {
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
        let function = unparen(if conversion {
            call.child_by_field_name("type")?
        } else {
            call.child_by_field_name("function")?
        });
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
            "call_expression" if !conversion => {
                // Preserve the outer invocation as a value call. The inner call
                // is visited independently with its own arguments and source site.
                return Some((function.child_by_field_name("function")?, true, None));
            }
            "unary_expression" if !conversion => {
                let mut operand = function;
                for _ in 0..2048 {
                    if operand.kind() != "unary_expression" {
                        return Some((operand, true, None));
                    }
                    operand = unparen(operand.child_by_field_name("operand")?);
                }
                return None;
            }
            "type_assertion_expression" if !conversion => {
                return Some((
                    unparen(function.child_by_field_name("operand")?),
                    true,
                    None,
                ));
            }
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
            if indexed && self.generic.get(name).is_some_and(Option::is_none) {
                return None;
            }
        } else if indexed {
            let receiver = match head.kind() {
                "qualified_type" => head.child_by_field_name("package")?,
                "selector_expression" => head.child_by_field_name("operand")?,
                "call_expression" if !conversion => return Some((head, true, None)),
                _ => return None,
            };
            if !matches!(receiver.kind(), "identifier" | "package_identifier")
                || index
                    .go_binding_contains(receiver.utf8_text(source).ok()?, receiver.start_byte())
            {
                return (!conversion).then_some((head, true, None));
            }
        }
        Some((head, false, arguments))
    }

    pub(crate) fn value_call(
        &self,
        call: Node<'_>,
        source: &[u8],
        bindings: &CallFileIndex<'_>,
        package: Option<&str>,
        indirect: bool,
    ) -> Option<rgctl_plugin_api::GoValueCall> {
        // The grammar can parse f[i](x) as a conversion. The resolved head
        // distinguishes indexing a value from instantiating a function or type.
        let may_return_multiple = |node| {
            matches!(
                unparen(node).kind(),
                "call_expression" | "type_conversion_expression"
            )
        };
        if call.kind() == "type_conversion_expression" {
            return indirect.then(|| rgctl_plugin_api::GoValueCall {
                arity: call
                    .child_by_field_name("operand")
                    .filter(|&arg| !may_return_multiple(arg))
                    .map(|_| 1),
                ..Default::default()
            });
        }
        let head = unparen(call.child_by_field_name("function")?);
        let mut factory = None;
        match head.kind() {
            "identifier" => {
                let name = head.utf8_text(source).ok()?;
                // In a well-typed Go call a value binding in callee position
                // has a callable type, including named types and captured aliases.
                if bindings.go_binding_role(name, head.start_byte()) != Some(GoBindingRole::Value) {
                    return None;
                }
            }
            // Reflection receives the target arguments in a slice. Its length
            // and even the method name may come entirely from runtime input.
            "selector_expression"
                if head
                    .child_by_field_name("field")
                    .and_then(|n| n.utf8_text(source).ok())
                    .is_some_and(|name| matches!(name, "Call" | "CallSlice")) =>
            {
                return Some(rgctl_plugin_api::GoValueCall::default());
            }
            "selector_expression"
                if unparen(head.child_by_field_name("operand")?).kind() == "call_expression" => {}
            "unary_expression" | "type_assertion_expression" | "func_literal" => {}
            "index_expression" => {
                let base = unparen(head.child_by_field_name("operand")?);
                if base.kind() == "identifier"
                    && !bindings
                        .go_binding_contains(base.utf8_text(source).ok()?, base.start_byte())
                {
                    return None;
                }
            }
            "call_expression" => {
                let producer = unparen(head.child_by_field_name("function")?);
                if producer.kind() == "identifier"
                    && let Ok(name) = producer.utf8_text(source)
                    && !bindings.go_binding_contains(name, producer.start_byte())
                    && let Some(package) = package
                {
                    factory = Some(format!("{package}.{name}").into_boxed_str());
                }
            }
            _ => return None,
        }
        let args = call.child_by_field_name("arguments")?;
        let mut count = 0;
        let mut expands = false;
        let mut call_argument = false;
        for argument in args
            .named_children(&mut args.walk())
            .filter(|n| !n.is_extra())
        {
            count += 1;
            expands |= argument.kind() == "variadic_argument";
            call_argument |= may_return_multiple(argument);
        }
        let arity = (!expands && !(count == 1 && call_argument)).then_some(count);
        Some(rgctl_plugin_api::GoValueCall {
            arity,
            factory,
            ..Default::default()
        })
    }

    pub(crate) fn possible_iterator(
        &self,
        expr: Node<'_>,
        source: &[u8],
        owner: usize,
        bindings: &CallFileIndex<'_>,
    ) -> bool {
        let expr = unparen(expr);
        if matches!(
            expr.kind(),
            "int_literal"
                | "interpreted_string_literal"
                | "raw_string_literal"
                | "composite_literal"
        ) {
            return false;
        }
        self.evidence(expr, source, owner, bindings)
            .is_none_or(|ty| {
                let s = ty.spelling.trim_start();
                !s.starts_with(['[', '*'])
                    && !s.starts_with("map[")
                    && !s.starts_with("chan ")
                    && !s.starts_with("<-chan ")
                    && !matches!(
                        s,
                        "string"
                            | "int"
                            | "int8"
                            | "int16"
                            | "int32"
                            | "int64"
                            | "uint"
                            | "uint8"
                            | "uint16"
                            | "uint32"
                            | "uint64"
                            | "uintptr"
                            | "rune"
                            | "byte"
                    )
            })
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
