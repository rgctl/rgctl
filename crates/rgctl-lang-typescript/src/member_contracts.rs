//! Source member slots and exposed call contracts are different TS identities.
//! Runtime override families are resolved by the shared authoritative resolver;
//! this per-file index only selects an exposed declaration at a proven receiver.
use rgctl_plugin_api::{BindingVisibility, Relation, RelationType, Symbol, SymbolType};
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
            ) {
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

pub(crate) struct CallContracts {
    types: HashMap<String, Option<usize>>,
    slots: HashMap<Slot, Vec<usize>>,
    callers: HashMap<String, Vec<usize>>,
    parameters: HashMap<(usize, String), String>,
    namespaces: HashSet<String>,
}

impl CallContracts {
    pub(crate) fn new(symbols: &[Symbol]) -> Self {
        let types = type_names(symbols);
        let mut index = Self {
            types,
            slots: HashMap::new(),
            callers: HashMap::new(),
            parameters: HashMap::new(),
            namespaces: symbols
                .iter()
                .filter(|s| s.symbol_type == SymbolType::Module)
                .flat_map(|s| [Some(s.name.clone()), s.qualified_name.clone()])
                .flatten()
                .collect(),
        };
        for (i, symbol) in symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| matches!(s.symbol_type, SymbolType::Function | SymbolType::Method))
        {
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
        for relation in relations
            .iter_mut()
            .filter(|r| r.relation_type == RelationType::Calls && r.import_call.is_none())
        {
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
            let typed = caller.and_then(|i| {
                let symbol = &symbols[i];
                let formal = binding.is_some_and(|binding| {
                    Some(binding.visibility.0 as u32) == symbol.start_byte
                        && Some(binding.visibility.1 as u32) == symbol.end_byte
                });
                formal
                    .then(|| self.parameters.get(&(i, receiver.to_owned())))
                    .flatten()
            });
            let selected_type = typed.and_then(|ty| self.types.get(ty.trim()).copied().flatten());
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
            } else {
                (None, false)
            };
            let Some(owner) = owner else {
                // Do not capture a global or a static class hidden by a value.
                // Import/namespace policies run separately after this selector.
                if binding.is_none() && self.namespaces.contains(receiver) {
                    continue;
                }
                relation.indirect_call = true;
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
            } else {
                relation.indirect_call = true;
                relation.to_identity_discriminator = None;
                relation.lexical_callable_target = false;
            }
        }
    }
}
