//! Typed signature evidence is separate from stable declaration identities.
use rgctl_plugin_api::{
    BindingVisibility, CallSignature, CallableSignature, Relation, RelationType, SignatureArgument,
    SignatureParameter, SignatureTypeParameter, Symbol, TypeEvidence,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};
use tree_sitter::Node;

const KOTLIN: bool = true;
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
    let mut cursor = list.walk();
    list.named_children(&mut cursor)
        .filter(|n| n.kind() == "type_parameter")
        .filter_map(|p| {
            let name = p
                .child_by_field_name("name")
                .or_else(|| child(p, "identifier"))?
                .utf8_text(source)
                .ok()?;
            let mut bounds = Vec::new();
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
    })
}

/// Canonical nominal receiver names are shared by declaration and invocation
/// facts. Unknown generic arguments stay textual rather than guessing subtyping.
fn canonical_type(
    raw: &str,
    types: &HashMap<String, Option<String>>,
    imports: &HashMap<String, String>,
    package: Option<&str>,
) -> String {
    let raw: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let split = raw.find(['<', '?']).unwrap_or(raw.len());
    let (base, suffix) = raw.split_at(split);
    let nominal = if let Some(known) = types.get(base) {
        match known {
            Some(qualified) => qualified.clone(),
            // Ambiguous same-file simple type name: do not fabricate package.base.
            None => base.to_owned(),
        }
    } else if let Some(imported) = imports.get(base) {
        imported.clone()
    } else if matches!(
        base,
        "String"
            | "CharSequence"
            | "Int"
            | "Long"
            | "Short"
            | "Byte"
            | "Char"
            | "Boolean"
            | "Float"
            | "Double"
            | "Any"
            | "Unit"
            | "Nothing"
    ) {
        format!("kotlin.{base}")
    } else if base.contains('.') || package.is_none_or(str::is_empty) {
        base.to_owned()
    } else {
        format!("{}.{base}", package.unwrap_or_default())
    };
    format!("{nominal}{suffix}")
}

pub(crate) fn qualify_extensions(symbols: &mut [Symbol], package: Option<&str>) {
    if !symbols.iter().any(|s| s.extension_receiver_type.is_some()) {
        return;
    }
    let mut types: HashMap<String, Option<String>> = HashMap::new();
    for s in symbols.iter().filter(|s| {
        matches!(
            s.symbol_type,
            rgctl_plugin_api::SymbolType::Class
                | rgctl_plugin_api::SymbolType::Interface
                | rgctl_plugin_api::SymbolType::Enum
        )
    }) {
        if let Some(q) = s.qualified_name.as_ref() {
            types
                .entry(s.name.clone())
                .and_modify(|existing| {
                    if existing.as_deref() != Some(q.as_str()) {
                        *existing = None;
                    }
                })
                .or_insert_with(|| Some(q.clone()));
        }
    }
    let imports = symbols
        .iter()
        .filter_map(|s| {
            s.import_binding
                .as_deref()
                .map(|b| (b.local.to_string(), b.target.to_string()))
        })
        .collect();
    for symbol in symbols {
        if let Some(raw) = symbol.extension_receiver_type.as_deref() {
            symbol.extension_receiver_type =
                Some(canonical_type(raw, &types, &imports, package).into());
        }
    }
}

type ScopedExtension = (usize, usize, String);
type ExtensionIndex = HashMap<(String, String), Vec<ScopedExtension>>;

/// Header-token index built once per file; a winning shadow binder cannot inherit
/// the type of an outer parameter merely because its spelling is the same.
pub(crate) struct Index {
    parameters: HashMap<(usize, usize), TypeEvidence>,
    types: HashMap<String, Option<String>>,
    fields: HashMap<String, HashMap<Box<str>, Box<str>>>,
    extensions: ExtensionIndex,
    imports: HashMap<String, String>,
    package: Option<String>,
    members: HashSet<(String, String)>,
    bases: HashMap<String, Vec<String>>,
    member_cache: RefCell<HashMap<(String, String), bool>>,
}

enum KotlinChainResult {
    Owner(String),
    External(rgctl_plugin_api::ReceiverTypeLookup),
    /// Root was a known receiver/value (e.g. `this` or typed param) but the field
    /// did not resolve — must stay fail-closed `CallBinding::Receiver`, never fall
    /// back to static package-path qualification.
    UnresolvedValue,
}

fn clean_kotlin_field_type(raw: &str) -> Option<&str> {
    let mut s = raw.trim();
    if let Some(lt) = s.find('<') {
        s = s[..lt].trim();
    }
    let s = s.trim_end_matches('?').trim();
    let tail = s.rsplit('.').next().unwrap_or(s);
    if !rgctl_plugin_helpers::is_user_type_name(tail) {
        return None;
    }
    Some(s)
}
impl Index {
    pub(crate) fn new(root: Node<'_>, source: &[u8], symbols: &[Symbol]) -> Self {
        let owners: HashMap<_, _> = symbols
            .iter()
            .filter_map(|s| Some(((s.start_byte? as usize, s.end_byte? as usize), s)))
            .collect();
        let mut types = HashMap::new();
        let mut fields = HashMap::<String, HashMap<Box<str>, Box<str>>>::new();
        let mut imports = HashMap::new();
        for symbol in symbols {
            if matches!(
                symbol.symbol_type,
                rgctl_plugin_api::SymbolType::Class
                    | rgctl_plugin_api::SymbolType::Interface
                    | rgctl_plugin_api::SymbolType::Enum
            ) {
                if let Some(qualified) = &symbol.qualified_name {
                    for name in [&symbol.name, qualified] {
                        types
                            .entry(name.clone())
                            .and_modify(|value: &mut Option<String>| {
                                if value.as_ref() != Some(qualified) {
                                    *value = None;
                                }
                            })
                            .or_insert_with(|| Some(qualified.clone()));
                    }
                    if !symbol.fields.is_empty() {
                        let entry = fields.entry(qualified.clone()).or_default();
                        for field in &symbol.fields {
                            if let Some(raw_ty) = field.field_type.as_deref()
                                && let Some(clean) = clean_kotlin_field_type(raw_ty)
                            {
                                entry.insert(field.name.as_str().into(), clean.into());
                            }
                        }
                    }
                }
            }
            if let Some(binding) = symbol.import_binding.as_deref() {
                imports.insert(binding.local.to_string(), binding.target.to_string());
            }
        }
        let package = child(root, "package_header")
            .and_then(|n| n.named_child(0))
            .and_then(|n| n.utf8_text(source).ok())
            .map(str::to_owned);
        let members = symbols
            .iter()
            .filter(|s| s.extension_receiver_type.is_none())
            .filter_map(|s| {
                s.qualified_name
                    .as_deref()
                    .and_then(|q| q.rsplit_once('.'))
                    .map(|(owner, selector)| (owner.to_owned(), selector.to_owned()))
            })
            .collect();
        let mut bases = HashMap::new();
        let mut extensions = HashMap::new();
        let mut parameters_index = HashMap::new();
        let mut stack = vec![(root, 0usize)];
        while let Some((node, depth)) = stack.pop() {
            if depth > 2048 {
                continue;
            }
            if node.kind() == "delegation_specifier" {
                let mut parent = node.parent();
                for _ in 0..2048 {
                    let Some(ancestor) = parent else { break };
                    if ancestor.kind() == "class_declaration" {
                        if let Some(owner) = owners
                            .get(&(ancestor.start_byte(), ancestor.end_byte()))
                            .and_then(|s| s.qualified_name.as_ref())
                        {
                            let mut pending = vec![(node, 0)];
                            while let Some((part, depth)) = pending.pop() {
                                if depth > 2048 {
                                    continue;
                                }
                                if part.kind() == "user_type" {
                                    if let Ok(raw) = part.utf8_text(source) {
                                        let base = canonical_type(
                                            raw,
                                            &types,
                                            &imports,
                                            package.as_deref(),
                                        );
                                        bases
                                            .entry(owner.clone())
                                            .or_insert_with(Vec::new)
                                            .push(base);
                                    }
                                    continue;
                                }
                                let mut cursor = part.walk();
                                pending.extend(
                                    part.named_children(&mut cursor).map(|n| (n, depth + 1)),
                                );
                            }
                        }
                        break;
                    }
                    parent = ancestor.parent();
                }
            }
            if node.kind() == "function_declaration" {
                if let (Some(name), Some(symbol)) = (
                    node.child_by_field_name("name"),
                    owners.get(&(node.start_byte(), node.end_byte())),
                ) {
                    let mut cursor = node.walk();
                    if let Some(receiver) = node.named_children(&mut cursor).find(|n| {
                        n.end_byte() < name.start_byte()
                            && matches!(n.kind(), "user_type" | "nullable_type")
                    }) {
                        if let (Ok(receiver), Some(qualified)) =
                            (receiver.utf8_text(source), symbol.qualified_name.as_ref())
                        {
                            let key = (
                                canonical_type(
                                    receiver.trim(),
                                    &types,
                                    &imports,
                                    package.as_deref(),
                                ),
                                symbol.name.clone(),
                            );
                            // Local and member extensions require their lexical
                            // dispatch scope. They cannot become file-wide
                            // candidates merely because the receiver matches.
                            let mut scope = node.parent();
                            for _ in 0..2048 {
                                let Some(current) = scope else { break };
                                if matches!(
                                    current.kind(),
                                    "source_file"
                                        | "program"
                                        | "class_body"
                                        | "enum_class_body"
                                        | "block"
                                ) {
                                    let start = if current.kind() == "block" {
                                        node.start_byte()
                                    } else {
                                        current.start_byte()
                                    };
                                    extensions.entry(key).or_insert_with(Vec::new).push((
                                        start,
                                        current.end_byte(),
                                        qualified.clone(),
                                    ));
                                    break;
                                }
                                scope = current.parent();
                            }
                        }
                    }
                }
            }
            if let Some(signature) = owners
                .get(&(node.start_byte(), node.end_byte()))
                .and_then(|s| s.callable_signature.as_deref())
            {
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
            for i in (0..node.named_child_count()).rev() {
                if let Some(child) = node.named_child(i) {
                    stack.push((child, depth + 1));
                }
            }
        }
        let _ = source;
        Self {
            parameters: parameters_index,
            types,
            fields,
            extensions,
            imports,
            package,
            members,
            bases,
            member_cache: RefCell::new(HashMap::new()),
        }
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
            "parenthesized_expression" => {
                let inner = node.named_child(0)?;
                return self.expression(inner, source, visibility, vars);
            }
            "call_expression" => {
                // Fluent builder / constructor / static factory chains:
                // `Builder().withX()`, `Builder.create().withX()`, `b.withX()`.
                let mut cur = node;
                for _ in 0..32 {
                    match cur.kind() {
                        "parenthesized_expression" => cur = cur.named_child(0)?,
                        "call_expression" => {
                            let callee = cur.named_child(0)?;
                            if matches!(callee.kind(), "identifier" | "simple_identifier") {
                                let name = callee.utf8_text(source).ok()?.trim();
                                if self.types.get(name).and_then(Option::as_deref).is_some()
                                    || self.imports.contains_key(name)
                                {
                                    return Some(evidence(name, vars));
                                }
                                return None;
                            }
                            if callee.kind() == "navigation_expression" {
                                let recv = callee.named_child(0)?;
                                let sel = callee
                                    .named_child(callee.named_child_count().saturating_sub(1))?;
                                let sel_text = sel.utf8_text(source).ok()?.trim();
                                if rgctl_plugin_helpers::is_factory_constructor_method(sel_text)
                                    && matches!(recv.kind(), "identifier" | "simple_identifier")
                                {
                                    let rname = recv.utf8_text(source).ok()?.trim();
                                    if self.types.get(rname).and_then(Option::as_deref).is_some()
                                        || self.imports.contains_key(rname)
                                    {
                                        return Some(evidence(rname, vars));
                                    }
                                }
                                if rgctl_plugin_helpers::is_fluent_builder_method(sel_text) {
                                    cur = recv;
                                    continue;
                                }
                            }
                            return None;
                        }
                        "identifier" | "simple_identifier" => {
                            let ident = cur.utf8_text(source).ok()?.trim();
                            let binding = visibility.binding_at(ident, cur.start_byte())?;
                            return self.parameters.get(&binding.identifier?).cloned();
                        }
                        _ => return None,
                    }
                }
                return None;
            }
            _ => return None,
        };
        Some(evidence(ty, vars))
    }
    fn has_member(&self, owner: &str, selector: &str) -> bool {
        let key = (owner.to_owned(), selector.to_owned());
        if let Some(found) = self.member_cache.borrow().get(&key) {
            return *found;
        }
        let mut pending = vec![owner];
        let mut seen = HashSet::new();
        while let Some(owner) = pending.pop() {
            if !seen.insert(owner) {
                continue;
            }
            if self
                .members
                .contains(&(owner.to_owned(), selector.to_owned()))
            {
                self.member_cache.borrow_mut().insert(key, true);
                return true;
            }
            if let Some(bases) = self.bases.get(owner) {
                pending.extend(bases.iter().map(String::as_str));
            }
        }
        self.member_cache.borrow_mut().insert(key, false);
        false
    }

    /// Member syntax enters extraction without selector preselection. Only a
    /// visible parameter type, applicable extension, or written namespace path
    /// can authorize its eventual declaration family.
    pub(crate) fn binding(node: Node<'_>) -> rgctl_plugin_api::CallBinding {
        if node
            .named_child(0)
            .is_some_and(|n| n.kind() == "navigation_expression")
        {
            rgctl_plugin_api::CallBinding::Receiver
        } else {
            rgctl_plugin_api::CallBinding::Named
        }
    }

    pub(crate) fn receiver(
        &self,
        node: Node<'_>,
        source: &[u8],
        owner: &Symbol,
        visibility: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        use rgctl_plugin_api::{CallBinding, CallDispatch, DispatchKind, QualifiedNameOrigin};
        let Some(navigation) = node
            .named_child(0)
            .filter(|n| n.kind() == "navigation_expression")
        else {
            return;
        };
        let (Some(receiver), Some(selector)) = (
            navigation.named_child(0),
            navigation.named_child(navigation.named_child_count().saturating_sub(1)),
        ) else {
            return;
        };
        let (Ok(receiver_text), Ok(selector_text)) =
            (receiver.utf8_text(source), selector.utf8_text(source))
        else {
            return;
        };
        let receiver_text = receiver_text.trim();
        let selector_text = selector_text.trim();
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
        let ty = self.expression(receiver, source, visibility, &vars);
        let bound = ty
            .as_ref()
            .and_then(|ty| ty.type_parameters.iter().find(|p| p.name == ty.spelling))
            .and_then(|p| (p.bounds.len() == 1).then(|| p.bounds[0].as_ref()));
        let nominal = ty.as_ref().map(|ty| bound.unwrap_or(ty.spelling.as_ref()));
        let lexical_type = owner
            .qualified_name
            .as_deref()
            .and_then(|name| name.rsplit_once('.'))
            .map(|(parent, _)| parent)
            .filter(|parent| self.types.get(*parent).and_then(Option::as_deref).is_some());
        let mut chain_owner: Option<String> = None;
        let mut chain_lookup: Option<rgctl_plugin_api::ReceiverTypeLookup> = None;
        let mut chain_unresolved_value = false;
        if ty.is_none() {
            if receiver.kind() == "navigation_expression" {
                match self.resolve_field_chain(receiver, source, lexical_type, visibility, &vars) {
                    Some(KotlinChainResult::Owner(o)) => chain_owner = Some(o),
                    Some(KotlinChainResult::External(lookup)) => chain_lookup = Some(lookup),
                    Some(KotlinChainResult::UnresolvedValue) => chain_unresolved_value = true,
                    None => {}
                }
            } else if matches!(receiver.kind(), "simple_identifier" | "identifier")
                && !visibility.contains(receiver_text, receiver.start_byte())
                && !matches!(receiver_text, "this" | "super")
                && let Some(lex) = lexical_type
                && let Some(raw_ty) = self
                    .fields
                    .get(lex)
                    .and_then(|m| m.get(receiver_text))
                    .map(AsRef::as_ref)
            {
                if let Some(q) = self.qualify_owner(raw_ty) {
                    chain_owner = Some(q);
                } else {
                    chain_lookup = Some(rgctl_plugin_api::ReceiverTypeLookup {
                        scopes: self.lookup_scopes(raw_ty),
                        field_chain: Vec::new(),
                    });
                }
            }
        }
        let canonical_receiver = nominal
            .map(|name| canonical_type(name, &self.types, &self.imports, self.package.as_deref()));
        // These Any contracts are members of every Kotlin value type;
        // an imported extension cannot replace them.
        let builtin_member = matches!(selector_text, "toString" | "hashCode" | "equals");
        let declared_owner = chain_owner
            .as_deref()
            .or_else(|| {
                nominal.and_then(|name| {
                    self.types
                        .get(name)
                        .and_then(Option::as_deref)
                        .or_else(|| self.imports.get(name).map(String::as_str))
                })
            })
            .or_else(|| {
                builtin_member
                    .then_some(canonical_receiver.as_deref())
                    .flatten()
            })
            .or_else(|| {
                matches!(receiver_text, "this" | "super")
                    .then_some(lexical_type)
                    .flatten()
            });
        let extension = if self.extensions.is_empty() {
            None
        } else {
            canonical_receiver.as_deref().and_then(|name| {
                let candidates = self
                    .extensions
                    .get(&(name.to_owned(), selector_text.to_owned()))?;
                let visible = |entry: &&(usize, usize, String)| {
                    entry.0 <= node.start_byte() && node.end_byte() <= entry.1
                };
                let selected = candidates
                    .iter()
                    .filter(visible)
                    .min_by_key(|entry| entry.1 - entry.0)?;
                candidates
                    .iter()
                    .filter(visible)
                    .filter(|entry| entry.1 - entry.0 == selected.1 - selected.0)
                    .all(|entry| entry.2 == selected.2)
                    .then_some(selected.2.as_str())
            })
        };
        for relation in relations
            .iter_mut()
            .filter(|r| r.relation_type == RelationType::Calls)
        {
            relation.call_binding = CallBinding::Receiver;
            relation.to_identity_discriminator = None;
            relation.inferred_callable_owner = false;
            let extension_target = extension.or_else(|| {
                nominal.and_then(|_| self.imports.get(selector_text).map(String::as_str))
            });
            let has_member = builtin_member
                || declared_owner.is_some_and(|owner| self.has_member(owner, selector_text));
            if let Some(lookup) = chain_lookup.as_ref() {
                relation.receiver_type_lookup = Some(Box::new(lookup.clone()));
                relation.dispatch = None;
                relation.to = selector_text.to_owned();
                relation.to_qualified_hint = None;
                relation.to_type_hint = None;
                continue;
            }
            if let Some(owner) = declared_owner.filter(|_| has_member || extension_target.is_none())
            {
                relation.dispatch = Some(Box::new(CallDispatch {
                    kind: if receiver_text == "super" {
                        DispatchKind::Parent
                    } else if receiver_text == "this" {
                        DispatchKind::SelfReceiver
                    } else {
                        DispatchKind::Receiver
                    },
                    owner: owner.into(),
                    selector: None,
                }));
                relation.to = selector_text.to_owned();
                relation.to_qualified_hint = Some(format!("{owner}.{selector_text}"));
                relation.to_type_hint = Some(owner.to_owned());
            } else if let Some(target) = extension_target {
                // The imported family is provisional. Shared resolution must
                // prove an extension declaration with this receiver signature.
                relation.extension_receiver_type = canonical_receiver.as_deref().map(Into::into);
                // Keep the declared owner so the shared hierarchy can give
                // cross-file inherited members priority over this extension.
                relation.dispatch = declared_owner.map(|owner| {
                    Box::new(CallDispatch {
                        kind: DispatchKind::Receiver,
                        owner: owner.into(),
                        selector: None,
                    })
                });
                relation.call_binding = CallBinding::Qualified;
                relation.to = selector_text.to_owned();
                relation.to_qualified_hint = Some(target.to_owned());
                relation.to_qualified_hint_origin = QualifiedNameOrigin::Native;
                relation.to_type_hint = None;
            } else if ty.is_none()
                && !chain_unresolved_value
                && !visibility.contains(receiver_text, receiver.start_byte())
                && !matches!(receiver_text, "this" | "super")
            {
                // No value binding exists: Kotlin's explicit package/type path
                // retains the whole written path, or qualifies a same-file/imported
                // object/type receiver against its declared FQN.
                let resolved_owner = self
                    .types
                    .get(receiver_text)
                    .and_then(Option::as_deref)
                    .or_else(|| self.imports.get(receiver_text).map(String::as_str));
                let target = if let Some(owner) = resolved_owner {
                    relation.to_type_hint = Some(owner.to_owned());
                    format!("{owner}.{selector_text}")
                } else {
                    navigation.utf8_text(source).unwrap_or("").trim().to_owned()
                };
                relation.call_binding = CallBinding::Qualified;
                relation.to = target.clone();
                relation.to_qualified_hint = Some(target);
                relation.to_qualified_hint_origin = QualifiedNameOrigin::Native;
            }
        }
    }

    fn qualify_owner(&self, raw: &str) -> Option<String> {
        let base = raw.split(['<', '?']).next().unwrap_or(raw).trim();
        if let Some(q) = self.types.get(base).and_then(Option::as_deref) {
            return Some(q.to_owned());
        }
        if let Some(q) = self.imports.get(base) {
            return Some(q.clone());
        }
        None
    }

    fn lookup_scopes(&self, raw: &str) -> Vec<Vec<Box<str>>> {
        let base = raw.split(['<', '?']).next().unwrap_or(raw).trim();
        let mut scopes = Vec::new();
        if let Some(q) = self.types.get(base).and_then(Option::as_deref) {
            scopes.push(vec![q.into()]);
        } else if let Some(q) = self.imports.get(base) {
            scopes.push(vec![q.as_str().into()]);
        } else if let Some(pkg) = self.package.as_deref().filter(|p| !p.is_empty()) {
            if base.contains('.') {
                scopes.push(vec![base.into()]);
            } else {
                scopes.push(vec![format!("{pkg}.{base}").into()]);
                scopes.push(vec![base.into()]);
            }
        } else {
            scopes.push(vec![base.into()]);
        }
        scopes
    }

    fn resolve_field_chain(
        &self,
        receiver: Node<'_>,
        source: &[u8],
        lexical_type: Option<&str>,
        visibility: &BindingVisibility<'_>,
        vars: &[SignatureTypeParameter],
    ) -> Option<KotlinChainResult> {
        let mut fields = [""; 16];
        let mut field_len = 0usize;
        let mut base = receiver;
        for _ in 0..16 {
            while matches!(
                base.kind(),
                "parenthesized_expression" | "postfix_expression"
            ) {
                base = base.named_child(0)?;
            }
            if base.kind() != "navigation_expression" {
                break;
            }
            let inner = base.named_child(0)?;
            let suffix = base.named_child(base.named_child_count().saturating_sub(1))?;
            let raw_field = suffix.utf8_text(source).ok()?.trim();
            let field_name = raw_field.trim_start_matches(['.', '?', ':']).trim();
            if field_name.is_empty() {
                return None;
            }
            fields[field_len] = field_name;
            field_len += 1;
            base = inner;
        }
        if field_len == 0 || base.kind() == "navigation_expression" {
            return None;
        }
        let fields = &mut fields[..field_len];
        fields.reverse();

        let base_text = base.utf8_text(source).ok()?.trim();
        // Resolve the root of the field chain.
        let (mut current_owner, is_known_value): (Option<String>, bool) = if base_text == "this" {
            (lexical_type.map(str::to_owned), true)
        } else if let Some(ty) = self.expression(base, source, visibility, vars) {
            let bound = ty
                .type_parameters
                .iter()
                .find(|p| p.name == ty.spelling)
                .and_then(|p| (p.bounds.len() == 1).then(|| p.bounds[0].as_ref()));
            let raw = bound.unwrap_or(ty.spelling.as_ref());
            let clean = clean_kotlin_field_type(raw)?;
            let resolved = self.qualify_owner(clean).unwrap_or_else(|| {
                canonical_type(clean, &self.types, &self.imports, self.package.as_deref())
                    .split(['<', '?'])
                    .next()
                    .unwrap_or(clean)
                    .to_owned()
            });
            (Some(resolved), true)
        } else if matches!(base.kind(), "simple_identifier" | "identifier")
            && !visibility.contains(base_text, base.start_byte())
            && let Some(lex) = lexical_type
            && let Some(raw_ty) = self
                .fields
                .get(lex)
                .and_then(|m| m.get(base_text))
                .map(AsRef::as_ref)
        {
            let resolved = self.qualify_owner(raw_ty).unwrap_or_else(|| {
                canonical_type(raw_ty, &self.types, &self.imports, self.package.as_deref())
                    .split(['<', '?'])
                    .next()
                    .unwrap_or(raw_ty)
                    .to_owned()
            });
            (Some(resolved), true)
        } else if visibility.contains(base_text, base.start_byte()) {
            return Some(KotlinChainResult::UnresolvedValue);
        } else {
            return None;
        };

        let mut owner = match current_owner.take() {
            Some(o) => o,
            None => {
                return is_known_value.then_some(KotlinChainResult::UnresolvedValue);
            }
        };

        for (idx, &field_name) in fields.iter().enumerate() {
            if let Some(next_raw) = self
                .fields
                .get(&owner)
                .and_then(|m| m.get(field_name))
                .map(AsRef::as_ref)
            {
                owner = self.qualify_owner(next_raw).unwrap_or_else(|| {
                    canonical_type(
                        next_raw,
                        &self.types,
                        &self.imports,
                        self.package.as_deref(),
                    )
                    .split(['<', '?'])
                    .next()
                    .unwrap_or(next_raw)
                    .to_owned()
                });
            } else if self.types.contains_key(&owner) && !self.bases.contains_key(&owner) {
                // Same-file class without base classes and no such property: fail closed.
                return Some(KotlinChainResult::UnresolvedValue);
            } else {
                let remaining = fields[idx..].iter().map(|f| (*f).into()).collect();
                return Some(KotlinChainResult::External(
                    rgctl_plugin_api::ReceiverTypeLookup {
                        scopes: self.lookup_scopes(&owner),
                        field_chain: remaining,
                    },
                ));
            }
        }
        if self.types.contains_key(&owner) {
            Some(KotlinChainResult::Owner(owner))
        } else {
            Some(KotlinChainResult::External(
                rgctl_plugin_api::ReceiverTypeLookup {
                    scopes: self.lookup_scopes(&owner),
                    field_chain: Vec::new(),
                },
            ))
        }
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
        let (arguments, type_arguments) =
            if let Some((_, ty, args)) = generic_invocation(node, source) {
                let argument = SignatureArgument {
                    ty: args
                        .named_child(0)
                        .and_then(|n| self.expression(n, source, visibility, &vars)),
                    ..Default::default()
                };
                (
                    vec![argument],
                    Some(vec![evidence(ty.utf8_text(source).unwrap_or(""), &vars)]),
                )
            } else {
                (arguments, type_arguments)
            };
        let signature = CallSignature {
            arguments,
            type_arguments,
            ..Default::default()
        };
        for relation in relations
            .iter_mut()
            .filter(|r| r.relation_type == RelationType::Calls)
        {
            if generic_invocation(node, source).is_some() {
                relation.explicit_generic_arity = Some(1);
            }
            relation.call_signature = Some(Box::new(signature.clone()));
        }
    }
}

/// The grammar parses a single written type argument followed by a parenthesized
/// value as comparison nodes. Kotlin's call grammar treats this token sequence
/// as a generic invocation; ordinary comparisons without the argument list do
/// not satisfy this shape. Keep the actual callee token and source call span.
pub(crate) fn generic_invocation<'a>(
    node: Node<'a>,
    source: &[u8],
) -> Option<(Node<'a>, Node<'a>, Node<'a>)> {
    if node.kind() != "binary_expression" {
        return None;
    }
    let left = node.child_by_field_name("left")?;
    let args = node.child_by_field_name("right")?;
    if left.kind() != "binary_expression" || args.kind() != "parenthesized_expression" {
        return None;
    }
    let head = left.child_by_field_name("left")?;
    let ty = left.child_by_field_name("right")?;
    if !matches!(head.kind(), "identifier" | "simple_identifier")
        || !matches!(
            ty.kind(),
            "identifier" | "simple_identifier" | "user_type" | "nullable_type"
        )
    {
        return None;
    }
    if std::str::from_utf8(source.get(head.end_byte()..ty.start_byte())?)
        .ok()?
        .trim()
        != "<"
        || std::str::from_utf8(source.get(ty.end_byte()..args.start_byte())?)
            .ok()?
            .trim()
            != ">"
    {
        return None;
    }
    Some((head, ty, args))
}
