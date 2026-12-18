//! Source member slots and exposed call contracts are different TS identities.
//! Runtime override families are resolved by the shared authoritative resolver;
//! this per-file index only selects an exposed declaration at a proven receiver.
use rgctl_plugin_api::{
    BindingVisibility, CallBinding, Relation, RelationType, Symbol, SymbolType,
};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

fn is_type(symbol: &Symbol) -> bool {
    matches!(
        symbol.symbol_type,
        SymbolType::Class | SymbolType::Interface
    )
}

fn type_names(symbols: &[Symbol]) -> HashMap<String, Option<usize>> {
    let mut names = HashMap::new();
    for (index, symbol) in symbols.iter().enumerate().filter(|(_, s)| is_type(s)) {
        for name in [Some(symbol.name.as_str()), symbol.qualified_name.as_deref()]
            .into_iter()
            .flatten()
        {
            names
                .entry(name.to_owned())
                .and_modify(|old| {
                    if *old != Some(index) {
                        *old = None;
                    }
                })
                .or_insert(Some(index));
        }
    }
    names
}

/// Stamp the actual type declaration's QName, rather than reconstructing a
/// namespace from a method spelling. Repository/cache rebasing keeps this link.
pub(crate) fn stamp_owners(symbols: &mut [Symbol]) {
    let names = type_names(symbols);
    let owners: Vec<_> = symbols
        .iter()
        .map(|symbol| {
            if !matches!(
                symbol.symbol_type,
                SymbolType::Function | SymbolType::Method
            ) || symbol.qualified_name_origin != rgctl_plugin_api::QualifiedNameOrigin::Native
            {
                return None;
            }
            let (owner, _) = symbol.qualified_name.as_deref()?.rsplit_once('.')?;
            let index = names.get(owner).copied().flatten()?;
            symbols[index]
                .qualified_name
                .clone()
                .map(String::into_boxed_str)
        })
        .collect();
    for (symbol, owner) in symbols.iter_mut().zip(owners) {
        symbol.dispatch_owner = owner;
    }
}

/// A bare heritage spelling can be exact within this source module even when
/// another file declares the same type name. Preserve that local evidence.
pub(crate) fn qualify_heritage(symbols: &[Symbol], relations: &mut [Relation]) {
    let names = type_names(symbols);
    for relation in relations {
        if !matches!(
            relation.relation_type,
            RelationType::Extends | RelationType::Implements
        ) {
            continue;
        }
        let target = relation
            .to_qualified_hint
            .as_deref()
            .unwrap_or(&relation.to);
        if let Some(index) = names.get(target).copied().flatten() {
            relation
                .to_qualified_hint
                .clone_from(&symbols[index].qualified_name);
            relation.to_qualified_hint_origin = symbols[index].qualified_name_origin;
        }
    }
}

#[derive(Hash, Eq, PartialEq)]
struct Slot {
    owner: usize,
    name: String,
    static_member: bool,
}

// Keep the source type-variable spelling separate from its normalized callable
// identity ($T0, ...). Only a simple, explicitly declared bound authorizes a
// contract; an unconstrained variable must not capture a same-named class.
fn generic_bounds(root: Node<'_>, source: &[u8]) -> HashMap<u32, HashMap<String, Option<String>>> {
    let mut bounds = HashMap::new();
    if !source.windows(7).any(|w| w == b"extends") {
        return bounds;
    }
    let mut pending = vec![(root, 0usize)];
    while let Some((node, depth)) = pending.pop() {
        if depth > 2048 {
            continue;
        }
        if let Some(parameters) = node.child_by_field_name("type_parameters") {
            let mut local = HashMap::new();
            let mut cursor = parameters.walk();
            for parameter in parameters.named_children(&mut cursor) {
                let Some(name) = parameter
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(source).ok())
                else {
                    continue;
                };
                let bound = parameter
                    .child_by_field_name("constraint")
                    .and_then(|constraint| constraint.named_child(0))
                    .filter(|bound| {
                        matches!(bound.kind(), "type_identifier" | "nested_type_identifier")
                    })
                    .and_then(|bound| bound.utf8_text(source).ok())
                    .map(str::to_owned);
                local.insert(name.to_owned(), bound);
            }
            if let Ok(start) = u32::try_from(node.start_byte()) {
                bounds.insert(start, local);
            }
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            pending.push((child, depth + 1));
        }
    }
    bounds
}

pub(crate) struct CallContracts {
    types: HashMap<String, Option<usize>>,
    fields: HashMap<usize, HashMap<Box<str>, Box<str>>>,
    slots: HashMap<Slot, Vec<usize>>,
    callers: HashMap<String, Vec<usize>>,
    parameters: HashMap<(usize, String), String>,
    namespaces: HashSet<String>,
    named: HashMap<String, Vec<usize>>,
    top_level_named: HashMap<String, Vec<usize>>,
    prototype_methods:
        HashMap<(String, String), Option<(String, rgctl_plugin_api::QualifiedNameOrigin)>>,
}

enum TsChainTarget {
    Local(usize),
    External(rgctl_plugin_api::ReceiverTypeLookup),
}

fn clean_ts_type_name(raw: &str) -> Option<&str> {
    let mut s = raw.trim();
    if s.contains('|') {
        let mut chosen = None;
        for part in s.split('|').map(str::trim) {
            if part.is_empty() || matches!(part, "null" | "undefined") {
                continue;
            }
            if chosen.is_some() {
                return None;
            }
            chosen = Some(part);
        }
        s = chosen?;
    }
    if let Some(lt) = s.find('<') {
        s = s[..lt].trim();
    }
    let s = s.trim_end_matches(['?', '!']).trim();
    let tail = s.rsplit('.').next().unwrap_or(s);
    if !rgctl_plugin_helpers::is_user_type_name(tail) {
        return None;
    }
    Some(s)
}

impl CallContracts {
    pub(crate) fn new(
        symbols: &[Symbol],
        root: Node<'_>,
        source: &[u8],
        _file_module: String,
    ) -> Self {
        let types = type_names(symbols);
        let bounds = generic_bounds(root, source);
        let prototype_methods = collect_prototype_methods(root, source, symbols);
        let mut fields = HashMap::<usize, HashMap<Box<str>, Box<str>>>::new();
        for (i, symbol) in symbols.iter().enumerate().filter(|(_, s)| is_type(s)) {
            if symbol.fields.is_empty() {
                continue;
            }
            let entry = fields.entry(i).or_default();
            for field in &symbol.fields {
                if let Some(raw_ty) = field.field_type.as_deref()
                    && let Some(clean) = clean_ts_type_name(raw_ty)
                {
                    entry.insert(field.name.as_str().into(), clean.into());
                }
            }
        }
        let mut index = Self {
            types,
            fields,
            slots: HashMap::new(),
            callers: HashMap::new(),
            parameters: HashMap::new(),
            namespaces: symbols
                .iter()
                .filter(|s| s.symbol_type == SymbolType::Module)
                .flat_map(|s| [Some(s.name.clone()), s.qualified_name.clone()])
                .flatten()
                .collect(),
            named: HashMap::new(),
            top_level_named: HashMap::new(),
            prototype_methods,
        };
        for (i, symbol) in symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| matches!(s.symbol_type, SymbolType::Function | SymbolType::Method))
        {
            if symbol.dispatch_owner.is_none() {
                if symbol.qualified_name.is_none()
                    || (symbol.qualified_name_origin == rgctl_plugin_api::QualifiedNameOrigin::File
                        && symbol.qualified_name.as_deref().is_none_or(|q| {
                            // Top-level free functions have at most one `.` (`file_module.name`).
                            q.strip_suffix(&symbol.name)
                                .and_then(|prefix| prefix.strip_suffix('.'))
                                .is_none_or(|owner| !owner.contains('.'))
                        }))
                {
                    index
                        .top_level_named
                        .entry(symbol.name.clone())
                        .or_default()
                        .push(i);
                }
                if let Some(qualified) = &symbol.qualified_name {
                    index.named.entry(qualified.clone()).or_default().push(i);
                }
            }
            index
                .callers
                .entry(
                    symbol
                        .qualified_name
                        .as_deref()
                        .unwrap_or(&symbol.name)
                        .into(),
                )
                .or_default()
                .push(i);
            for parameter in &symbol.parameters {
                if let Some(ty) = &parameter.param_type {
                    let bound = symbol
                        .start_byte
                        .and_then(|start| bounds.get(&start))
                        .and_then(|local| local.get(ty.trim()));
                    let ty = match bound {
                        Some(Some(bound)) => bound,
                        Some(None) => continue,
                        None => ty,
                    };
                    index
                        .parameters
                        .insert((i, parameter.name.clone()), ty.clone());
                }
            }
            let owner = symbol
                .dispatch_owner
                .as_deref()
                .and_then(|o| index.types.get(o))
                .copied()
                .flatten();
            if let Some(owner) = owner {
                index
                    .slots
                    .entry(Slot {
                        owner,
                        name: symbol.name.clone(),
                        static_member: symbol
                            .identity_discriminator_str()
                            .is_some_and(|d| d.starts_with("static:")),
                    })
                    .or_default()
                    .push(i);
            }
        }
        index
    }

    fn infer_fluent_owner(
        &self,
        mut expr: Node<'_>,
        source: &[u8],
        caller: Option<usize>,
        symbols: &[Symbol],
        values: &BindingVisibility<'_>,
    ) -> Option<usize> {
        if self.types.is_empty()
            || !matches!(
                expr.kind(),
                "new_expression"
                    | "call_expression"
                    | "parenthesized_expression"
                    | "await_expression"
                    | "non_null_expression"
                    | "as_expression"
                    | "satisfies_expression"
            )
        {
            return None;
        }
        for _ in 0..32 {
            match expr.kind() {
                "parenthesized_expression" | "await_expression" | "non_null_expression" => {
                    expr = expr.named_child(0)?;
                }
                "as_expression" | "satisfies_expression" => {
                    let ty = expr
                        .child_by_field_name("type")
                        .or_else(|| expr.named_child(1))?;
                    let raw = rgctl_plugin_helpers::type_name_from_node(ty, source)?;
                    let simple = rgctl_plugin_helpers::simple_type_name(&raw);
                    return self
                        .types
                        .get(raw.as_str())
                        .or_else(|| self.types.get(simple.as_str()))
                        .copied()
                        .flatten();
                }
                "new_expression" => {
                    let ctor = expr.child_by_field_name("constructor")?;
                    let raw = rgctl_plugin_helpers::type_name_from_node(ctor, source)?;
                    let simple = rgctl_plugin_helpers::simple_type_name(&raw);
                    return self
                        .types
                        .get(raw.as_str())
                        .or_else(|| self.types.get(simple.as_str()))
                        .copied()
                        .flatten();
                }
                "call_expression" => {
                    let func = expr.child_by_field_name("function")?;
                    if func.kind() != "member_expression" {
                        return None;
                    }
                    let method = func
                        .child_by_field_name("property")
                        .and_then(|p| p.utf8_text(source).ok())
                        .map(str::trim)?;
                    let inner = func.child_by_field_name("object")?;
                    if rgctl_plugin_helpers::is_factory_constructor_method(method)
                        && let Some(raw) = rgctl_plugin_helpers::type_name_from_node(inner, source)
                    {
                        let simple = rgctl_plugin_helpers::simple_type_name(&raw);
                        if let Some(Some(owner)) = self
                            .types
                            .get(raw.as_str())
                            .or_else(|| self.types.get(simple.as_str()))
                            .copied()
                        {
                            return Some(owner);
                        }
                    }
                    if rgctl_plugin_helpers::is_fluent_builder_method(method) {
                        expr = inner;
                        continue;
                    }
                    return None;
                }
                "identifier" => {
                    let ident = expr.utf8_text(source).ok()?.trim();
                    let b = values.binding_at(ident, expr.start_byte())?;
                    let i = caller?;
                    let sym = &symbols[i];
                    let formal = Some(b.visibility.0 as u32) == sym.start_byte
                        && Some(b.visibility.1 as u32) == sym.end_byte;
                    if formal && let Some(ty) = self.parameters.get(&(i, ident.to_owned())) {
                        return self.types.get(ty.trim()).copied().flatten();
                    }
                    return None;
                }
                _ => return None,
            }
        }
        None
    }

    pub(crate) fn annotate(
        &self,
        node: Node<'_>,
        source: &[u8],
        symbols: &[Symbol],
        values: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        let Some(function) = node.child_by_field_name("function") else {
            return;
        };
        if function.kind() == "identifier" {
            self.annotate_named(node, function, source, symbols, values, relations);
            return;
        }
        if function.kind() != "member_expression" {
            return;
        }
        let Some(object) = function.child_by_field_name("object") else {
            return;
        };
        let Some(property) = function.child_by_field_name("property") else {
            return;
        };
        if property.kind() != "property_identifier" {
            return;
        }
        let Ok(receiver) = object.utf8_text(source) else {
            return;
        };
        let Ok(name) = property.utf8_text(source) else {
            return;
        };
        for relation in relations.iter_mut().filter(|r| {
            r.relation_type == RelationType::Calls
                && r.import_call.is_none()
                && r.call_binding != CallBinding::Qualified
        }) {
            // Preserve earlier exact language-owned proofs. Generic QName or
            // type hints alone are guesses and cannot authorize a receiver.
            if (relation.lexical_callable_target && relation.to_identity_discriminator.is_some())
                || relation.dispatch.is_some()
            {
                continue;
            }
            let caller = self.callers.get(&relation.from).and_then(|indices| {
                let mut matching = indices.iter().copied().filter(|&i| {
                    symbols[i]
                        .start_byte
                        .is_some_and(|start| start as usize <= node.start_byte())
                        && symbols[i]
                            .end_byte
                            .is_some_and(|end| node.end_byte() <= end as usize)
                        && relation.from_identity_discriminator_str().is_none_or(|d| {
                            symbols[i].identity_discriminator_str().unwrap_or("") == d
                        })
                });
                let first = matching.next()?;
                matching.next().is_none().then_some(first)
            });
            if let Some(caller) = caller {
                rgctl_plugin_helpers::callable_identity::call(
                    node,
                    source,
                    rgctl_plugin_helpers::callable_identity::Policy::Typescript,
                    Some(&symbols[caller]),
                    std::slice::from_mut(relation),
                );
            }
            let binding = values.binding_at(receiver, node.start_byte());
            let typed = if self.parameters.is_empty() {
                None
            } else {
                caller.and_then(|i| {
                    let symbol = &symbols[i];
                    let formal = binding.is_some_and(|binding| {
                        Some(binding.visibility.0 as u32) == symbol.start_byte
                            && Some(binding.visibility.1 as u32) == symbol.end_byte
                    });
                    formal
                        .then(|| self.parameters.get(&(i, receiver.to_owned())))
                        .flatten()
                })
            };
            let selected_type = typed.and_then(|ty| self.types.get(ty.trim()).copied().flatten());
            let mut external_lookup: Option<rgctl_plugin_api::ReceiverTypeLookup> = None;
            let (owner, static_member) = if let Some(owner) = selected_type {
                (Some(owner), false)
            } else if object.kind() == "identifier" && binding.is_none() {
                (self.types.get(receiver).copied().flatten(), true)
            } else if object.kind() == "this" {
                (
                    caller
                        .and_then(|i| symbols[i].dispatch_owner.as_deref())
                        .and_then(|o| self.types.get(o).copied().flatten()),
                    caller.is_some_and(|i| {
                        symbols[i]
                            .identity_discriminator_str()
                            .is_some_and(|d| d.starts_with("static:"))
                    }),
                )
            } else if object.kind() == "member_expression" {
                match self.resolve_member_chain(object, source, caller, symbols, values) {
                    Some(TsChainTarget::Local(owner)) => (Some(owner), false),
                    Some(TsChainTarget::External(lookup)) => {
                        external_lookup = Some(lookup);
                        (None, false)
                    }
                    None => (None, false),
                }
            } else if let Some(owner) =
                self.infer_fluent_owner(object, source, caller, symbols, values)
            {
                (Some(owner), false)
            } else {
                (None, false)
            };
            let Some(owner) = owner else {
                if let Some(lookup) = external_lookup {
                    relation.call_binding = CallBinding::Receiver;
                    relation.to = name.into();
                    relation.to_qualified_hint = None;
                    relation.to_type_hint = None;
                    relation.to_identity_discriminator = None;
                    relation.lexical_callable_target = false;
                    relation.indirect_call = false;
                    relation.dispatch = None;
                    relation.receiver_type_lookup = Some(Box::new(lookup));
                    continue;
                }
                if !self.prototype_methods.is_empty()
                    && object.kind() == "this"
                    && let Some(caller_idx) = caller
                    && let Some(Some((target_qn, origin))) = self
                        .prototype_methods
                        .get(&(symbols[caller_idx].name.clone(), name.to_owned()))
                {
                    relation.call_binding = CallBinding::Qualified;
                    relation.to_qualified_hint = Some(target_qn.clone());
                    relation.to_qualified_hint_origin = *origin;
                    continue;
                }
                // Do not capture a global or a static class hidden by a value.
                // Import/namespace policies run separately after this selector.
                if binding.is_none() && self.namespaces.contains(receiver) {
                    continue;
                }
                relation.call_binding = CallBinding::Receiver;
                relation.to_identity_discriminator = None;
                relation.lexical_callable_target = false;
                continue;
            };
            let family = self.slots.get(&Slot {
                owner,
                name: name.into(),
                static_member,
            });
            let selected = family.and_then(|family| {
                let declarations = family
                    .iter()
                    .any(|&i| symbols[i].callable_role_str() == Some("declaration"));
                let arguments = relation.argument_identity_discriminator_str();
                let mut matches = family.iter().copied().filter(|&i| {
                    let s = &symbols[i];
                    (s.callable_role_str() == Some("declaration")) == declarations
                        && (!declarations
                            || arguments.is_some_and(|a| s.parameter_identity_str() == Some(a)))
                });
                let first = matches.next()?;
                matches.next().is_none().then_some(first)
            });
            if let Some(selected) = selected {
                let target = &symbols[selected];
                let qualified = target.qualified_name.as_deref().unwrap_or(&target.name);
                relation.to = qualified.into();
                relation.to_qualified_hint = Some(qualified.into());
                relation.to_identity_discriminator =
                    Some(target.identity_discriminator_str().unwrap_or("").into());
                relation.to_type_hint = None;
                relation.inferred_callable_owner = false;
                relation.dispatch = None;
                relation.lexical_callable_target = true;
                relation.indirect_call = false;
                relation.exact_callable_resolution = true;
                relation.call_binding = CallBinding::Receiver;
            } else {
                relation.call_binding = CallBinding::Receiver;
                relation.to_identity_discriminator = None;
                relation.lexical_callable_target = false;
            }
        }
    }

    fn resolve_member_chain(
        &self,
        object: Node<'_>,
        source: &[u8],
        caller: Option<usize>,
        symbols: &[Symbol],
        values: &BindingVisibility<'_>,
    ) -> Option<TsChainTarget> {
        let mut fields = [""; 16];
        let mut field_len = 0usize;
        let mut base = object;
        for _ in 0..16 {
            while matches!(
                base.kind(),
                "parenthesized_expression" | "non_null_expression" | "await_expression"
            ) {
                base = base.named_child(0)?;
            }
            if base.kind() != "member_expression" {
                break;
            }
            let prop = base.child_by_field_name("property")?;
            if !matches!(
                prop.kind(),
                "property_identifier" | "private_property_identifier"
            ) {
                return None;
            }
            let field_name = prop.utf8_text(source).ok()?.trim();
            if field_name.is_empty() {
                return None;
            }
            fields[field_len] = field_name;
            field_len += 1;
            base = base.child_by_field_name("object")?;
        }
        if field_len == 0 || base.kind() == "member_expression" {
            return None;
        }
        let fields = &mut fields[..field_len];
        fields.reverse();

        // Resolve chain root to either a same-file owner index or an external type name.
        enum Root<'a> {
            Local(usize),
            External(&'a str),
        }
        let root = if base.kind() == "this" {
            let owner = caller
                .and_then(|i| symbols[i].dispatch_owner.as_deref())
                .and_then(|o| self.types.get(o).copied().flatten())?;
            Root::Local(owner)
        } else if base.kind() == "identifier" {
            let ident = base.utf8_text(source).ok()?.trim();
            let b = values.binding_at(ident, base.start_byte())?;
            let i = caller?;
            let sym = &symbols[i];
            let formal = Some(b.visibility.0 as u32) == sym.start_byte
                && Some(b.visibility.1 as u32) == sym.end_byte;
            if !formal {
                return None;
            }
            let raw_ty = self.parameters.get(&(i, ident.to_owned()))?;
            let clean = clean_ts_type_name(raw_ty)?;
            if let Some(owner) = self.types.get(clean).copied().flatten() {
                Root::Local(owner)
            } else {
                Root::External(clean)
            }
        } else if let Some(owner) = self.infer_fluent_owner(base, source, caller, symbols, values) {
            Root::Local(owner)
        } else if base.kind() == "new_expression" {
            let ctor = base.child_by_field_name("constructor")?;
            let raw = ctor.utf8_text(source).ok()?.trim();
            let clean = clean_ts_type_name(raw)?;
            if let Some(owner) = self.types.get(clean).copied().flatten() {
                Root::Local(owner)
            } else {
                Root::External(clean)
            }
        } else {
            return None;
        };

        let mut current = match root {
            Root::Local(owner) => owner,
            Root::External(type_name) => {
                return Some(TsChainTarget::External(
                    rgctl_plugin_api::ReceiverTypeLookup {
                        scopes: vec![vec![type_name.into()]],
                        field_chain: fields.iter().map(|f| (*f).into()).collect(),
                    },
                ));
            }
        };

        for (idx, &field_name) in fields.iter().enumerate() {
            let next_type = self.fields.get(&current)?.get(field_name)?.as_ref();
            if let Some(next_owner) = self.types.get(next_type).copied().flatten() {
                current = next_owner;
            } else {
                let remaining = fields[idx + 1..].iter().map(|f| (*f).into()).collect();
                return Some(TsChainTarget::External(
                    rgctl_plugin_api::ReceiverTypeLookup {
                        scopes: vec![vec![next_type.into()]],
                        field_chain: remaining,
                    },
                ));
            }
        }
        Some(TsChainTarget::Local(current))
    }

    fn annotate_named(
        &self,
        node: Node<'_>,
        function: Node<'_>,
        source: &[u8],
        symbols: &[Symbol],
        values: &BindingVisibility<'_>,
        relations: &mut [Relation],
    ) {
        let Ok(name) = function.utf8_text(source) else {
            return;
        };
        // A visible parameter/value binding already owns this call. Its exact
        // callable identity or unresolved callback policy was applied earlier.
        if values.binding_at(name, node.start_byte()).is_some() {
            return;
        }
        for relation in relations.iter_mut().filter(|relation| {
            relation.relation_type == RelationType::Calls
                && relation.call_binding == CallBinding::Named
                && !relation.indirect_call
                && relation.import_call.is_none()
        }) {
            let caller_is_file_rooted = self
                .callers
                .get(&relation.from)
                .and_then(|indices| {
                    indices.iter().copied().find(|&i| {
                        symbols[i]
                            .start_byte
                            .is_some_and(|start| start as usize <= node.start_byte())
                            && symbols[i]
                                .end_byte
                                .is_some_and(|end| node.end_byte() <= end as usize)
                    })
                })
                .is_some_and(|i| {
                    symbols[i].qualified_name.is_none()
                        || symbols[i].qualified_name_origin
                            == rgctl_plugin_api::QualifiedNameOrigin::File
                });
            let mut scope = relation.from.as_str();
            let mut family = None;
            for _ in 0..2048 {
                if let Some(candidate) = self.named.get(&format!("{scope}.{name}")) {
                    // Never allow a file-module prefix (e.g. `app.run`) to capture
                    // a `Native`/`Lexical` namespace member (`namespace app { function helper }`).
                    let matches_scope_origin = !caller_is_file_rooted
                        || candidate.iter().any(|&i| {
                            symbols[i].qualified_name_origin
                                == rgctl_plugin_api::QualifiedNameOrigin::File
                        });
                    if matches_scope_origin {
                        family = Some(candidate);
                        break;
                    }
                }
                let Some((parent, _)) = scope.rsplit_once('.') else {
                    break;
                };
                scope = parent;
            }
            let family = family.or_else(|| self.top_level_named.get(name));
            let Some(family) = family else {
                continue;
            };
            let declarations = family
                .iter()
                .any(|&i| symbols[i].callable_role_str() == Some("declaration"));
            let arguments = relation.argument_identity_discriminator_str();
            let mut selected = family.iter().copied().filter(|&i| {
                let symbol = &symbols[i];
                (symbol.callable_role_str() == Some("declaration")) == declarations
                    && (!declarations
                        || arguments.is_some_and(|arguments| {
                            symbol.parameter_identity_str() == Some(arguments)
                        }))
            });
            let Some(index) = selected.next() else {
                continue;
            };
            if selected.next().is_some() {
                continue;
            }
            let target = &symbols[index];
            let qualified = target.qualified_name.as_deref().unwrap_or(&target.name);
            relation.to = qualified.into();
            relation.to_qualified_hint = target.qualified_name.clone();
            relation.to_qualified_hint_origin = target.qualified_name_origin;
            relation.to_identity_discriminator =
                Some(target.identity_discriminator_str().unwrap_or("").into());
            relation.to_type_hint = None;
            relation.inferred_callable_owner = false;
            if target.qualified_name.is_some() {
                relation.call_binding = CallBinding::Qualified;
            }
        }
    }
}

fn collect_prototype_methods(
    root: Node<'_>,
    source: &[u8],
    symbols: &[Symbol],
) -> HashMap<(String, String), Option<(String, rgctl_plugin_api::QualifiedNameOrigin)>> {
    if !source.windows(9).any(|w| w == b"prototype") {
        return HashMap::new();
    }
    let fn_symbols_by_start: HashMap<usize, (&str, rgctl_plugin_api::QualifiedNameOrigin)> =
        symbols
            .iter()
            .filter(|s| matches!(s.symbol_type, SymbolType::Function | SymbolType::Method))
            .filter_map(|s| {
                Some((
                    s.start_byte? as usize,
                    (
                        s.qualified_name.as_deref().unwrap_or(s.name.as_str()),
                        s.qualified_name_origin,
                    ),
                ))
            })
            .collect();
    let mut out: HashMap<
        (String, String),
        Option<(String, rgctl_plugin_api::QualifiedNameOrigin)>,
    > = HashMap::new();
    let mut stack = vec![(root, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        if depth > 2048 {
            continue;
        }
        if node.kind() == "assignment_expression"
            && let Some(left) = node.child_by_field_name("left")
            && let Some(right) = node.child_by_field_name("right")
            && matches!(
                right.kind(),
                "function_expression" | "generator_function" | "arrow_function"
            )
            && left.kind() == "member_expression"
            && let Some(proto) = left.child_by_field_name("object")
            && proto.kind() == "member_expression"
            && proto
                .child_by_field_name("property")
                .and_then(|p| p.utf8_text(source).ok())
                == Some("prototype")
            && let Some(ctor) = proto
                .child_by_field_name("object")
                .filter(|o| o.kind() == "identifier")
                .and_then(|o| o.utf8_text(source).ok())
            && let Some(prop) = left
                .child_by_field_name("property")
                .and_then(|p| p.utf8_text(source).ok())
            && let Some(&(qn, origin)) = fn_symbols_by_start
                .get(&right.start_byte())
                .or_else(|| fn_symbols_by_start.get(&node.start_byte()))
        {
            let val = (qn.to_owned(), origin);
            out.entry((ctor.to_owned(), prop.to_owned()))
                .and_modify(|slot| {
                    if slot.as_ref() != Some(&val) {
                        *slot = None;
                    }
                })
                .or_insert(Some(val));
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push((child, depth + 1));
        }
    }
    out
}
