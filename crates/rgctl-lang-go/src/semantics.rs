//! go ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = {
    let mut rules =
        LanguageSemantics::new("go", CallNamespace::Values, true, no_additional_bindings);
    rules.version = 11;
    rules.filename_sensitive_facts = true;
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
    // A package's default name is declared in another file. Keep a source
    // anchor for selectors whose qualifier is unknown at per-file extraction.
    default_import: Option<u32>,
}
impl<'a> Imports<'a> {
    pub(crate) fn new(symbols: &'a [Symbol]) -> Self {
        Self {
            index: ImportCallIndex::new(symbols),
            default_import: symbols.iter().find_map(|s| {
                let binding = s.import_binding.as_ref()?;
                if binding.aliased {
                    return None;
                }
                s.start_byte
            }),
        }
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
        let mut binding = Some(binding);
        let mut last_idx = None;
        for (i, relation) in relations.iter().enumerate() {
            if !relation.indirect_call {
                last_idx = Some(i);
            }
        }
        if let Some(last) = last_idx {
            for (i, relation) in relations.iter_mut().enumerate() {
                if !relation.indirect_call {
                    if i == last {
                        relation.import_call = binding.take().map(Box::new);
                    } else if let Some(b) = binding.as_ref() {
                        relation.import_call = Some(Box::new(b.clone()));
                    }
                }
            }
        }
    }
}

use rgctl_plugin_api::{
    CallSignature, CallableSignature, GoBindingRole, SignatureArgument, SignatureParameter,
    SignatureTypeParameter, TypeEvidence,
};
use rustc_hash::FxHashMap;

pub(crate) fn callable_signature(
    node: Node<'_>,
    source: &[u8],
    symbol: &Symbol,
) -> CallableSignature {
    let mut owner_cache: Option<Box<str>> = None;
    let mut owner_str = || -> Box<str> {
        owner_cache
            .get_or_insert_with(|| {
                format!(
                    "{}\u{1f}{}\u{1f}{}",
                    symbol.location.file,
                    symbol.qualified_name.as_deref().unwrap_or(&symbol.name),
                    symbol.identity_discriminator_str().unwrap_or("")
                )
                .into_boxed_str()
            })
            .clone()
    };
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
                        owner: owner_str(),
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
                                owner: owner_str(),
                                bounds: Vec::new(),
                            });
                    }
                }
            }
        }
    }
    let scope: Vec<SignatureTypeParameter> =
        if signature.owner_type_parameters.is_empty() && signature.type_parameters.is_empty() {
            Vec::new()
        } else {
            let mut s = signature.owner_type_parameters.clone();
            s.extend(signature.type_parameters.iter().cloned());
            s
        };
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
    for _ in 0..2048 {
        if node.kind() != "parenthesized_expression" {
            break;
        }
        let Some(inner) = node
            .named_children(&mut node.walk())
            .find(|child| child.kind() != "comment")
        else {
            break;
        };
        node = inner;
    }
    node
}

pub(crate) struct Calls<'a> {
    generic: FxHashMap<&'a str, Option<&'a Symbol>>,
    parameters: FxHashMap<(usize, &'a str), &'a TypeEvidence>,
    bodies: FxHashMap<usize, usize>,
}
impl<'a> Calls<'a> {
    pub(crate) fn new(symbols: &'a [Symbol], bodies: FxHashMap<usize, usize>) -> Self {
        let mut generic = FxHashMap::default();
        let mut parameters = FxHashMap::default();
        parameters.reserve(symbols.len());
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
                return Some((function.child_by_field_name("operand")?, true, None));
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
                _ => return None,
            };
            if !matches!(receiver.kind(), "identifier" | "package_identifier")
                || index
                    .go_binding_contains(receiver.utf8_text(source).ok()?, receiver.start_byte())
            {
                return None;
            }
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
                    node = node
                        .named_children(&mut node.walk())
                        .find(|child| child.kind() != "comment")?;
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
        if !indirect {
            if let Some(arguments) = arguments {
                let scope = declaration
                    .callable_signature
                    .as_deref()
                    .map(|sig| {
                        let mut scope = sig.owner_type_parameters.clone();
                        scope.extend(sig.type_parameters.iter().cloned());
                        scope
                    })
                    .unwrap_or_default();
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
