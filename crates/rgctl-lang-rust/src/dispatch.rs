//! Rust source dispatch facts; declaration identities remain owned by the identity helper.
use rgctl_plugin_api::{
    BindingVisibility, CallBinding, CallDispatch, DispatchKind, ReceiverTypeLookup, Relation,
    RelationType, Symbol, SymbolType,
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
type StructFieldMap = HashMap<Box<str>, (Box<str>, usize)>;

#[derive(Default)]
pub(crate) struct DispatchIndex<'source> {
    types: HashSet<Box<str>>,
    import_targets: HashMap<Box<str>, Box<str>>,
    type_visibility: Option<rgctl_plugin_api::BindingVisibility<'source>>,
    declared_types: HashMap<(usize, usize), Option<Box<str>>>,
    generic_tokens: HashSet<(usize, usize)>,
    value_types: HashMap<(usize, usize), (Box<str>, usize)>,
    scopes: HashMap<u32, CallableScope>,
    inherent: HashMap<Box<str>, HashMap<Box<str>, Option<ExactTarget>>>,
    methods: HashMap<Box<str>, HashSet<Box<str>>>,
    /// Declared struct fields in this file: `struct_qn -> field_name -> (type_spelling, ty_start_byte)`.
    struct_fields: HashMap<Box<str>, StructFieldMap>,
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
        for symbol in symbols.iter() {
            if let Some(binding) = &symbol.import_binding
                && !binding.local.is_empty()
                && binding.local.as_ref() != "*"
                && !binding.target.is_empty()
            {
                index
                    .import_targets
                    .entry(binding.local.clone())
                    .or_insert_with(|| binding.target.clone());
            }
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
                        .insert((name.start_byte(), name.end_byte()), target.clone());
                    binders.bind_value_in_range(name, node, source, start, end);
                    if node.kind() == "struct_item"
                        && let Some(owner_qn) = target
                        && let Some(body) = node.child_by_field_name("body")
                        && body.kind() == "field_declaration_list"
                    {
                        let mut fc = body.walk();
                        for field_node in body.named_children(&mut fc) {
                            if field_node.kind() != "field_declaration" {
                                continue;
                            }
                            let Some(fname) = field_node
                                .child_by_field_name("name")
                                .and_then(|n| n.utf8_text(source).ok())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            else {
                                continue;
                            };
                            let Some(fty) = field_node
                                .child_by_field_name("type")
                                .and_then(|ty| Self::field_receiver_type_node(ty, source))
                            else {
                                continue;
                            };
                            let Ok(spelling) = fty.utf8_text(source) else {
                                continue;
                            };
                            let spelling = spelling.trim();
                            if !spelling.is_empty() {
                                index
                                    .struct_fields
                                    .entry(owner_qn.clone())
                                    .or_default()
                                    .insert(fname.into(), (spelling.into(), fty.start_byte()));
                            }
                        }
                    }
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
                let explicit = node
                    .child_by_field_name("type")
                    .and_then(Self::receiver_type_node)
                    .and_then(|ty| ty.utf8_text(source).ok().map(|s| (s, ty.start_byte())));
                let inferred = explicit.or_else(|| {
                    node.child_by_field_name("value")
                        .and_then(|val| Self::infer_expr_type_spelling(val, source))
                });
                if let Some((spelling, at)) = inferred {
                    index.value_types.insert(
                        (identifier.start_byte(), identifier.end_byte()),
                        (spelling.into(), at),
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

    /// Unwrap references and transparent `Deref` smart pointers (`Box<T>`, `Arc<T>`, `Rc<T>`,
    /// `Pin<T>`) for struct-field receiver resolution, then strip remaining generic arguments.
    fn field_receiver_type_node<'a>(mut ty: Node<'a>, source: &[u8]) -> Option<Node<'a>> {
        for _ in 0..MAX_DEPTH {
            match ty.kind() {
                "reference_type" => {
                    ty = ty.child_by_field_name("type")?;
                }
                "generic_type" => {
                    let outer = ty.child_by_field_name("type")?;
                    let outer_text = outer.utf8_text(source).ok().map(str::trim).unwrap_or("");
                    let outer_tail = outer_text.rsplit("::").next().unwrap_or(outer_text);
                    if matches!(outer_tail, "Box" | "Arc" | "Rc" | "Pin")
                        && let Some(args) = ty.child_by_field_name("type_arguments")
                    {
                        let mut c = args.walk();
                        let inner = args
                            .named_children(&mut c)
                            .find(|ch| ch.kind() != "lifetime");
                        if let Some(inner) = inner {
                            ty = inner;
                            continue;
                        }
                    }
                    ty = outer;
                }
                "dynamic_type" => {
                    let mut c = ty.walk();
                    let inner = ty.named_children(&mut c).next()?;
                    ty = inner;
                }
                _ => return Some(ty),
            }
        }
        None
    }

    /// Iteratively infer the receiver type spelling of a Rust expression:
    /// - `struct_expression`: `Foo { ... }` -> `Foo`
    /// - associated constructor/factory calls: `Foo::new(...)`, `pkg::Foo::build(...)` -> `Foo` / `pkg::Foo`
    /// - fluent builder / passthrough chains: `Foo::new().with_x().unwrap()` -> `Foo`
    /// - wrappers: `expr?`, `expr.await`, `&expr`, `(expr)`
    fn infer_expr_type_spelling<'a>(
        mut expr: Node<'_>,
        source: &'a [u8],
    ) -> Option<(&'a str, usize)> {
        for _ in 0..MAX_DEPTH {
            match expr.kind() {
                "try_expression" | "await_expression" | "parenthesized_expression" => {
                    expr = expr.named_child(0)?;
                }
                "reference_expression" => {
                    expr = expr
                        .child_by_field_name("value")
                        .or_else(|| expr.named_child(0))?;
                }
                "struct_expression" => {
                    let name = expr.child_by_field_name("name")?;
                    let ty = Self::receiver_type_node(name)?;
                    let spelling = ty.utf8_text(source).ok()?.trim();
                    return (!spelling.is_empty()).then_some((spelling, ty.start_byte()));
                }
                "call_expression" => {
                    let mut func = expr.child_by_field_name("function")?;
                    for _ in 0..32 {
                        if func.kind() != "generic_function" {
                            break;
                        }
                        func = func.child_by_field_name("function")?;
                    }
                    match func.kind() {
                        "scoped_identifier" => {
                            let path = func.child_by_field_name("path")?;
                            let method = func
                                .child_by_field_name("name")
                                .and_then(|n| n.utf8_text(source).ok())?;
                            if !is_rust_constructor_method(method) {
                                return None;
                            }
                            let raw_path = path.utf8_text(source).ok()?.trim();
                            let tail = raw_path.rsplit("::").next().unwrap_or(raw_path);
                            if tail.starts_with(|c: char| c.is_ascii_uppercase()) {
                                return Some((raw_path, path.start_byte()));
                            }
                            return None;
                        }
                        "field_expression" => {
                            let field = func
                                .child_by_field_name("field")
                                .and_then(|n| n.utf8_text(source).ok())?;
                            if !is_rust_fluent_passthrough(field) {
                                return None;
                            }
                            expr = func.child_by_field_name("value")?;
                        }
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
        None
    }

    fn external_receiver_lookup(&self, spelling: &str, at: usize) -> Option<ReceiverTypeLookup> {
        let spelling = spelling.trim();
        if spelling.is_empty() || spelling == "Self" {
            return None;
        }
        // Do not override a local type alias declaration (explicitly mapped to None).
        if let Some(binding) = self
            .type_visibility
            .as_ref()
            .and_then(|visibility| visibility.binding_at(spelling, at))
            && let Some(token) = binding.identifier
            && self.declared_types.contains_key(&token)
        {
            return None;
        }
        let tail = spelling.rsplit("::").next().unwrap_or(spelling);
        if !tail.starts_with(|c: char| c.is_ascii_uppercase()) || is_rust_stdlib_type(tail) {
            return None;
        }
        let mut scopes: Vec<Vec<Box<str>>> = Vec::new();
        if let Some((head, rest)) = spelling.split_once("::") {
            if let Some(rooted) = spelling.strip_prefix("crate::") {
                // Keep `crate::...` first so Pass 2 resolves strictly inside the caller's
                // enclosing crate before falling back to workspace-wide `symbols_by_qualified`.
                scopes.push(vec![spelling.into()]);
                scopes.push(vec![rooted.into()]);
                scopes.push(vec![tail.into()]);
            } else if let Some(target) = self.import_targets.get(head) {
                let expanded = format!("{target}::{rest}");
                scopes.push(vec![expanded.as_str().into()]);
                if let Some(rooted) = expanded.strip_prefix("crate::") {
                    scopes.push(vec![rooted.into()]);
                }
                scopes.push(vec![tail.into()]);
            } else {
                let cleaned = spelling.trim_start_matches("::");
                scopes.push(vec![cleaned.into()]);
                scopes.push(vec![tail.into()]);
            }
        } else if let Some(imported) = self.import_targets.get(spelling) {
            if let Some(rooted) = imported.strip_prefix("crate::") {
                scopes.push(vec![imported.clone()]);
                scopes.push(vec![rooted.into()]);
            } else {
                scopes.push(vec![imported.clone()]);
            }
            if imported.as_ref() != spelling {
                scopes.push(vec![spelling.into()]);
            }
        } else {
            scopes.push(vec![spelling.into()]);
        }
        Some(ReceiverTypeLookup {
            scopes,
            field_chain: Vec::new(),
        })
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
        let mut external_lookup: Option<ReceiverTypeLookup> = None;
        let receiver = function.child_by_field_name("value").and_then(|value| {
            // Peel any outer `field_expression` chain (`a.b.c`), references, wrappers, and
            // fluent passthrough calls (`unwrap()`, `as_ref()`, `with_*()`) back to a root
            // (`self`, typed identifier, struct expression, or constructor call).
            let mut cur = value;
            let mut field_chain: Vec<&str> = Vec::new();
            let mut root_concrete: Option<Box<str>> = None;
            let mut root_spelling: Option<(&str, usize)> = None;

            for _ in 0..MAX_DEPTH {
                if cur.kind() == "self" {
                    if let Some(owner) = from.dispatch_owner.clone() {
                        root_concrete = Some(owner);
                    } else if let Some((owner_qn, _)) = from
                        .qualified_name
                        .as_deref()
                        .and_then(|qn| qn.rsplit_once("::"))
                    {
                        // Split `impl Type` in a sibling file (struct declared in another file):
                        // emit an external ReceiverTypeLookup so Pass 2 resolves the enclosing-crate
                        // canonical `Type` (and any `self.field.method()` chain).
                        let leaf = owner_qn.rsplit("::").next().unwrap_or(owner_qn);
                        if !leaf.is_empty() && leaf.starts_with(|c: char| c.is_ascii_uppercase()) {
                            let mut scopes = Vec::new();
                            if let Some(imported) = self.import_targets.get(leaf) {
                                scopes.push(vec![imported.clone()]);
                            }
                            scopes.push(vec![owner_qn.into()]);
                            if leaf != owner_qn {
                                scopes.push(vec![leaf.into()]);
                            }
                            external_lookup = Some(ReceiverTypeLookup {
                                scopes,
                                field_chain: Vec::new(),
                            });
                        }
                    }
                    break;
                }
                if cur.kind() == "identifier" {
                    if let Ok(spelling) = cur.utf8_text(source)
                        && let Some(binding) = visibility.binding_at(spelling, cur.start_byte())
                        && let Some(token) = binding.identifier
                        && let Some((ty, at)) = self.value_types.get(&token)
                    {
                        root_spelling = Some((ty.as_ref(), *at));
                    }
                    break;
                }
                if let Some((sp, at)) = Self::infer_expr_type_spelling(cur, source) {
                    root_spelling = Some((sp, at));
                    break;
                }
                match cur.kind() {
                    "field_expression" => {
                        if field_chain.len() >= 32 {
                            return None;
                        }
                        let field_name = cur
                            .child_by_field_name("field")
                            .and_then(|f| f.utf8_text(source).ok())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())?;
                        let inner = cur.child_by_field_name("value")?;
                        field_chain.push(field_name);
                        cur = inner;
                    }
                    "try_expression" | "await_expression" | "parenthesized_expression" => {
                        let Some(inner) = cur.named_child(0) else {
                            break;
                        };
                        cur = inner;
                    }
                    "reference_expression" => {
                        let Some(inner) = cur
                            .child_by_field_name("value")
                            .or_else(|| cur.named_child(0))
                        else {
                            break;
                        };
                        cur = inner;
                    }
                    "call_expression" => {
                        let Some(func) = cur.child_by_field_name("function") else {
                            break;
                        };
                        if func.kind() == "field_expression"
                            && func
                                .child_by_field_name("field")
                                .and_then(|f| f.utf8_text(source).ok())
                                .is_some_and(is_rust_fluent_passthrough)
                            && let Some(next_val) = func.child_by_field_name("value")
                        {
                            cur = next_val;
                            continue;
                        }
                        break;
                    }
                    _ => break,
                }
            }

            let mut resolved = if let Some(owner) = root_concrete {
                Receiver::Concrete(owner)
            } else if external_lookup.is_some() {
                Receiver::Unknown
            } else {
                let (ty_spelling, ty_at) = root_spelling?;
                let r = self.receiver_type(ty_spelling, from, ty_at);
                if matches!(r, Receiver::Unknown) {
                    external_lookup = self.external_receiver_lookup(ty_spelling, ty_at);
                }
                r
            };

            if field_chain.is_empty() {
                return Some(resolved);
            }

            // Walk `field_chain` from innermost (base struct) to outermost field.
            let mut idx = field_chain.len();
            while idx > 0 {
                idx -= 1;
                let fname = field_chain[idx];
                match &resolved {
                    Receiver::Concrete(owner) => {
                        let (next_ty, next_at) = self
                            .struct_fields
                            .get(owner.as_ref())
                            .and_then(|fields| fields.get(fname))?;
                        external_lookup = None;
                        resolved = self.receiver_type(next_ty.as_ref(), from, *next_at);
                        if matches!(resolved, Receiver::Unknown) {
                            external_lookup =
                                self.external_receiver_lookup(next_ty.as_ref(), *next_at);
                        }
                    }
                    Receiver::Unknown => {
                        // Base struct is defined in another file: attach the remaining
                        // field chain (in forward access order) for Pass 2 resolution.
                        if let Some(ext) = external_lookup.as_mut() {
                            for rem in (0..=idx).rev() {
                                ext.field_chain.push(field_chain[rem].into());
                            }
                            return Some(Receiver::Unknown);
                        }
                        return None;
                    }
                    Receiver::Generic(_) => return None,
                }
            }
            Some(resolved)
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
            relation.receiver_type_lookup = if owner.is_none() {
                external_lookup.as_ref().map(|l| Box::new(l.clone()))
            } else {
                None
            };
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

fn is_rust_constructor_method(name: &str) -> bool {
    matches!(
        name,
        "new" | "default" | "build" | "open" | "create" | "builder" | "empty" | "load" | "init"
    ) || name.starts_with("new_")
        || name.starts_with("from_")
        || name.starts_with("with_")
        || name.starts_with("open_")
}

fn is_rust_fluent_passthrough(name: &str) -> bool {
    matches!(
        name,
        "unwrap"
            | "expect"
            | "clone"
            | "ok"
            | "as_ref"
            | "as_mut"
            | "deref"
            | "borrow"
            | "into_inner"
            | "build"
    ) || name.starts_with("with_")
        || name.starts_with("set_")
        || name.starts_with("add_")
        || name.starts_with("enable_")
        || name.starts_with("disable_")
        || name.starts_with("for_")
        || name.starts_with("in_")
}

fn is_rust_stdlib_type(name: &str) -> bool {
    matches!(
        name,
        "String"
            | "Vec"
            | "Option"
            | "Result"
            | "Box"
            | "Arc"
            | "Rc"
            | "HashMap"
            | "HashSet"
            | "BTreeMap"
            | "BTreeSet"
            | "VecDeque"
            | "Path"
            | "PathBuf"
            | "OsStr"
            | "OsString"
            | "Cow"
            | "Cell"
            | "RefCell"
            | "Mutex"
            | "RwLock"
            | "OnceLock"
            | "Pin"
            | "PhantomData"
            | "Duration"
            | "Instant"
            | "File"
            | "BufReader"
            | "BufWriter"
            | "Value"
            | "Map"
    )
}
