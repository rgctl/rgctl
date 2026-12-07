//! Go method sets and declared receiver evidence collected once per file.
use rgctl_plugin_api::{
    CallDispatch, CallFileIndex, CallSignature, DispatchKind, GoBindingRole, HeritageKind,
    Relation, RelationType, SourceLocation, Symbol, SymbolType,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
};
use tree_sitter::Node;

fn compact(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Parameter names do not participate in Go method contracts; results and
/// variadic markers do. This evidence never changes a declaration's node ID.
pub(crate) fn contract(node: Node<'_>, source: &[u8]) -> String {
    fn list(node: Node<'_>, source: &[u8], variadic: bool) -> Vec<String> {
        let mut result = Vec::new();
        for parameter in node.named_children(&mut node.walk()) {
            if !matches!(
                parameter.kind(),
                "parameter_declaration" | "variadic_parameter_declaration"
            ) {
                continue;
            }
            let Some(ty) = parameter
                .child_by_field_name("type")
                .and_then(|n| n.utf8_text(source).ok())
            else {
                continue;
            };
            let mut ty = compact(ty);
            if variadic && parameter.kind() == "variadic_parameter_declaration" {
                ty.insert_str(0, "...");
            }
            let count = parameter
                .children_by_field_name("name", &mut parameter.walk())
                .count()
                .max(1);
            result.extend((0..count).map(|_| ty.clone()));
        }
        result
    }
    let parameters = node
        .child_by_field_name("parameters")
        .map(|n| list(n, source, true))
        .unwrap_or_default();
    let returns = node
        .child_by_field_name("result")
        .map(|n| {
            if n.kind() == "parameter_list" {
                list(n, source, false)
            } else {
                n.utf8_text(source).ok().map(compact).into_iter().collect()
            }
        })
        .unwrap_or_default();
    format!("({})->({})", parameters.join(","), returns.join(","))
}

#[derive(Clone, Copy)]
struct TypeRef<'a> {
    name: &'a str,
    pointer: bool,
}
fn type_ref(raw: &str) -> Option<TypeRef<'_>> {
    let mut raw = raw.trim();
    let pointer = raw.starts_with('*');
    raw = raw.trim_start_matches('*').trim();
    raw = raw.split('[').next()?.trim();
    (!raw.is_empty()).then_some(TypeRef { name: raw, pointer })
}
struct Method<'a> {
    pointer: bool,
    contract: &'a str,
}
struct TypeFacts<'a> {
    qualified: Box<str>,
    origin: usize,
    interface: bool,
    fields: HashMap<&'a str, TypeRef<'a>>,
    embeds: Vec<TypeRef<'a>>,
    methods: HashMap<&'a str, Method<'a>>,
}
struct Receiver<'a> {
    ty: TypeRef<'a>,
    expression: bool,
    addressable: bool,
}

pub(crate) struct Dispatch<'a> {
    module: &'a str,
    types: HashMap<&'a str, TypeFacts<'a>>,
    order: Vec<&'a str>,
    bindings: HashMap<(usize, &'a str), TypeRef<'a>>,
    generic_types: HashMap<(usize, &'a str), Option<TypeRef<'a>>>,
    unknown_bindings: HashSet<(usize, &'a str)>,
    ambiguous_types: HashSet<&'a str>,
}
impl<'a> Dispatch<'a> {
    pub(crate) fn new(
        root: Node<'_>,
        source: &'a [u8],
        symbols: &'a [Symbol],
        module: &'a str,
    ) -> Self {
        let mut this = Self {
            module,
            types: HashMap::new(),
            order: Vec::new(),
            bindings: HashMap::new(),
            generic_types: HashMap::new(),
            unknown_bindings: HashSet::new(),
            ambiguous_types: HashSet::new(),
        };
        for symbol in symbols
            .iter()
            .filter(|s| matches!(s.symbol_type, SymbolType::Struct | SymbolType::Interface))
        {
            let name = symbol.name.as_str();
            let mut fields = HashMap::new();
            let mut embeds = Vec::new();
            for field in &symbol.fields {
                if let Some(ty) = field.field_type.as_deref().and_then(type_ref) {
                    fields.insert(field.name.as_str(), ty);
                    if field.visibility.as_deref() == Some("embedded") {
                        embeds.push(ty);
                    }
                }
            }
            if this.types.contains_key(name) {
                this.ambiguous_types.insert(name);
            } else {
                this.order.push(name);
            }
            this.types.insert(
                name,
                TypeFacts {
                    qualified: symbol
                        .qualified_name
                        .as_deref()
                        .map(Box::<str>::from)
                        .unwrap_or_else(|| {
                            if module.is_empty() {
                                name.into()
                            } else {
                                format!("{module}.{name}").into()
                            }
                        }),
                    origin: root.start_byte(),
                    interface: symbol.symbol_type == SymbolType::Interface,
                    fields,
                    embeds,
                    methods: HashMap::new(),
                },
            );
        }
        let returns: HashMap<_, _> = symbols
            .iter()
            .filter(|s| s.symbol_type == SymbolType::Function)
            .filter_map(|s| {
                s.return_type
                    .as_deref()
                    .and_then(type_ref)
                    .map(|ty| (s.name.as_str(), ty))
            })
            .collect();
        let mut pointer_methods = HashMap::new();
        let mut pending = vec![(root, None, 0usize)];
        while let Some((node, mut body, depth)) = pending.pop() {
            if depth >= 2048 {
                continue;
            }
            if matches!(
                node.kind(),
                "function_declaration" | "method_declaration" | "func_literal"
            ) {
                body = node.child_by_field_name("body").map(|n| n.start_byte());
                let mut generic = HashMap::new();
                if let Some(parameters) = node.child_by_field_name("type_parameters") {
                    for parameter in parameters.named_children(&mut parameters.walk()) {
                        let bound = parameter
                            .child_by_field_name("type")
                            .and_then(|ty| ty.utf8_text(source).ok())
                            .and_then(type_ref)
                            .filter(|ty| {
                                this.types.get(ty.name).is_some_and(|facts| facts.interface)
                            });
                        for name in parameter.children_by_field_name("name", &mut parameter.walk())
                        {
                            if let Ok(name) = name.utf8_text(source) {
                                generic.insert(name, bound);
                                this.generic_types.insert((node.start_byte(), name), bound);
                            }
                        }
                    }
                }

                if let Some(body) = body {
                    for field in ["receiver", "parameters"] {
                        if let Some(list) = node.child_by_field_name(field) {
                            for parameter in list.named_children(&mut list.walk()) {
                                let Some(ty) = parameter
                                    .child_by_field_name("type")
                                    .and_then(|n| n.utf8_text(source).ok())
                                    .and_then(type_ref)
                                else {
                                    continue;
                                };
                                for name in
                                    parameter.children_by_field_name("name", &mut parameter.walk())
                                {
                                    if let Ok(name) = name.utf8_text(source) {
                                        match generic.get(ty.name) {
                                            Some(Some(bound)) => {
                                                this.bindings.insert((body, name), *bound);
                                            }
                                            Some(None) => {
                                                this.unknown_bindings.insert((body, name));
                                            }
                                            None => {
                                                this.bindings.insert((body, name), ty);
                                            }
                                        }
                                    }
                                }
                                if field == "receiver" {
                                    pointer_methods.insert(node.start_byte(), ty.pointer);
                                }
                            }
                        }
                    }
                }
            }
            if node.kind() == "type_spec" {
                if let (Some(name), Some(ty)) = (
                    node.child_by_field_name("name")
                        .and_then(|n| n.utf8_text(source).ok()),
                    node.child_by_field_name("type"),
                ) {
                    if let Some(facts) = this.types.get_mut(name) {
                        facts.origin = if body.is_none() {
                            root.start_byte()
                        } else {
                            node.start_byte()
                        };
                    }
                    if ty.kind() == "interface_type" {
                        if let Some(facts) = this.types.get_mut(name) {
                            for element in ty
                                .named_children(&mut ty.walk())
                                .filter(|n| n.kind() != "method_elem" && n.kind() != "method_spec")
                            {
                                let raw = element.utf8_text(source).unwrap_or("").trim();
                                // Type unions and constraints are not named embedded interfaces.
                                if !raw.contains(['|', '~', '{'])
                                    && let Some(embed) = type_ref(raw)
                                {
                                    facts.embeds.push(embed);
                                }
                            }
                        }
                    }
                }
            }
            if matches!(node.kind(), "var_spec" | "short_var_declaration") {
                let explicit = node
                    .child_by_field_name("type")
                    .and_then(|n| n.utf8_text(source).ok())
                    .and_then(type_ref);
                let value = node
                    .child_by_field_name("value")
                    .or_else(|| node.child_by_field_name("right"))
                    .and_then(|n| n.named_child(0));
                let inferred = explicit
                    .or_else(|| value.and_then(|n| Self::initializer_type(n, source, &returns)));
                if let Some(ty) = inferred {
                    let origin = if body.is_none() {
                        root.start_byte()
                    } else {
                        node.end_byte()
                    };
                    if node.kind() == "var_spec" {
                        for name in node.children_by_field_name("name", &mut node.walk()) {
                            if let Ok(name) = name.utf8_text(source) {
                                this.bindings.insert((origin, name), ty);
                            }
                        }
                    } else if let Some(left) = node.child_by_field_name("left") {
                        for name in left
                            .named_children(&mut left.walk())
                            .filter(|n| n.kind() == "identifier")
                        {
                            if let Ok(name) = name.utf8_text(source) {
                                this.bindings.insert((origin, name), ty);
                            }
                        }
                    }
                }
            }
            pending.extend(
                node.named_children(&mut node.walk())
                    .map(|child| (child, body, depth + 1)),
            );
        }
        for symbol in symbols
            .iter()
            .filter(|s| s.symbol_type == SymbolType::Function)
        {
            let Some(owner) = symbol.dispatch_owner.as_deref().or_else(|| {
                symbol
                    .metadata
                    .get("receiver_type")
                    .and_then(|v| v.as_str())
            }) else {
                continue;
            };
            let Some(facts) = this.types.get_mut(owner) else {
                continue;
            };
            let Some(contract) = symbol.override_identity_str() else {
                continue;
            };
            let pointer = symbol
                .start_byte
                .and_then(|start| pointer_methods.get(&(start as usize)))
                .copied()
                .unwrap_or(false);
            facts
                .methods
                .insert(&symbol.name, Method { pointer, contract });
        }
        this
    }
    fn initializer_type(
        node: Node<'_>,
        source: &'a [u8],
        returns: &HashMap<&'a str, TypeRef<'a>>,
    ) -> Option<TypeRef<'a>> {
        let mut node = node;
        let mut pointer = false;
        for _ in 0..2048 {
            match node.kind() {
                "parenthesized_expression" => node = node.named_child(0)?,
                "unary_expression"
                    if node
                        .child_by_field_name("operator")?
                        .utf8_text(source)
                        .ok()?
                        == "&" =>
                {
                    pointer = true;
                    node = node.child_by_field_name("operand")?;
                }
                "composite_literal" => {
                    let mut ty =
                        type_ref(node.child_by_field_name("type")?.utf8_text(source).ok()?)?;
                    ty.pointer |= pointer;
                    return Some(ty);
                }
                "call_expression" => {
                    return returns
                        .get(
                            node.child_by_field_name("function")?
                                .utf8_text(source)
                                .ok()?,
                        )
                        .copied();
                }
                _ => return None,
            }
        }
        None
    }
    fn receiver(
        &self,
        mut node: Node<'_>,
        source: &'a [u8],
        bindings: &CallFileIndex<'_>,
    ) -> Option<Receiver<'a>> {
        let mut fields = Vec::new();
        let mut pointer = false;
        for _ in 0..2048 {
            match node.kind() {
                "parenthesized_expression" => node = node.named_child(0)?,
                "unary_expression"
                    if node
                        .child_by_field_name("operator")?
                        .utf8_text(source)
                        .ok()?
                        == "*" =>
                {
                    pointer = true;
                    node = node.child_by_field_name("operand")?;
                }
                "selector_expression" => {
                    fields.push(node.child_by_field_name("field")?.utf8_text(source).ok()?);
                    node = node.child_by_field_name("operand")?;
                }
                "identifier" | "type_identifier" => {
                    let name = node.utf8_text(source).ok()?;
                    let expression = bindings.go_binding_role(name, node.start_byte())
                        == Some(GoBindingRole::Type);
                    let origin = bindings.go_binding_origin(name, node.start_byte())?;
                    let mut ty = if expression {
                        if let Some(bound) = self.generic_types.get(&(origin, name)) {
                            (*bound)?
                        } else {
                            let facts = self.types.get(name)?;
                            if facts.origin != origin || self.ambiguous_types.contains(name) {
                                return None;
                            }
                            TypeRef { name, pointer }
                        }
                    } else {
                        *self.bindings.get(&(origin, name))?
                    };
                    if expression && !self.types.contains_key(ty.name) {
                        return None;
                    }
                    for field in fields.iter().rev() {
                        ty = *self.types.get(ty.name)?.fields.get(field)?;
                    }
                    return Some(Receiver {
                        ty,
                        expression,
                        addressable: !expression,
                    });
                }
                _ => return None,
            }
        }
        None
    }
    // Return all nearest paths. A duplicate promoted path remains ambiguous,
    // even when both paths reach the same source method.
    fn method_set(&self, root: TypeRef<'a>, name: &str, addressable: bool) -> Vec<&Method<'a>> {
        let mut layer = VecDeque::from([(root.name, root.pointer || addressable)]);
        let mut visited = HashSet::new();
        for _ in 0..2048 {
            if layer.is_empty() {
                return Vec::new();
            }
            let count = layer.len();
            let mut found = Vec::new();
            let mut next = VecDeque::new();
            for _ in 0..count {
                let Some((owner, pointer)) = layer.pop_front() else {
                    break;
                };
                let Some(facts) = self.types.get(owner) else {
                    continue;
                };
                if let Some(method) = facts.methods.get(name) {
                    if !method.pointer || pointer {
                        found.push(method);
                    } else {
                        return Vec::new();
                    }
                }
                if visited.insert((owner, pointer)) {
                    for embedded in &facts.embeds {
                        next.push_back((embedded.name, pointer || embedded.pointer));
                    }
                }
            }
            if !found.is_empty() {
                return found;
            }
            layer = next;
        }
        Vec::new()
    }
    pub(crate) fn annotate(
        &self,
        call: Node<'_>,
        source: &'a [u8],
        bindings: &CallFileIndex<'_>,
        signature: &mut CallSignature,
        relations: &mut [Relation],
    ) {
        let Some(function) = call.child_by_field_name("function") else {
            return;
        };
        if function.kind() != "selector_expression" {
            return;
        }
        let Some(operand) = function.child_by_field_name("operand") else {
            return;
        };
        let Some(receiver) = self.receiver(operand, source, bindings) else {
            // A known lexical type/value without receiver evidence must not
            // fall through to a globally same-spelled nominal declaration.
            let mut base = operand;
            for _ in 0..2048 {
                if matches!(base.kind(), "parenthesized_expression" | "unary_expression") {
                    if let Some(inner) = base
                        .child_by_field_name("operand")
                        .or_else(|| base.named_child(0))
                    {
                        base = inner;
                        continue;
                    }
                }
                break;
            }
            if let Ok(name) = base.utf8_text(source) {
                let origin = bindings.go_binding_origin(name, base.start_byte());
                let unknown = origin.is_some_and(|origin| {
                    self.unknown_bindings.contains(&(origin, name))
                        || self
                            .generic_types
                            .get(&(origin, name))
                            .is_some_and(Option::is_none)
                }) || self.ambiguous_types.contains(name);
                if unknown {
                    for relation in relations {
                        relation.indirect_call = true;
                        relation.dispatch = None;
                    }
                }
            }
            return;
        };
        let Some(name) = function
            .child_by_field_name("field")
            .and_then(|n| n.utf8_text(source).ok())
        else {
            return;
        };
        let available = self.method_set(receiver.ty, name, receiver.addressable);
        let qualified = self.qualified(receiver.ty.name);
        if available.is_empty()
            && self
                .types
                .get(receiver.ty.name)
                .is_some_and(|facts| facts.fields.contains_key(name))
        {
            signature.go_value_call = Some(Box::new(rgctl_plugin_api::GoValueCall {
                arity: (!signature.arguments.iter().any(|a| a.spread)
                    && signature.arguments.len() != 1)
                    .then_some(signature.arguments.len()),
                ..Default::default()
            }));
            for relation in relations {
                relation.indirect_call = true;
                relation.dispatch = None;
                relation.call_signature = Some(Box::new(signature.clone()));
            }
            return;
        }
        if receiver.expression && !signature.arguments.is_empty() {
            signature.arguments.remove(0);
        }
        for relation in relations {
            if relation.relation_type != RelationType::Calls {
                continue;
            }
            relation.to = format!("{}.{name}", receiver.ty.name);
            relation.to_qualified_hint = Some(format!("{}.{name}", receiver.ty.name));
            relation.to_type_hint = Some(receiver.ty.name.to_owned());
            relation.dispatch = Some(Box::new(CallDispatch {
                kind: DispatchKind::Receiver,
                owner: qualified.clone().into(),
                selector: None,
            }));
            relation.indirect_call = receiver.expression && available.is_empty();
            relation.call_signature = Some(Box::new(signature.clone()));
        }
    }
    pub(crate) fn emit_hierarchy(&self, path: &Path, relations: &mut Vec<Relation>) {
        let location = SourceLocation {
            file: path.to_string_lossy().into_owned(),
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 0,
        };
        let mut interface_contracts: Vec<(&'a str, Vec<(&'a str, &'a str)>)> = Vec::new();
        for &required_name in &self.order {
            if !self
                .types
                .get(required_name)
                .is_some_and(|facts| facts.interface)
            {
                continue;
            }
            let mut names = HashSet::new();
            let mut pending = vec![required_name];
            let mut seen = HashSet::new();
            let mut steps = 0usize;
            while let Some(owner) = pending.pop() {
                if steps >= 2048 {
                    break;
                }
                steps += 1;
                if !seen.insert(owner) {
                    continue;
                }
                if let Some(facts) = self.types.get(owner) {
                    names.extend(facts.methods.keys().copied());
                    pending.extend(facts.embeds.iter().map(|t| t.name));
                }
            }
            if names.is_empty() {
                continue;
            }
            let mut contracts = Vec::with_capacity(names.len());
            let mut valid = true;
            for method in names {
                let expected = self.method_set(
                    TypeRef {
                        name: required_name,
                        pointer: false,
                    },
                    method,
                    false,
                );
                if expected.len() != 1 {
                    valid = false;
                    break;
                }
                contracts.push((method, expected[0].contract));
            }
            if valid {
                interface_contracts.push((required_name, contracts));
            }
        }
        for name in &self.order {
            let Some(facts) = self.types.get(name) else {
                continue;
            };
            for embed in &facts.embeds {
                relations.push(Relation {
                    from: (*name).into(),
                    to: embed.name.into(),
                    relation_type: RelationType::Extends,
                    location: location.clone(),
                    heritage_kind: Some(if facts.interface {
                        HeritageKind::Interface
                    } else {
                        HeritageKind::Embedding
                    }),
                    to_qualified_hint: Some(self.qualified(embed.name)),
                    language: Some("go".into()),
                    ..Default::default()
                });
            }
            if facts.interface {
                continue;
            }
            for (required_name, required_contracts) in &interface_contracts {
                // Implements links nominal declarations: either T or *T can
                // supply the contract. Call eligibility is checked separately.
                let satisfied = required_contracts
                    .iter()
                    .all(|(method, expected_contract)| {
                        let actual = self.method_set(
                            TypeRef {
                                name,
                                pointer: true,
                            },
                            method,
                            false,
                        );
                        actual.len() == 1 && actual[0].contract == *expected_contract
                    });
                if satisfied {
                    relations.push(Relation {
                        from: (*name).into(),
                        to: (*required_name).into(),
                        relation_type: RelationType::Implements,
                        location: location.clone(),
                        heritage_kind: Some(HeritageKind::Interface),
                        to_qualified_hint: Some(self.qualified(required_name)),
                        language: Some("go".into()),
                        ..Default::default()
                    });
                }
            }
        }
    }
    fn qualified(&self, name: &str) -> String {
        if let Some(known) = self.types.get(name) {
            known.qualified.to_string()
        } else if self.module.is_empty() {
            name.into()
        } else {
            format!("{}.{}", self.module, name)
        }
    }
}

/// Set owner facts after the existing naming pass without rewriting stable QNames.
pub(crate) fn finalize_symbols(symbols: &mut [Symbol]) {
    for symbol in symbols {
        if symbol.symbol_type == SymbolType::Function
            && symbol.dispatch_owner.is_some()
            && let Some(owner) = symbol
                .qualified_name
                .as_deref()
                .and_then(|qn| qn.rsplit_once('.').map(|(owner, _)| owner))
        {
            symbol.dispatch_owner = Some(owner.into());
        }
    }
}
