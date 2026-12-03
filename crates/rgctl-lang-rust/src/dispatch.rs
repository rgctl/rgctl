//! Rust source dispatch facts; declaration identities remain owned by the identity helper.
use rgctl_plugin_api::{
    BindingVisibility, CallBinding, CallDispatch, DispatchKind, Relation, RelationType, Symbol,
    SymbolType,
};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

const MAX_DEPTH: usize = 2048;
enum Receiver {
    Generic(Vec<Box<str>>),
    Concrete(Box<str>),
    Unknown,
}
struct ExactTarget {
    qualified: Box<str>,
    identity: Box<str>,
}
struct CallableScope {
    parameters: HashMap<Box<str>, Vec<Box<str>>>,
}
#[derive(Default)]
pub(crate) struct DispatchIndex<'source> {
    types: HashSet<Box<str>>,
    type_visibility: Option<rgctl_plugin_api::BindingVisibility<'source>>,
    declared_types: HashMap<(usize, usize), Option<Box<str>>>,
    generic_tokens: HashSet<(usize, usize)>,
    value_types: HashMap<(usize, usize), (Box<str>, usize)>,
    scopes: HashMap<u32, CallableScope>,
    inherent: HashMap<Box<str>, HashMap<Box<str>, Option<ExactTarget>>>,
    methods: HashMap<Box<str>, HashSet<Box<str>>>,
}
impl<'source> DispatchIndex<'source> {
    pub(crate) fn new(root: Node<'_>, source: &'source [u8], symbols: &mut [Symbol]) -> Self {
        let mut index = Self::default();
        for symbol in symbols.iter().filter(|symbol| {
            matches!(
                symbol.symbol_type,
                SymbolType::Struct | SymbolType::Enum | SymbolType::Interface | SymbolType::Class
            )
        }) {
            let qualified = symbol.qualified_name.as_deref().unwrap_or(&symbol.name);
            index.types.insert(qualified.into());
        }
        for symbol in symbols.iter_mut().filter(|symbol| {
            matches!(
                symbol.symbol_type,
                SymbolType::Function | SymbolType::Method
            )
        }) {
            let Some((owner, _)) = symbol
                .qualified_name
                .as_deref()
                .and_then(|name| name.rsplit_once("::"))
            else {
                continue;
            };
            if let Some(owner) = index.types.get(owner) {
                symbol.dispatch_owner = Some(owner.clone());
            }
        }
        for symbol in symbols.iter_mut() {
            let owner = symbol
                .override_owner_str()
                .filter(|owner| *owner != "<inherent>")
                .and_then(|owner| index.resolve_type(owner, symbol));
            if let Some(owner) = owner {
                symbol.override_owner = Some(owner);
            }
        }
        for symbol in symbols
            .iter()
            .filter(|symbol| symbol.override_owner_str() == Some("<inherent>"))
        {
            if let Some(owner) = symbol.dispatch_owner.as_deref() {
                let target = ExactTarget {
                    qualified: symbol
                        .qualified_name
                        .as_deref()
                        .unwrap_or(&symbol.name)
                        .into(),
                    identity: symbol.identity_discriminator_str().unwrap_or("").into(),
                };
                index
                    .inherent
                    .entry(owner.into())
                    .or_default()
                    .entry(symbol.name.as_str().into())
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some(target));
            }
        }
        for symbol in symbols.iter() {
            if let Some(owner) = symbol.dispatch_owner.as_deref() {
                index
                    .methods
                    .entry(owner.into())
                    .or_default()
                    .insert(symbol.name.as_str().into());
            }
        }
        let callables: HashMap<_, _> = symbols
            .iter()
            .filter(|symbol| {
                matches!(
                    symbol.symbol_type,
                    SymbolType::Function | SymbolType::Method
                )
            })
            .filter_map(|symbol| symbol.start_byte.map(|at| (at, symbol)))
            .collect();
        let declarations: HashMap<_, _> = symbols
            .iter()
            .filter(|symbol| {
                matches!(
                    symbol.symbol_type,
                    SymbolType::Struct
                        | SymbolType::Enum
                        | SymbolType::Interface
                        | SymbolType::Class
                        | SymbolType::TypeAlias
                )
            })
            .filter_map(|symbol| {
                symbol.start_byte.map(|start| {
                    (
                        start,
                        if symbol.symbol_type == SymbolType::TypeAlias {
                            None
                        } else {
                            Some(Box::<str>::from(
                                symbol.qualified_name.as_deref().unwrap_or(&symbol.name),
                            ))
                        },
                    )
                })
            })
            .collect();
        // This collector is fed only type-namespace binders, never ordinary values.
        let mut binders = rgctl_plugin_api::LexicalCallTargets::new("rust");
        let mut containers: Vec<(usize, usize)> = Vec::new();
        let mut stack = vec![(root, 0usize)];
        while let Some((node, depth)) = stack.pop() {
            if depth >= MAX_DEPTH {
                continue;
            }
            while containers
                .last()
                .is_some_and(|(start, end)| node.start_byte() < *start || node.end_byte() > *end)
            {
                containers.pop();
            }
            if matches!(node.kind(), "source_file" | "block" | "declaration_list") {
                containers.push((node.start_byte(), node.end_byte()));
            }
            if matches!(
                node.kind(),
                "struct_item" | "enum_item" | "trait_item" | "type_item"
            ) {
                if let Some(name) = node.child_by_field_name("name")
                    && let Some((start, end)) = containers.last().copied()
                {
                    let target = u32::try_from(node.start_byte())
                        .ok()
                        .and_then(|start| declarations.get(&start))
                        .cloned()
                        .flatten();
                    index
                        .declared_types
                        .insert((name.start_byte(), name.end_byte()), target);
                    binders.bind_value_in_range(name, node, source, start, end);
                }
            } else if node.kind() == "type_parameter"
                && let Some(name) = node.child_by_field_name("name")
                && let Some(owner) = node.parent().and_then(|list| list.parent())
            {
                index
                    .generic_tokens
                    .insert((name.start_byte(), name.end_byte()));
                binders.bind_value_in_range(
                    name,
                    node,
                    source,
                    owner.start_byte(),
                    owner.end_byte(),
                );
            }
            if matches!(node.kind(), "parameter" | "let_declaration")
                && let Some(pattern) = node.child_by_field_name("pattern")
                && let Some(identifier) = Self::plain_binding(pattern)
            {
                let ty = node.child_by_field_name("type").or_else(|| {
                    node.child_by_field_name("value")
                        .filter(|value| value.kind() == "struct_expression")
                        .and_then(|value| value.child_by_field_name("name"))
                });
                if let Some(ty) = ty.and_then(Self::receiver_type_node)
                    && let Ok(spelling) = ty.utf8_text(source)
                {
                    index.value_types.insert(
                        (identifier.start_byte(), identifier.end_byte()),
                        (spelling.into(), ty.start_byte()),
                    );
                }
            }
            if matches!(node.kind(), "function_item" | "function_signature_item") {
                if let Some(symbol) = u32::try_from(node.start_byte())
                    .ok()
                    .and_then(|at| callables.get(&at))
                {
                    let mut parameters = HashMap::new();
                    if let Some(owner) = node
                        .parent()
                        .and_then(|parent| {
                            (parent.kind() == "declaration_list")
                                .then(|| parent.parent())
                                .flatten()
                        })
                        .filter(|owner| matches!(owner.kind(), "impl_item" | "trait_item"))
                    {
                        index.collect_parameters(owner, source, symbol, &mut parameters);
                    }
                    index.collect_parameters(node, source, symbol, &mut parameters);
                    for bounds in parameters.values_mut() {
                        bounds.sort_unstable();
                        bounds.dedup();
                    }
                    if !parameters.is_empty()
                        && let Some(start) = symbol.start_byte
                    {
                        index.scopes.insert(start, CallableScope { parameters });
                    }
                }
            }
            for child in node.named_children(&mut node.walk()) {
                stack.push((child, depth + 1));
            }
        }
        index.type_visibility = Some(binders.value_visibility());
        index
    }

    fn collect_parameters(
        &self,
        node: Node<'_>,
        source: &[u8],
        from: &Symbol,
        result: &mut HashMap<Box<str>, Vec<Box<str>>>,
    ) {
        if let Some(parameters) = node.child_by_field_name("type_parameters") {
            for parameter in parameters
                .named_children(&mut parameters.walk())
                .filter(|parameter| parameter.kind() == "type_parameter")
            {
                let Some(name) = parameter
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(source).ok())
                else {
                    continue;
                };
                let bounds = parameter
                    .child_by_field_name("bounds")
                    .map(|bounds| self.bounds(bounds, source, from))
                    .unwrap_or_default();
                result.insert(name.into(), bounds);
            }
        }
        for clause in node
            .named_children(&mut node.walk())
            .filter(|child| child.kind() == "where_clause")
        {
            for predicate in clause
                .named_children(&mut clause.walk())
                .filter(|child| child.kind() == "where_predicate")
            {
                let Some(name) = predicate
                    .child_by_field_name("left")
                    .and_then(|name| name.utf8_text(source).ok())
                else {
                    continue;
                };
                if let Some(bounds) = predicate.child_by_field_name("bounds") {
                    if let Some(declared) = result.get_mut(name) {
                        declared.extend(self.bounds(bounds, source, from));
                    }
                }
            }
        }
    }
    fn bounds(&self, bounds: Node<'_>, source: &[u8], from: &Symbol) -> Vec<Box<str>> {
        bounds
            .named_children(&mut bounds.walk())
            .filter_map(|bound| {
                let spelling = bound.utf8_text(source).ok()?;
                self.resolve_type(spelling, from)
            })
            .collect()
    }
    fn resolve_type(&self, spelling: &str, from: &Symbol) -> Option<Box<str>> {
        let spelling = spelling.trim();
        if spelling == "Self" {
            return from.dispatch_owner.clone();
        }
        if let Some(rooted) = spelling.strip_prefix("crate::") {
            return self.types.get(rooted).cloned();
        }
        let raw = spelling.trim_start_matches("::");
        let mut prefix = from
            .qualified_name
            .as_deref()
            .and_then(|name| name.rsplit_once("::"))
            .map(|(owner, _)| owner)
            .unwrap_or("");
        while !prefix.is_empty() {
            let candidate = format!("{prefix}::{raw}");
            if let Some(target) = self.types.get(candidate.as_str()) {
                return Some(target.clone());
            }
            prefix = prefix
                .rsplit_once("::")
                .map(|(parent, _)| parent)
                .unwrap_or("");
        }
        self.types.get(raw).cloned()
    }
    fn receiver_type(&self, spelling: &str, from: &Symbol, at: usize) -> Receiver {
        if let Some(binding) = self
            .type_visibility
            .as_ref()
            .and_then(|visibility| visibility.binding_at(spelling, at))
            && let Some(token) = binding.identifier
        {
            if self.generic_tokens.contains(&token) {
                return Receiver::Generic(
                    from.start_byte
                        .and_then(|start| self.scopes.get(&start))
                        .and_then(|scope| scope.parameters.get(spelling))
                        .cloned()
                        .unwrap_or_default(),
                );
            }
            if let Some(declared) = self.declared_types.get(&token) {
                return declared
                    .clone()
                    .map(Receiver::Concrete)
                    .unwrap_or(Receiver::Unknown);
            }
        }
        self.resolve_type(spelling, from)
            .map(Receiver::Concrete)
            .unwrap_or(Receiver::Unknown)
    }

    fn plain_binding(mut pattern: Node<'_>) -> Option<Node<'_>> {
        for _ in 0..MAX_DEPTH {
            match pattern.kind() {
                "identifier" => return Some(pattern),
                "mut_pattern" | "ref_pattern" | "reference_pattern" => {
                    pattern = pattern.named_child(0)?;
                }
                _ => return None,
            }
        }
        None
    }

    fn receiver_type_node(mut ty: Node<'_>) -> Option<Node<'_>> {
        for _ in 0..MAX_DEPTH {
            if matches!(ty.kind(), "reference_type" | "generic_type") {
                ty = ty.child_by_field_name("type")?;
            } else {
                return Some(ty);
            }
        }
        None
    }

    pub(crate) fn call_binding(call: Node<'_>) -> CallBinding {
        let Some(mut function) = call.child_by_field_name("function") else {
            return CallBinding::Named;
        };
        for _ in 0..MAX_DEPTH {
            if function.kind() != "generic_function" {
                return if function.kind() == "field_expression" {
                    CallBinding::Receiver
                } else {
                    CallBinding::Named
                };
            }
            let Some(inner) = function.child_by_field_name("function") else {
                break;
            };
            function = inner;
        }
        CallBinding::Unresolved
    }

    fn annotate_dot(
        &self,
        function: Node<'_>,
        source: &[u8],
        from: &Symbol,
        visibility: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        let Some(method) = function
            .child_by_field_name("field")
            .and_then(|field| field.utf8_text(source).ok())
        else {
            return;
        };
        let receiver = function.child_by_field_name("value").and_then(|value| {
            let spelling = value.utf8_text(source).ok()?;
            if value.kind() == "self" {
                return from.dispatch_owner.clone().map(Receiver::Concrete);
            }
            if value.kind() != "identifier" {
                return None;
            }
            let binding = visibility.binding_at(spelling, function.start_byte())?;
            // Bound-but-untyped locals deliberately mask outer parameter types.
            let token = binding.identifier?;
            let (ty, at) = self.value_types.get(&token)?;
            Some(self.receiver_type(ty, from, *at))
        });
        let owner = match receiver {
            Some(Receiver::Concrete(owner)) => Some(owner),
            Some(Receiver::Generic(bounds)) => {
                let mut targets = bounds.into_iter().filter(|owner| {
                    self.methods
                        .get(owner.as_ref())
                        .is_some_and(|methods| methods.contains(method))
                });
                let first = targets.next();
                if targets.next().is_none() {
                    first
                } else {
                    None
                }
            }
            _ => None,
        };
        for relation in relations
            .iter_mut()
            .filter(|relation| relation.relation_type == RelationType::Calls)
        {
            relation.call_binding = CallBinding::Receiver;
            relation.to = method.into();
            relation.to_identity_discriminator = None;
            relation.to_qualified_hint = None;
            relation.lexical_callable_target = false;
            relation.inferred_callable_owner = false;
            relation.indirect_call = false;
            relation.dispatch = owner.as_ref().map(|owner| {
                Box::new(CallDispatch {
                    kind: DispatchKind::Receiver,
                    owner: owner.clone(),
                    selector: None,
                })
            });
        }
    }

    pub(crate) fn annotate(
        &self,
        call: Node<'_>,
        source: &[u8],
        from: &Symbol,
        visibility: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        let Some(mut function) = call.child_by_field_name("function") else {
            return;
        };
        for _ in 0..MAX_DEPTH {
            if function.kind() != "generic_function" {
                break;
            }
            let Some(inner) = function.child_by_field_name("function") else {
                return;
            };
            function = inner;
        }
        if function.kind() == "field_expression" {
            self.annotate_dot(function, source, from, visibility, relations);
            return;
        }
        if function.kind() != "scoped_identifier" {
            return;
        }
        let Some(path) = function.child_by_field_name("path") else {
            return;
        };
        let Some(method) = function
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(source).ok())
        else {
            return;
        };
        let qualified = if path.kind() == "bracketed_type" {
            path.named_child(0)
                .filter(|child| child.kind() == "qualified_type")
        } else {
            None
        };
        if let Some(qualified) = qualified {
            let Some(receiver) = qualified
                .child_by_field_name("type")
                .and_then(|node| node.utf8_text(source).ok())
            else {
                return;
            };
            let Some(selector) = qualified
                .child_by_field_name("alias")
                .and_then(|node| node.utf8_text(source).ok())
                .and_then(|name| self.resolve_type(name, from))
            else {
                return;
            };
            let dispatch = match self.receiver_type(receiver, from, call.start_byte()) {
                Receiver::Generic(bounds) => {
                    if !bounds.contains(&selector) {
                        Self::unresolved(relations);
                        return;
                    }
                    CallDispatch {
                        kind: DispatchKind::Receiver,
                        owner: selector,
                        selector: None,
                    }
                }
                Receiver::Concrete(owner) => CallDispatch {
                    kind: DispatchKind::TraitImplementation,
                    owner,
                    selector: Some(selector),
                },
                Receiver::Unknown => {
                    Self::unresolved(relations);
                    return;
                }
            };
            for relation in relations
                .iter_mut()
                .filter(|relation| relation.relation_type == RelationType::Calls)
            {
                relation.to = method.into();
                relation.dispatch = Some(Box::new(dispatch.clone()));
                relation.indirect_call = false;
                relation.to_identity_discriminator = None;
                relation.to_type_hint = None;
                relation.to_qualified_hint = None;
                relation.inferred_callable_owner = false;
            }
        } else {
            let Some(spelling) = path.utf8_text(source).ok() else {
                return;
            };
            let receiver = self.receiver_type(spelling, from, call.start_byte());
            if let Receiver::Generic(bounds) = &receiver {
                let mut targets = bounds.iter().filter(|owner| {
                    self.methods
                        .get(owner.as_ref())
                        .is_some_and(|names| names.contains(method))
                });
                let target = targets.next();
                if targets.next().is_some() || target.is_none() {
                    Self::unresolved(relations);
                    return;
                }
                if let Some(target) = target {
                    for relation in relations
                        .iter_mut()
                        .filter(|relation| relation.relation_type == RelationType::Calls)
                    {
                        relation.to = method.into();
                        relation.to_qualified_hint = None;
                        relation.to_type_hint = None;
                        relation.to_identity_discriminator = None;
                        relation.indirect_call = false;
                        relation.dispatch = Some(Box::new(CallDispatch {
                            kind: DispatchKind::Receiver,
                            owner: target.clone(),
                            selector: None,
                        }));
                    }
                }
                return;
            }
            if let Receiver::Concrete(receiver) = receiver {
                if let Some(Some(target)) = self
                    .inherent
                    .get(receiver.as_ref())
                    .and_then(|methods| methods.get(method))
                {
                    for relation in relations
                        .iter_mut()
                        .filter(|relation| relation.relation_type == RelationType::Calls)
                    {
                        relation.to_qualified_hint = Some(target.qualified.to_string());
                        relation.to_identity_discriminator = Some(target.identity.clone());
                        relation.inferred_callable_owner = false;
                        relation.indirect_call = false;
                    }
                }
            }
        }
    }
    fn unresolved(relations: &mut [Relation]) {
        for relation in relations
            .iter_mut()
            .filter(|relation| relation.relation_type == RelationType::Calls)
        {
            relation.to_qualified_hint = None;
            relation.to_type_hint = None;
            relation.to_identity_discriminator = None;
            relation.dispatch = None;
            relation.indirect_call = true;
        }
    }
}
