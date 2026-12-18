//! Java values shadow receivers and arguments, but never bare method names.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
use std::collections::HashMap;
use tree_sitter::Node;

pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 5,
    signature_matcher: Some(match_signature),
    ..LanguageSemantics::new(
        "java",
        CallNamespace::NamedCallables,
        true,
        no_additional_bindings,
    )
};

#[derive(Clone, Copy)]
struct Scope {
    start: usize,
    end: usize,
}
impl Scope {
    fn of(node: Node<'_>) -> Self {
        Self {
            start: node.start_byte(),
            end: node.end_byte(),
        }
    }
}
struct Binding {
    scope: Scope,
    raw_type: Option<Box<str>>,
}
struct Ranges {
    values: Vec<Binding>,
    maxima: Vec<usize>,
    leaves: usize,
}
impl Ranges {
    fn new(mut values: Vec<Binding>) -> Self {
        values.sort_unstable_by_key(|binding| binding.scope.start);
        let leaves = values.len().max(1).next_power_of_two();
        let mut maxima = vec![0; leaves * 2];
        for (i, binding) in values.iter().enumerate() {
            maxima[leaves + i] = binding.scope.end;
        }
        for i in (1..leaves).rev() {
            maxima[i] = maxima[2 * i].max(maxima[2 * i + 1]);
        }
        Self {
            values,
            maxima,
            leaves,
        }
    }
    fn at(&self, position: usize) -> Option<&Binding> {
        let limit = self
            .values
            .partition_point(|binding| binding.scope.start <= position);
        self.rightmost(1, 0, self.leaves, limit, position)
            .map(|index| &self.values[index])
    }
    // Recursion is bounded by usize::BITS, independently of source nesting.
    fn rightmost(
        &self,
        node: usize,
        lo: usize,
        hi: usize,
        limit: usize,
        position: usize,
    ) -> Option<usize> {
        if lo >= limit || self.maxima[node] <= position {
            return None;
        }
        if hi - lo == 1 {
            return Some(lo);
        }
        let mid = lo + (hi - lo) / 2;
        self.rightmost(node * 2 + 1, mid, hi, limit, position)
            .or_else(|| self.rightmost(node * 2, lo, mid, limit, position))
    }
}
struct TypeScope {
    name: String,
    record: bool,
    fields: HashMap<Box<str>, Option<Box<str>>>,
}
#[derive(Clone, Copy)]
struct Context {
    scope: Scope,
    owner: Option<(usize, Scope)>,
    callable: Option<Scope>,
    resource_end: Option<usize>,
}

/// One per-file interval index, shared by Calls, field references and argument
/// identities. `Some(None)` is an existing value whose type is unknown; callers
/// must not fall through to a field or imported type with the same spelling.
#[derive(Default)]
pub(crate) struct ReceiverBindings {
    names: HashMap<Box<str>, Ranges>,
    type_bounds: HashMap<Box<str>, Ranges>,
    owners: HashMap<usize, TypeScope>,
    owner_by_name: HashMap<Box<str>, usize>,
    sites: HashMap<usize, usize>,
}

impl ReceiverBindings {
    pub(crate) fn new(root: Node<'_>, source: &[u8], anonymous: &HashMap<usize, String>) -> Self {
        let mut result = Self::default();
        let mut bindings = HashMap::<Box<str>, Vec<Binding>>::new();
        let mut type_bounds = HashMap::<Box<str>, Vec<Binding>>::new();
        let initial = Context {
            scope: Scope::of(root),
            owner: None,
            callable: None,
            resource_end: None,
        };
        let mut pending = vec![(root, initial, 0usize)];
        let mut warned = false;
        while let Some((node, mut context, depth)) = pending.pop() {
            if depth > 2048 {
                if !warned {
                    tracing::warn!("Java receiver binding index reached AST depth limit");
                    warned = true;
                }
                continue;
            }
            let kind = node.kind();
            let enum_constant = (kind == "class_body")
                .then(|| node.parent())
                .flatten()
                .filter(|parent| parent.kind() == "enum_constant");
            if matches!(
                kind,
                "class_declaration"
                    | "interface_declaration"
                    | "record_declaration"
                    | "enum_declaration"
                    | "annotation_type_declaration"
            ) || anonymous.contains_key(&node.id())
                || enum_constant.is_some()
            {
                let name = node
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(source).ok())
                    .or_else(|| anonymous.get(&node.id()).map(String::as_str))
                    .or_else(|| {
                        enum_constant
                            .and_then(|constant| constant.child_by_field_name("name"))
                            .and_then(|name| name.utf8_text(source).ok())
                    })
                    .unwrap_or("");
                let qualified = context
                    .owner
                    .and_then(|(id, _)| result.owners.get(&id))
                    .map(|owner| format!("{}.{name}", owner.name))
                    .unwrap_or_else(|| name.to_owned());
                context.owner = Some((node.id(), Scope::of(node)));
                context.callable = None;
                result.owners.insert(
                    node.id(),
                    TypeScope {
                        name: qualified.clone(),
                        record: kind == "record_declaration",
                        fields: HashMap::new(),
                    },
                );
                if !qualified.is_empty() {
                    result.owner_by_name.insert(qualified.into(), node.id());
                }
                if !name.is_empty() {
                    result.owner_by_name.entry(name.into()).or_insert(node.id());
                }
            }
            if matches!(
                kind,
                "block"
                    | "constructor_body"
                    | "for_statement"
                    | "enhanced_for_statement"
                    | "switch_block"
            ) {
                context.scope = Scope::of(node);
            }
            if matches!(
                kind,
                "method_declaration"
                    | "constructor_declaration"
                    | "compact_constructor_declaration"
                    | "lambda_expression"
            ) {
                context.callable = node.child_by_field_name("body").map(Scope::of);
                if let Some(body) = context.callable {
                    context.scope = body;
                }
            }
            if kind == "catch_clause"
                && let Some(body) = node.child_by_field_name("body")
            {
                context.scope = Scope::of(body);
            }
            if kind == "try_with_resources_statement" {
                context.resource_end = node.child_by_field_name("body").map(|body| body.end_byte());
            }
            if matches!(kind, "method_invocation" | "field_access")
                && let Some((owner, _)) = context.owner
            {
                result.sites.insert(node.id(), owner);
            }
            match kind {
                "type_parameter" => {
                    let mut cursor = node.walk();
                    let name = node
                        .named_children(&mut cursor)
                        .find(|child| matches!(child.kind(), "type_identifier" | "identifier"));
                    if let Some(name) = name.and_then(|name| name.utf8_text(source).ok()) {
                        let mut cursor = node.walk();
                        let bound = node
                            .named_children(&mut cursor)
                            .find(|child| child.kind() == "type_bound")
                            .and_then(|bound| {
                                let mut cursor = bound.walk();
                                bound.named_children(&mut cursor).next()
                            })
                            .and_then(|bound| bound.utf8_text(source).ok());
                        let scope = context
                            .callable
                            .or_else(|| context.owner.map(|(_, scope)| scope))
                            .unwrap_or(context.scope);
                        type_bounds.entry(name.into()).or_default().push(Binding {
                            scope,
                            raw_type: bound.map(Into::into),
                        });
                    }
                }
                "field_declaration" | "local_variable_declaration" => {
                    let raw = node
                        .child_by_field_name("type")
                        .and_then(|ty| ty.utf8_text(source).ok());
                    let field = kind == "field_declaration";
                    let mut cursor = node.walk();
                    for variable in node
                        .named_children(&mut cursor)
                        .filter(|child| child.kind() == "variable_declarator")
                    {
                        let Some(name) = variable.child_by_field_name("name") else {
                            continue;
                        };
                        let raw_type = declared_type(raw, variable, source);
                        let scope = if field {
                            context
                                .owner
                                .map(|(_, scope)| scope)
                                .unwrap_or(context.scope)
                        } else {
                            Scope {
                                start: name.end_byte(),
                                end: context.scope.end,
                            }
                        };
                        insert(&mut bindings, name, source, scope, raw_type.clone());
                        if field
                            && let Some((owner, _)) = context.owner
                            && let Some(owner) = result.owners.get_mut(&owner)
                            && let Ok(name) = name.utf8_text(source)
                        {
                            owner.fields.insert(name.into(), raw_type);
                        }
                    }
                }
                "formal_parameter" | "catch_formal_parameter" | "resource" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        let raw = node
                            .child_by_field_name("type")
                            .or_else(|| {
                                let mut cursor = node.walk();
                                node.named_children(&mut cursor)
                                    .find(|child| child.kind() == "catch_type")
                            })
                            .and_then(|ty| ty.utf8_text(source).ok());
                        let scope = match kind {
                            "catch_formal_parameter" => Some(context.scope),
                            "resource" => context.resource_end.map(|end| Scope {
                                start: name.end_byte(),
                                end,
                            }),
                            _ => context.callable,
                        };
                        if let Some(scope) = scope {
                            insert(
                                &mut bindings,
                                name,
                                source,
                                scope,
                                declared_type(raw, node, source),
                            );
                        } else if let Some((owner_id, scope)) = context.owner {
                            // Record components are fields when outside a callable.
                            if let Some(owner) = result
                                .owners
                                .get_mut(&owner_id)
                                .filter(|owner| owner.record)
                                && let Ok(text) = name.utf8_text(source)
                            {
                                let ty = declared_type(raw, node, source);
                                insert(&mut bindings, name, source, scope, ty.clone());
                                owner.fields.insert(text.into(), ty);
                            }
                        }
                    }
                }
                "spread_parameter" => {
                    let mut raw = None;
                    let mut name = None;
                    let mut cursor = node.walk();
                    for child in node.named_children(&mut cursor) {
                        match child.kind() {
                            "variable_declarator" => name = child.child_by_field_name("name"),
                            "modifiers" | "annotation" | "marker_annotation" => {}
                            _ if raw.is_none() => raw = child.utf8_text(source).ok(),
                            _ => {}
                        }
                    }
                    if let Some(name) = name
                        && let Some(scope) = context.callable
                    {
                        insert(
                            &mut bindings,
                            name,
                            source,
                            scope,
                            raw.map(|raw| format!("{raw}[]").into_boxed_str()),
                        );
                    }
                }
                "lambda_expression" => {
                    if let Some(parameters) = node.child_by_field_name("parameters")
                        && let Some(scope) = context.callable
                    {
                        if parameters.kind() == "identifier" {
                            insert(&mut bindings, parameters, source, scope, None);
                        } else if parameters.kind() == "inferred_parameters" {
                            let mut cursor = parameters.walk();
                            for name in parameters.named_children(&mut cursor) {
                                insert(&mut bindings, name, source, scope, None);
                            }
                        }
                    }
                }
                "enhanced_for_statement" => {
                    if let Some(name) = node.child_by_field_name("name")
                        && let Some(body) = node.child_by_field_name("body")
                    {
                        let raw = node
                            .child_by_field_name("type")
                            .and_then(|ty| ty.utf8_text(source).ok());
                        insert(
                            &mut bindings,
                            name,
                            source,
                            Scope::of(body),
                            declared_type(raw, node, source),
                        );
                    }
                }
                _ => {}
            }
            let mut cursor = node.walk();
            pending.extend(
                node.named_children(&mut cursor)
                    .map(|child| (child, context, depth + 1)),
            );
        }
        result.type_bounds = type_bounds
            .into_iter()
            .map(|(name, values)| (name, Ranges::new(values)))
            .collect();
        result.names = bindings
            .into_iter()
            .map(|(name, values)| (name, Ranges::new(values)))
            .collect();
        result
    }

    /// Resolve only lexical type-parameter bounds, retaining unknown shadowing.
    /// The number of distinct parameters bounds traversal even for cyclic input.
    pub(crate) fn receiver_type<'a>(&'a self, raw: &'a str, at: usize) -> Option<&'a str> {
        let mut current = raw;
        for _ in 0..=self.type_bounds.len() {
            let Some(binding) = self
                .type_bounds
                .get(current)
                .and_then(|ranges| ranges.at(at))
            else {
                return Some(current);
            };
            current = binding.raw_type.as_deref()?;
        }
        None
    }

    pub(crate) fn value_type(&self, name: &str, at: usize) -> Option<Option<&str>> {
        self.names
            .get(name)?
            .at(at)
            .map(|binding| binding.raw_type.as_deref())
    }
    pub(crate) fn field_type(&self, site: Node<'_>, name: &str) -> Option<Option<&str>> {
        self.owners
            .get(self.sites.get(&site.id())?)?
            .fields
            .get(name)
            .map(Option::as_deref)
    }
    pub(crate) fn field_type_by_owner(
        &self,
        owner_name: &str,
        field_name: &str,
    ) -> Option<Option<&str>> {
        let simple = owner_name.rsplit('.').next().unwrap_or(owner_name);
        let id = self
            .owner_by_name
            .get(owner_name)
            .or_else(|| self.owner_by_name.get(simple))?;
        self.owners
            .get(id)?
            .fields
            .get(field_name)
            .map(Option::as_deref)
    }
    pub(crate) fn owner_name(&self, site: Node<'_>) -> Option<&str> {
        self.owners
            .get(self.sites.get(&site.id())?)
            .map(|owner| owner.name.as_str())
    }
}

fn insert(
    bindings: &mut HashMap<Box<str>, Vec<Binding>>,
    name: Node<'_>,
    source: &[u8],
    scope: Scope,
    raw_type: Option<Box<str>>,
) {
    if scope.start < scope.end
        && name.kind() == "identifier"
        && let Ok(name) = name.utf8_text(source)
    {
        bindings
            .entry(name.into())
            .or_default()
            .push(Binding { scope, raw_type });
    }
}
fn declared_type(raw: Option<&str>, variable: Node<'_>, source: &[u8]) -> Option<Box<str>> {
    let raw = raw?.trim();
    if raw == "var" {
        return variable
            .child_by_field_name("value")
            .and_then(|value| infer_java_fluent_type(value, source))
            .map(Into::into);
    }
    if raw.is_empty() || raw.contains('|') {
        return None;
    }
    let dimensions = variable
        .child_by_field_name("dimensions")
        .and_then(|node| node.utf8_text(source).ok())
        .unwrap_or("");
    Some(format!("{raw}{dimensions}").into_boxed_str())
}

/// Iteratively infer a receiver type from Java constructors, casts, static factories,
/// and fluent builder chains (`new Builder().withX()`, `Builder.create().setY()`).
pub(crate) fn infer_java_fluent_type<'a>(mut expr: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    for _ in 0..32 {
        match expr.kind() {
            "parenthesized_expression" => {
                expr = expr.named_child(0)?;
            }
            "object_creation_expression" | "cast_expression" => {
                let ty = expr
                    .child_by_field_name("type")?
                    .utf8_text(source)
                    .ok()?
                    .trim();
                return (!ty.is_empty()).then_some(ty);
            }
            "method_invocation" => {
                let method = expr
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                    .map(str::trim)?;
                let obj = expr.child_by_field_name("object")?;
                if rgctl_plugin_helpers::is_factory_constructor_method(method)
                    && matches!(obj.kind(), "identifier" | "field_access")
                    && let Ok(raw_obj) = obj.utf8_text(source)
                {
                    let raw_obj = raw_obj.trim();
                    let leaf = raw_obj.rsplit('.').next().unwrap_or(raw_obj);
                    if rgctl_plugin_helpers::is_user_type_name(leaf) {
                        return Some(raw_obj);
                    }
                }
                if rgctl_plugin_helpers::is_fluent_builder_method(method) {
                    expr = obj;
                    continue;
                }
                return None;
            }
            _ => return None,
        }
    }
    None
}

/// Source type declarations are indexed once; qualification never scans symbols
/// or walks call-site ancestors. Lexical member types precede explicit imports.
#[derive(Default)]
pub(crate) struct SignatureNames {
    declared: std::collections::HashSet<String>,
}
impl SignatureNames {
    pub(crate) fn new(root: Node<'_>, source: &[u8], package: Option<&str>) -> Self {
        let mut result = Self::default();
        let mut pending = vec![(root, 0usize)];
        while let Some((node, depth)) = pending.pop() {
            if depth > 2048 {
                continue;
            }
            if matches!(
                node.kind(),
                "class_declaration"
                    | "interface_declaration"
                    | "record_declaration"
                    | "enum_declaration"
                    | "annotation_type_declaration"
            ) {
                let mut names = Vec::new();
                let mut ancestor = Some(node);
                for _ in 0..2048 {
                    let Some(owner) = ancestor else {
                        break;
                    };
                    if matches!(
                        owner.kind(),
                        "class_declaration"
                            | "interface_declaration"
                            | "record_declaration"
                            | "enum_declaration"
                            | "annotation_type_declaration"
                    ) {
                        if let Some(name) = owner
                            .child_by_field_name("name")
                            .and_then(|name| name.utf8_text(source).ok())
                        {
                            names.push(name);
                        }
                    }
                    ancestor = owner.parent();
                }
                names.reverse();
                let name = names.join(".");
                result
                    .declared
                    .insert(package.map_or(name.clone(), |package| format!("{package}.{name}")));
            }
            // SignatureNames only needs type/record/interface/enum declarations;
            // skip method/constructor bodies so we don't walk every statement in the file.
            if matches!(
                node.kind(),
                "method_declaration"
                    | "constructor_declaration"
                    | "compact_constructor_declaration"
                    | "static_initializer"
            ) {
                continue;
            }
            let mut cursor = node.walk();
            let start = pending.len();
            for child in node.named_children(&mut cursor) {
                pending.push((child, depth + 1));
            }
            pending[start..].reverse();
        }
        result
    }
    pub(crate) fn qualify(
        &self,
        raw: &str,
        owner: &str,
        imports: &HashMap<String, String>,
        package: Option<&str>,
    ) -> String {
        if matches!(
            raw,
            "byte"
                | "short"
                | "int"
                | "long"
                | "float"
                | "double"
                | "char"
                | "boolean"
                | "void"
                | "?"
        ) {
            return raw.into();
        }
        if let Some((head, tail)) = raw.split_once('.') {
            if let Some(import) = imports.get(head) {
                return format!("{import}.{tail}");
            }
            return raw.into();
        }
        let mut scope = owner.rsplit_once('.').map(|(scope, _)| scope);
        while let Some(current) = scope {
            if current == package.unwrap_or("") {
                break;
            }
            let candidate = format!("{current}.{raw}");
            if self.declared.contains(&candidate) {
                return candidate;
            }
            if current.rsplit('.').next() == Some(raw) && self.declared.contains(current) {
                return current.into();
            }
            scope = current.rsplit_once('.').map(|(scope, _)| scope);
        }
        if let Some(import) = imports.get(raw) {
            return import.clone();
        }
        let local = package.map_or_else(|| raw.into(), |package| format!("{package}.{raw}"));
        if self.declared.contains(&local) {
            return local;
        }
        if matches!(
            raw,
            "String"
                | "Object"
                | "Number"
                | "Integer"
                | "Long"
                | "Short"
                | "Byte"
                | "Float"
                | "Double"
                | "Character"
                | "Boolean"
                | "Void"
                | "CharSequence"
                | "Comparable"
                | "Class"
                | "Throwable"
                | "Exception"
                | "RuntimeException"
                | "Error"
                | "Iterable"
                | "AutoCloseable"
                | "Cloneable"
                | "Record"
        ) {
            return format!("java.lang.{raw}");
        }
        local
    }
}

/// Java static hiding, private methods and constructors are not override contracts.
pub(crate) fn annotate_override(symbol: &mut rgctl_plugin_api::Symbol, constructor: bool) {
    use rgctl_plugin_api::OverrideCapability;
    if constructor
        || symbol.modifiers.iter().any(|modifier| {
            modifier
                .split_whitespace()
                .any(|token| matches!(token, "static" | "private"))
        })
    {
        symbol.override_capability = Some(OverrideCapability::NONE);
    } else if symbol
        .modifiers
        .iter()
        .any(|modifier| modifier.split_whitespace().any(|token| token == "final"))
    {
        symbol.override_capability = Some(OverrideCapability {
            inheritable: false,
            ..OverrideCapability::ALL
        });
    }
}

fn match_signature(
    declaration: &rgctl_plugin_api::CallableSignature,
    call: &rgctl_plugin_api::CallSignature,
) -> rgctl_plugin_api::SignatureMatch {
    rgctl_plugin_api::match_call(rgctl_plugin_api::SignatureDialect::Java, declaration, call)
}
