//! Import provenance distinguishes value calls from tuple/type construction.
use rgctl_plugin_api::{ImportCall, Relation, RelationType, Symbol, SymbolType};
use std::collections::HashMap;

type Site = (usize, usize, usize, usize);
fn site(relation: &Relation) -> Site {
    let location = &relation.location;
    (
        location.start_line,
        location.start_column,
        location.end_line,
        location.end_column,
    )
}

enum Action {
    Drop,
    Import(Box<ImportCall>),
}

/// Deferred calls and declarations are complete here. Index once, then classify
/// existing construction facts without rescanning symbols for each invocation.
pub(crate) fn finish(symbols: &[Symbol], relations: &mut Vec<Relation>) {
    if !relations
        .iter()
        .any(|relation| relation.relation_type == RelationType::Instantiates)
    {
        return;
    }
    let mut declarations = HashMap::with_capacity(symbols.len());
    let mut imports = HashMap::new();
    for symbol in symbols {
        if let Some(binding) = &symbol.import_binding {
            if let Some(start) = symbol.start_byte {
                imports.insert(start, binding.as_ref());
            }
        } else {
            let name = symbol.qualified_name.as_deref().unwrap_or(&symbol.name);
            declarations
                .entry(name)
                .and_modify(|value| *value = None)
                .or_insert(Some(symbol.symbol_type));
        }
    }
    let mut local_functions = std::collections::HashSet::new();
    for (start, binding) in &imports {
        if binding.target_file.as_deref()
            != symbols.first().map(|symbol| symbol.location.file.as_str())
        {
            continue;
        }
        let Some(name) = binding.imported.as_deref() else {
            continue;
        };
        let name = binding
            .module
            .as_deref()
            .map_or_else(|| name.to_owned(), |module| format!("{module}::{name}"));
        if declarations.get(name.as_str()).copied().flatten() == Some(SymbolType::Function) {
            local_functions.insert(*start);
        }
    }
    let mut calls = HashMap::new();
    for (index, relation) in relations
        .iter()
        .enumerate()
        .filter(|(_, r)| r.relation_type == RelationType::Calls)
    {
        calls
            .entry(site(relation))
            .and_modify(|value| *value = None)
            .or_insert(Some(index));
    }
    let mut actions = Vec::new();
    for (index, relation) in relations
        .iter()
        .enumerate()
        .filter(|(_, r)| r.relation_type == RelationType::Instantiates)
    {
        let Some(Some(call)) = calls.get(&site(relation)) else {
            continue;
        };
        let call = &relations[*call];
        if call.indirect_call {
            actions.push((index, Action::Drop));
            continue;
        }
        if let Some(import) = &call.import_call {
            if import.member.is_none() && local_functions.contains(&import.binding_start) {
                actions.push((index, Action::Drop));
            } else {
                // Clone only the evidence actually attached to a retained fact.
                actions.push((index, Action::Import(import.clone())));
            }
        } else {
            let target = call.to_qualified_hint.as_deref().unwrap_or(&relation.to);
            if declarations.get(target).copied().flatten() == Some(SymbolType::Function) {
                actions.push((index, Action::Drop));
            }
        }
    }
    let mut actions = actions.into_iter().peekable();
    let mut index = 0;
    relations.retain_mut(|relation| {
        let at = index;
        index += 1;
        if !actions.peek().is_some_and(|(index, _)| *index == at) {
            return true;
        }
        match actions.next().map(|(_, action)| action) {
            Some(Action::Drop) => false,
            Some(Action::Import(import)) => {
                // Typed resolution rejects unknown/function targets without
                // manufacturing a Class placeholder named after the local alias.
                relation.import_call = Some(import);
                relation.language = Some("rust".into());
                relation.metadata = serde_json::Value::Null;
                true
            }
            None => true,
        }
    });
}
