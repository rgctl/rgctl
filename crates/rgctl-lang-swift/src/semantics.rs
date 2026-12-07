//! Swift ownership and lexical-binding policy.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, LexicalCallTargets};
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = {
    let mut rules = LanguageSemantics::new("swift", CallNamespace::Values, true, observe_bindings);
    rules.version = 6;
    rules.signature_matcher = Some(|declaration, call| {
        rgctl_plugin_api::match_call(rgctl_plugin_api::SignatureDialect::Swift, declaration, call)
    });
    rules.lexical_scope = |kind| kind == "statements";
    rules
};

fn observe_bindings<'s>(node: Node<'_>, source: &'s [u8], targets: &mut LexicalCallTargets<'s>) {
    if !matches!(
        node.kind(),
        "if_statement" | "guard_statement" | "while_statement"
    ) {
        return;
    }
    let guard = node.kind() == "guard_statement";
    let mut condition_end = None;
    let mut success_end = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "else" if guard && condition_end.is_none() => condition_end = Some(child.start_byte()),
            "{" if !guard && condition_end.is_none() => condition_end = Some(child.start_byte()),
            "}" if !guard && success_end.is_none() => success_end = Some(child.end_byte()),
            _ => {}
        }
    }
    let Some(condition_end) = condition_end else {
        return;
    };
    let visible_end = if guard {
        condition_end
    } else {
        let Some(end) = success_end else { return };
        end
    };
    // Guard bindings survive the statement, but only within its lexical block.
    // Pinned Swift grammar places statements directly under `statements` (or
    // `source_file` for top-level code); no ancestor walk per invocation is needed.
    let after_guard_end = guard
        .then(|| node.parent())
        .flatten()
        .filter(|parent| matches!(parent.kind(), "statements" | "source_file"))
        .map(|parent| parent.end_byte());

    // `_if_let_binding` is hidden in tree-sitter-swift 0.7.4. Its mutability,
    // bound identifiers/patterns, equals sign, and initializer are direct children
    // of the control statement. Tuple pattern punctuation is flattened too.
    let mut clause = ConditionalBinding::default();
    let mut nesting = 0usize;
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            let child = cursor.node();
            if child.start_byte() >= condition_end {
                break;
            }
            let boundary = match child.kind() {
                "(" | "[" => {
                    nesting += 1;
                    false
                }
                ")" | "]" => {
                    nesting = nesting.saturating_sub(1);
                    false
                }
                "," => nesting == 0,
                _ => false,
            };
            if boundary {
                clause.record(
                    source,
                    targets,
                    visible_end,
                    node.end_byte(),
                    after_guard_end,
                );
                clause = ConditionalBinding::default();
            } else {
                clause.observe(
                    child,
                    cursor.field_name() == Some("bound_identifier"),
                    source,
                );
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
    clause.record(
        source,
        targets,
        visible_end,
        node.end_byte(),
        after_guard_end,
    );
}

#[derive(Default)]
struct ConditionalBinding<'tree> {
    names: Vec<Node<'tree>>,
    binding: bool,
    initializer: bool,
    activation: usize,
}

impl<'tree> ConditionalBinding<'tree> {
    fn observe(&mut self, child: Node<'tree>, bound_identifier: bool, source: &[u8]) {
        if child.kind() == "value_binding_pattern" {
            self.binding = child
                .child_by_field_name("mutability")
                .is_some_and(|mutability| {
                    matches!(mutability.utf8_text(source).ok(), Some("let" | "var"))
                });
            return;
        }
        if !self.binding {
            return;
        }
        if child.kind() == "=" {
            self.initializer = true;
            return;
        }
        if self.initializer {
            // The initializer uses the enclosing environment. Activate the new
            // value only after it finishes, before subsequent comma conditions.
            if child.kind() != "where_clause" {
                self.activation = child.end_byte();
            }
            return;
        }
        if bound_identifier && child.kind() == "simple_identifier" {
            self.names.push(child);
            self.activation = child.end_byte();
        } else if child.kind() == "pattern" {
            self.pattern(child);
            self.activation = child.end_byte();
        }
    }

    fn pattern(&mut self, pattern: Node<'tree>) {
        // Visit only binder patterns, never expression/type subtrees. Nested
        // tuples already have nested pattern nodes in the pinned grammar.
        let mut pending = vec![pattern];
        while let Some(node) = pending.pop() {
            if node.kind() == "simple_identifier" {
                self.names.push(node);
            } else if node.kind() == "pattern" {
                let mut cursor = node.walk();
                pending.extend(
                    node.named_children(&mut cursor)
                        .filter(|child| matches!(child.kind(), "pattern" | "simple_identifier")),
                );
            }
        }
    }

    fn record<'s>(
        &self,
        source: &'s [u8],
        targets: &mut LexicalCallTargets<'s>,
        visible_end: usize,
        after_guard_start: usize,
        after_guard_end: Option<usize>,
    ) {
        for &name in &self.names {
            // A name-sized declaration span cannot accidentally claim a nested
            // function in the success body as this value binding's declaration.
            targets.bind_value_in_range(name, name, source, self.activation, visible_end);
            if let Some(end) = after_guard_end {
                targets.bind_value_in_range(name, name, source, after_guard_start, end);
            }
        }
    }
}

use rgctl_plugin_api::{
    CallSignature, CallableSignature, SignatureArgument, SignatureParameter,
    SignatureTypeParameter, Symbol, TypeEvidence,
};
use std::collections::HashMap;

fn type_node(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "user_type"
            | "optional_type"
            | "array_type"
            | "dictionary_type"
            | "tuple_type"
            | "function_type"
            | "implicitly_unwrapped_optional_type"
            | "protocol_composition_type"
    )
}

pub(crate) fn callable_signature(
    node: Node<'_>,
    source: &[u8],
    symbol: &Symbol,
) -> CallableSignature {
    let owner = format!(
        "{}\u{1f}{}\u{1f}{}",
        symbol.location.file,
        symbol.qualified_name.as_deref().unwrap_or(&symbol.name),
        symbol.identity_discriminator.as_deref().unwrap_or("")
    );
    let mut signature = CallableSignature::default();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "type_parameters" {
            for parameter in child.named_children(&mut child.walk()) {
                if parameter.kind() != "type_parameter" {
                    continue;
                }
                if let Some(name) = parameter
                    .named_children(&mut parameter.walk())
                    .find(|child| child.kind() == "type_identifier")
                    .and_then(|child| child.utf8_text(source).ok())
                {
                    signature.type_parameters.push(SignatureTypeParameter {
                        name: name.into(),
                        owner: owner.clone().into(),
                        bounds: parameter
                            .child_by_field_name("name")
                            .and_then(|bound| bound.utf8_text(source).ok())
                            .map(|bound| bound.split('&').map(|part| part.trim().into()).collect())
                            .unwrap_or_default(),
                    });
                }
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "parameter" {
            let identifiers: Vec<_> = child
                .named_children(&mut child.walk())
                .filter(|child| child.kind() == "simple_identifier")
                .filter_map(|child| child.utf8_text(source).ok())
                .collect();
            let external = child
                .child_by_field_name("external_name")
                .and_then(|child| child.utf8_text(source).ok());
            let name = identifiers.last().copied();
            let label = external.or(name).filter(|name| *name != "_");
            let ty = child
                .named_children(&mut child.walk())
                .find(|child| type_node(*child))
                .and_then(|child| child.utf8_text(source).ok())
                .map(|ty| TypeEvidence::in_scope(ty, &signature.type_parameters));
            let text = child.utf8_text(source).unwrap_or("");
            signature.parameters.push(SignatureParameter {
                name: name.map(Into::into),
                label: label.map(Into::into),
                ty,
                optional: child
                    .children(&mut child.walk())
                    .any(|child| child.kind() == "="),
                variadic: text.contains("..."),
            });
        } else if type_node(child) {
            signature.return_type = child
                .utf8_text(source)
                .ok()
                .map(|ty| TypeEvidence::in_scope(ty, &signature.type_parameters));
        }
    }
    signature
}

pub(crate) struct Calls<'a> {
    parameters: HashMap<(usize, &'a str), &'a TypeEvidence>,
    origins: &'a HashMap<(usize, &'a str), (usize, usize)>,
    visibility: &'a rgctl_plugin_api::BindingVisibility<'a>,
}
impl<'a> Calls<'a> {
    pub(crate) fn new(
        symbols: &'a [Symbol],
        origins: &'a HashMap<(usize, &'a str), (usize, usize)>,
        visibility: &'a rgctl_plugin_api::BindingVisibility<'a>,
    ) -> Self {
        let mut parameters = HashMap::new();
        for (index, symbol) in symbols.iter().enumerate() {
            if let Some(signature) = &symbol.callable_signature {
                for parameter in &signature.parameters {
                    if let (Some(name), Some(ty)) =
                        (parameter.name.as_deref(), parameter.ty.as_ref())
                    {
                        parameters.insert((index, name), ty);
                    }
                }
            }
        }
        Self {
            parameters,
            origins,
            visibility,
        }
    }
    pub(crate) fn receiver_type(
        &self,
        node: Node<'_>,
        source: &[u8],
        owner: usize,
    ) -> Option<TypeEvidence> {
        self.evidence(node, source, owner)
    }
    fn evidence(&self, mut node: Node<'_>, source: &[u8], owner: usize) -> Option<TypeEvidence> {
        for _ in 0..32 {
            return match node.kind() {
                "integer_literal" => Some(TypeEvidence::named("Int")),
                "real_literal" => Some(TypeEvidence::named("Double")),
                "line_string_literal" | "multi_line_string_literal" => {
                    Some(TypeEvidence::named("String"))
                }
                "boolean_literal" => Some(TypeEvidence::named("Bool")),
                "simple_identifier" => {
                    let name = node.utf8_text(source).ok()?;
                    let binding = self.visibility.binding_at(name, node.start_byte())?;
                    if binding.identifier != self.origins.get(&(owner, name)).copied() {
                        return None;
                    }
                    self.parameters.get(&(owner, name)).map(|ty| (*ty).clone())
                }
                "tuple_expression" | "parenthesized_expression"
                    if node.named_child_count() == 1 =>
                {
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
        result_type: Option<TypeEvidence>,
    ) -> CallSignature {
        let mut signature = CallSignature {
            result_type,
            ..Default::default()
        };
        for suffix in call
            .named_children(&mut call.walk())
            .filter(|node| node.kind() == "call_suffix")
        {
            for arguments in suffix
                .named_children(&mut suffix.walk())
                .filter(|node| node.kind() == "value_arguments")
            {
                for argument in arguments
                    .named_children(&mut arguments.walk())
                    .filter(|node| node.kind() == "value_argument")
                {
                    let value = argument.child_by_field_name("value").or_else(|| {
                        argument.named_child(argument.named_child_count().checked_sub(1)?)
                    });
                    let name = argument
                        .child_by_field_name("name")
                        .and_then(|node| node.utf8_text(source).ok())
                        .map(Into::into);
                    signature.arguments.push(SignatureArgument {
                        name,
                        ty: value.and_then(|node| self.evidence(node, source, owner)),
                        spread: false,
                    });
                }
            }
        }
        signature
    }
}
