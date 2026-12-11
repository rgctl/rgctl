//! PHP source hierarchy and receiver facts; graph resolution remains shared.
use rgctl_plugin_api::{
    BindingVisibility, CallDispatch, DispatchKind, HeritageKind, Relation, RelationType,
    SourceLocation, Symbol, SymbolType,
};
use std::{collections::HashMap, path::Path};
use tree_sitter::Node;

#[derive(Clone, Copy, Default)]
struct Site {
    owner: Option<usize>,
    function: Option<usize>,
}
struct TypeNames<'a> {
    imports: HashMap<&'a str, Vec<&'a Symbol>>,
}
impl<'a> TypeNames<'a> {
    fn new(symbols: &'a [Symbol]) -> Self {
        let mut imports: HashMap<_, Vec<_>> = HashMap::new();
        for symbol in symbols {
            if let Some(binding) = symbol.import_binding.as_deref()
                && binding.imported.is_none()
            {
                imports
                    .entry(binding.local.as_ref())
                    .or_default()
                    .push(symbol);
            }
        }
        Self { imports }
    }
    fn qualify(&self, raw: &str, namespace: Option<&str>, at: usize) -> Option<Box<str>> {
        let raw = raw.trim().trim_start_matches('?');
        if raw.is_empty() || raw.starts_with('$') || raw.contains(['|', '&', '(', ')']) {
            return None;
        }
        if raw.starts_with('\\') {
            return Some(raw.trim_start_matches('\\').into());
        }
        if let Some(relative) = raw.strip_prefix("namespace\\") {
            return Some(join(namespace, relative).into());
        }
        let (head, tail) = raw
            .split_once('\\')
            .map_or((raw, None), |(head, tail)| (head, Some(tail)));
        if let Some(imports) = self.imports.get(head) {
            let mut visible = imports.iter().filter(|symbol| {
                symbol.import_binding.as_deref().is_some_and(|binding| {
                    binding
                        .scope
                        .is_none_or(|(start, end)| start as usize <= at && at < end as usize)
                })
            });
            if let Some(import) = visible.next() {
                if visible.next().is_some() {
                    return None;
                }
                let binding = import.import_binding.as_deref()?;
                return Some(
                    tail.map_or_else(
                        || binding.target.to_string(),
                        |tail| format!("{}\\{tail}", binding.target),
                    )
                    .into(),
                );
            }
        }
        if matches!(
            raw.to_ascii_lowercase().as_str(),
            "int"
                | "float"
                | "string"
                | "bool"
                | "array"
                | "object"
                | "mixed"
                | "callable"
                | "iterable"
                | "void"
                | "never"
                | "null"
                | "false"
                | "true"
        ) {
            return None;
        }
        Some(join(namespace, raw).into())
    }
}
fn join(namespace: Option<&str>, name: &str) -> String {
    namespace
        .filter(|namespace| !namespace.is_empty())
        .map_or_else(
            || name.to_owned(),
            |namespace| format!("{namespace}\\{name}"),
        )
}
fn qualified(symbol: &Symbol) -> &str {
    symbol.qualified_name.as_deref().unwrap_or(&symbol.name)
}
fn namespace(name: &str) -> Option<&str> {
    name.rsplit_once('\\').map(|(namespace, _)| namespace)
}
fn is_type(symbol: &Symbol) -> bool {
    matches!(
        symbol.symbol_type,
        SymbolType::Class | SymbolType::Interface | SymbolType::Enum
    )
}
pub(crate) struct Facts<'a> {
    symbols: &'a [Symbol],
    names: TypeNames<'a>,
    sites: HashMap<usize, Site>,
    parameter_types: HashMap<(usize, usize), Box<str>>,
    inheritance: Vec<Relation>,
}
impl<'a> Facts<'a> {
    pub(crate) fn new(root: Node<'_>, source: &[u8], file: &Path, symbols: &'a [Symbol]) -> Self {
        let names = TypeNames::new(symbols);
        let mut facts = Self {
            symbols,
            names,
            sites: HashMap::new(),
            parameter_types: HashMap::new(),
            inheritance: Vec::new(),
        };
        let declarations: HashMap<_, _> = symbols
            .iter()
            .enumerate()
            .filter_map(|(index, symbol)| {
                Some((
                    (symbol.start_byte? as usize, symbol.end_byte? as usize),
                    index,
                ))
            })
            .collect();
        let mut pending = vec![(root, Site::default(), 0usize)];
        while let Some((node, mut site, depth)) = pending.pop() {
            if depth > 2048 {
                continue;
            }
            if let Some(&index) = declarations.get(&(node.start_byte(), node.end_byte())) {
                let symbol = &symbols[index];
                if is_type(symbol)
                    && matches!(
                        node.kind(),
                        "class_declaration"
                            | "interface_declaration"
                            | "trait_declaration"
                            | "enum_declaration"
                    )
                {
                    site.owner = Some(index);
                    facts.collect_hierarchy(node, source, file, symbol);
                }
                if matches!(
                    node.kind(),
                    "function_definition"
                        | "method_declaration"
                        | "anonymous_function"
                        | "arrow_function"
                ) && symbol.symbol_type == SymbolType::Function
                {
                    site.function = Some(index);
                }
            }
            if rgctl_plugin_api::PHP_CALL_KINDS.contains(&node.kind()) {
                facts.sites.insert(node.id(), site);
            }
            if matches!(
                node.kind(),
                "simple_parameter"
                    | "optional_parameter"
                    | "property_promotion_parameter"
                    | "variadic_parameter"
            ) && let (Some(name), Some(ty)) = (
                node.child_by_field_name("name"),
                node.child_by_field_name("type"),
            ) && let Ok(raw) = ty.utf8_text(source)
                && let Some(ty) =
                    facts
                        .names
                        .qualify(raw, facts.site_namespace(site), node.start_byte())
            {
                facts
                    .parameter_types
                    .insert((name.start_byte(), name.end_byte()), ty);
            }
            for index in (0..node.named_child_count()).rev() {
                if let Some(child) = node.named_child(index) {
                    pending.push((child, site, depth + 1));
                }
            }
        }
        facts
    }
    fn site_owner(&self, site: Site) -> Option<&str> {
        site.function
            .and_then(|index| self.symbols.get(index))
            .and_then(|symbol| symbol.dispatch_owner.as_deref())
            .or_else(|| {
                site.owner
                    .and_then(|index| self.symbols.get(index))
                    .map(qualified)
            })
    }
    fn site_namespace(&self, site: Site) -> Option<&str> {
        site.owner
            .or(site.function)
            .and_then(|index| self.symbols.get(index))
            .and_then(|symbol| namespace(qualified(symbol)))
    }
    fn collect_hierarchy(&mut self, node: Node<'_>, source: &[u8], file: &Path, symbol: &Symbol) {
        let owner = qualified(symbol);
        for clause in node.named_children(&mut node.walk()) {
            let (relation_type, heritage_kind) = match clause.kind() {
                "base_clause" => (
                    RelationType::Extends,
                    if symbol.symbol_type == SymbolType::Interface {
                        HeritageKind::Interface
                    } else {
                        HeritageKind::Class
                    },
                ),
                "class_interface_clause" => (RelationType::Implements, HeritageKind::Interface),
                _ => continue,
            };
            for name in clause
                .named_children(&mut clause.walk())
                .filter(|name| matches!(name.kind(), "name" | "qualified_name" | "relative_name"))
            {
                let Some(target) = name
                    .utf8_text(source)
                    .ok()
                    .and_then(|raw| self.names.qualify(raw, namespace(owner), name.start_byte()))
                else {
                    continue;
                };
                self.inheritance.push(Relation {
                    from: owner.into(),
                    to: name
                        .utf8_text(source)
                        .unwrap_or("")
                        .trim_start_matches('\\')
                        .into(),
                    to_qualified_hint: Some(target.into()),
                    relation_type,
                    heritage_kind: Some(heritage_kind),
                    language: Some(std::borrow::Cow::Borrowed("php")),
                    location: SourceLocation {
                        file: file.to_string_lossy().into_owned(),
                        start_line: name.start_position().row + 1,
                        end_line: name.end_position().row + 1,
                        start_column: name.start_position().column,
                        end_column: name.end_position().column,
                    },
                    ..Default::default()
                });
            }
        }
        if symbol.symbol_type == SymbolType::Class
            && let Some(body) = node.child_by_field_name("body")
        {
            for declaration in body
                .named_children(&mut body.walk())
                .filter(|child| child.kind() == "use_declaration")
            {
                for name in declaration
                    .named_children(&mut declaration.walk())
                    .filter(|name| {
                        matches!(name.kind(), "name" | "qualified_name" | "relative_name")
                    })
                {
                    let Some(target) = name.utf8_text(source).ok().and_then(|raw| {
                        self.names.qualify(raw, namespace(owner), name.start_byte())
                    }) else {
                        continue;
                    };
                    self.inheritance.push(Relation {
                        from: owner.into(),
                        to: name
                            .utf8_text(source)
                            .unwrap_or("")
                            .trim_start_matches('\\')
                            .into(),
                        to_qualified_hint: Some(target.into()),
                        relation_type: RelationType::Uses,
                        language: Some(std::borrow::Cow::Borrowed("php")),
                        location: SourceLocation {
                            file: file.to_string_lossy().into_owned(),
                            start_line: name.start_position().row + 1,
                            end_line: name.end_position().row + 1,
                            start_column: name.start_position().column,
                            end_column: name.end_position().column,
                        },
                        ..Default::default()
                    });
                }
            }
        }
    }
    pub(crate) fn function(&self, node: Node<'_>) -> Option<&'a Symbol> {
        self.sites
            .get(&node.id())?
            .function
            .and_then(|index| self.symbols.get(index))
    }
    pub(crate) fn append_hierarchy(&mut self, relations: &mut Vec<Relation>) {
        relations.append(&mut self.inheritance);
    }
    pub(crate) fn annotate(
        &self,
        node: Node<'_>,
        source: &[u8],
        visibility: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        if !matches!(
            node.kind(),
            "scoped_call_expression" | "member_call_expression" | "nullsafe_member_call_expression"
        ) {
            return;
        }
        let Some(site) = self.sites.get(&node.id()).copied() else {
            return;
        };
        let Some(name) = node
            .child_by_field_name("name")
            .filter(|name| name.kind() == "name")
            .and_then(|name| name.utf8_text(source).ok())
        else {
            return;
        };
        let owner = self.site_owner(site);
        let resolved = if node.kind() == "scoped_call_expression" {
            node.child_by_field_name("scope")
                .and_then(|scope| scope.utf8_text(source).ok())
                .and_then(|scope| match scope.to_ascii_lowercase().as_str() {
                    "self" => {
                        owner.map(|owner| (DispatchKind::SelfReceiver, Box::<str>::from(owner)))
                    }
                    "parent" => owner.map(|owner| (DispatchKind::Parent, Box::<str>::from(owner))),
                    "static" => None,
                    _ => self
                        .names
                        .qualify(scope, self.site_namespace(site), node.start_byte())
                        .map(|owner| (DispatchKind::Receiver, owner)),
                })
        } else {
            node.child_by_field_name("object").and_then(|receiver| {
                let raw = receiver.utf8_text(source).ok()?;
                if raw == "$this" {
                    return owner
                        .map(|owner| (DispatchKind::SelfReceiver, Box::<str>::from(owner)));
                }
                if receiver.kind() != "variable_name" {
                    return None;
                }
                let binding =
                    visibility.binding_at(raw.trim_start_matches('$'), receiver.start_byte())?;
                self.parameter_types
                    .get(&binding.identifier?)
                    .cloned()
                    .map(|owner| (DispatchKind::Receiver, owner))
            })
        };
        for relation in relations
            .iter_mut()
            .filter(|relation| relation.relation_type == RelationType::Calls)
        {
            relation.to = name.into();
            relation.to_identity_discriminator = None;
            relation.argument_identity_discriminator = None;
            relation.inferred_callable_owner = false;
            relation.fallback_qualified_hint = None;
            if let Some((kind, owner)) = &resolved {
                relation.to_qualified_hint = Some(format!("{owner}.{name}"));
                relation.to_type_hint = Some(owner.to_string());
                relation.dispatch = Some(Box::new(CallDispatch {
                    kind: *kind,
                    owner: owner.clone(),
                    selector: None,
                }));
                relation.indirect_call = false;
                relation.exact_callable_resolution = true;
            } else {
                relation.to_qualified_hint = None;
                relation.to_type_hint = None;
                relation.dispatch = None;
                relation.indirect_call = true;
            }
        }
    }
}
