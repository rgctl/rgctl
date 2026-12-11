//! rust ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = {
    let mut rules =
        LanguageSemantics::new("rust", CallNamespace::Values, false, no_additional_bindings);
    rules.version = 6;
    rules.dispatch_policy = rgctl_plugin_api::DispatchPolicy::RustInherentOverTrait;
    rules
};

use rgctl_plugin_api::{
    QualifiedNameOrigin, Relation, ScopeFrame, ScopeKind, ScopeStack, Symbol, SymbolType,
};
use std::collections::HashMap;
use tree_sitter::Node;

/// A function item has its own lexical identity even though it cannot capture
/// the enclosing function's value bindings. An inline module starts a new owner.
pub(crate) fn lexical_owner(scopes: &ScopeStack) -> Option<&ScopeFrame> {
    match (scopes.current_function(), scopes.current_module()) {
        (Some(function), Some(module)) if module.depth > function.depth => Some(module),
        (Some(function), _) => Some(function),
        (_, module) => module,
    }
}

pub(crate) fn impl_receiver(scopes: &ScopeStack) -> Option<&str> {
    let receiver = scopes.current_type()?;
    if receiver.kind != ScopeKind::Impl
        || lexical_owner(scopes).is_some_and(|owner| owner.depth > receiver.depth)
    {
        return None;
    }
    receiver.name.as_deref()
}

pub(crate) fn declaration_prefix<'a>(
    scopes: &'a ScopeStack,
    file_module: Option<&'a str>,
) -> Option<&'a str> {
    lexical_owner(scopes)
        .map(|owner| owner.qualified_prefix.as_str())
        .or(file_module)
}

/// Retain root identities, adding only owners missing from nested declarations.
pub(crate) fn qualify_declaration(
    symbol: &mut Symbol,
    scopes: &ScopeStack,
    file_module: Option<&str>,
) {
    let Some(owner) = lexical_owner(scopes) else {
        // Module declarations include their file module just like its functions.
        if symbol.symbol_type == SymbolType::Module
            && let Some(prefix) = file_module
        {
            symbol.qualified_name = Some(format!("{prefix}::{}", symbol.name));
        }
        return;
    };
    let existing = symbol.qualified_name.as_deref().unwrap_or(&symbol.name);
    let local = file_module
        .and_then(|prefix| {
            existing
                .strip_prefix(prefix)
                .and_then(|tail| tail.strip_prefix("::"))
        })
        .unwrap_or(existing);
    symbol.qualified_name = Some(format!("{}::{local}", owner.qualified_prefix));
    if symbol.symbol_type == SymbolType::Function {
        symbol.qualified_name_origin = QualifiedNameOrigin::Lexical;
    }
}

/// One index per file; ambiguous canonical functions never become guessed targets.
pub(crate) struct CallableOwners<'a> {
    functions: HashMap<&'a str, Option<&'a Symbol>>,
}
impl<'a> CallableOwners<'a> {
    pub(crate) fn new(symbols: &'a [Symbol]) -> Self {
        let mut functions = HashMap::with_capacity(symbols.len());
        for symbol in symbols
            .iter()
            .filter(|symbol| symbol.symbol_type == SymbolType::Function)
        {
            let key = symbol.qualified_name.as_deref().unwrap_or(&symbol.name);
            functions
                .entry(key)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(symbol));
        }
        Self { functions }
    }

    pub(crate) fn qualify_call(
        &self,
        call: Node<'_>,
        source: &[u8],
        from: &Symbol,
        module: Option<&str>,
        relations: &mut [Relation],
    ) {
        let Some(mut function) = call.child_by_field_name("function") else {
            return;
        };
        while function.kind() == "generic_function" {
            let Some(inner) = function.child_by_field_name("function") else {
                return;
            };
            function = inner;
        }
        if function.kind() == "identifier" {
            let Ok(callee) = function.utf8_text(source) else {
                return;
            };
            let mut owner = from.qualified_name.as_deref().unwrap_or(&from.name);
            loop {
                let target = format!("{owner}::{callee}");
                if self
                    .functions
                    .get(target.as_str())
                    .is_some_and(Option::is_some)
                {
                    Self::set_target(relations, target, QualifiedNameOrigin::Lexical);
                    return;
                }
                let Some((parent, _)) = owner.rsplit_once("::") else {
                    break;
                };
                owner = parent;
            }
            if self.functions.get(callee).is_some_and(Option::is_some) {
                Self::set_target(relations, callee.to_owned(), QualifiedNameOrigin::Lexical);
            }
        } else if function.kind() == "scoped_identifier" {
            let Ok(text) = function.utf8_text(source) else {
                return;
            };
            let target = if let Some(rooted) = text.strip_prefix("crate::") {
                Some(rooted.to_owned())
            } else if let Some(relative) = text.strip_prefix("self::") {
                Some(crate::extract_depth::qualify_with_module(module, relative))
            } else if text.starts_with("super::") {
                let mut prefix = module.unwrap_or("");
                let mut remaining = text;
                while let Some(relative) = remaining.strip_prefix("super::") {
                    prefix = prefix.rsplit_once("::").map_or("", |(parent, _)| parent);
                    remaining = relative;
                }
                Some(crate::extract_depth::qualify_with_module(
                    Some(prefix),
                    remaining,
                ))
            } else {
                None
            };
            if let Some(target) = target {
                Self::set_target(relations, target, QualifiedNameOrigin::Native);
            }
        }
    }

    fn set_target(relations: &mut [Relation], target: String, origin: QualifiedNameOrigin) {
        for relation in relations {
            relation.to_qualified_hint = Some(target.clone());
            relation.to_qualified_hint_origin = origin;
            relation.to_type_hint = None;
            relation.inferred_callable_owner = false;
        }
    }
}

/// Combine grouped-use parents once while traversing the use tree.
pub(crate) fn join_import_path(prefix: &str, path: &str) -> String {
    if prefix.is_empty() {
        path.to_owned()
    } else if path.is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix}::{path}")
    }
}

/// Import items are visible throughout their lexical container, including
/// before the use item. This source range is not a declaration identity.
pub(crate) fn import_context(
    node: Node<'_>,
    source: &[u8],
    file: &str,
) -> (Option<(u32, u32)>, String, usize) {
    let mut parent = node.parent();
    let mut scope = None;
    let mut modules = Vec::new();
    for _ in 0..crate::extract_depth::AST_MAX_DEPTH {
        let Some(ancestor) = parent else { break };
        if scope.is_none() && matches!(ancestor.kind(), "block" | "declaration_list") {
            scope = u32::try_from(ancestor.start_byte())
                .ok()
                .zip(u32::try_from(ancestor.end_byte()).ok());
        }
        if ancestor.kind() == "mod_item" {
            if let Some(name) = ancestor
                .child_by_field_name("name")
                .and_then(|name| name.utf8_text(source).ok())
            {
                modules.push(name);
            }
        }
        parent = ancestor.parent();
    }
    let mut module = crate::extract_depth::module_prefix_from_path(std::path::Path::new(file))
        .unwrap_or_default();
    let inline_depth = modules.len();
    for name in modules.into_iter().rev() {
        module = join_import_path(&module, name);
    }
    (scope, module, inline_depth)
}

pub(crate) fn canonical_import_path(original: &str, current_module: &str) -> String {
    if let Some(rooted) = original.strip_prefix("crate::") {
        return rooted.to_owned();
    }
    if let Some(relative) = original.strip_prefix("self::") {
        return join_import_path(current_module, relative);
    }
    if original.starts_with("super::") {
        let mut module = current_module;
        let mut remaining = original;
        while let Some(relative) = remaining.strip_prefix("super::") {
            module = module.rsplit_once("::").map_or("", |(parent, _)| parent);
            remaining = relative;
        }
        return join_import_path(module, remaining);
    }
    original.trim_start_matches("::").to_owned()
}

/// Preserve source-written aliases before canonical callable hints are chosen.
pub(crate) fn annotate_import_call(
    call: Node<'_>,
    source: &[u8],
    imports: &rgctl_plugin_api::ImportCallIndex<'_>,
    visibility: &rgctl_plugin_api::BindingVisibility<'_>,
    relations: &mut [Relation],
) {
    let Some(mut function) = call.child_by_field_name("function") else {
        return;
    };
    for _ in 0..32 {
        if function.kind() != "generic_function" {
            break;
        }
        let Some(inner) = function.child_by_field_name("function") else {
            return;
        };
        function = inner;
    }
    if !matches!(function.kind(), "identifier" | "scoped_identifier") {
        return;
    }
    let Ok(spelling) = function.utf8_text(source) else {
        return;
    };
    let (local, member) = spelling
        .split_once("::")
        .map_or((spelling, None), |(local, member)| (local, Some(member)));
    if visibility.contains(local, function.start_byte()) {
        return;
    }
    let Ok(at) = u32::try_from(function.start_byte()) else {
        return;
    };
    let Some(binding) = imports.select(local, member, at) else {
        return;
    };
    for relation in relations {
        if relation.relation_type == rgctl_plugin_api::RelationType::Calls
            && !relation.indirect_call
        {
            relation.import_call = Some(Box::new(binding.clone()));
        }
    }
}

/// Parent steps are counted before canonicalization, which must not turn an
/// excessive traversal into a plausible file-root declaration.
pub(crate) fn parent_steps(mut path: &str) -> (usize, &str) {
    let mut steps = 0;
    while let Some(rest) = path.strip_prefix("super::") {
        steps += 1;
        path = rest;
    }
    (steps, path)
}

/// Conventional out-of-line child location; source attributes can redirect it.
/// Inline ancestors contribute directories, not declaration-name guesses.
pub(crate) fn module_target(
    node: Node<'_>,
    source: &[u8],
    file: &str,
) -> Option<Box<rgctl_plugin_api::ModuleTarget>> {
    if node.child_by_field_name("body").is_some() {
        return None;
    }
    let name = node.child_by_field_name("name")?.utf8_text(source).ok()?;
    if name.starts_with("r#") || attributed(node) {
        return None;
    }
    let file = std::path::Path::new(file);
    let stem = file.file_stem()?.to_str()?;
    let requires_parent = !matches!(stem, "lib" | "main" | "mod");
    let mut directory = std::path::PathBuf::new();
    if requires_parent {
        directory.push(stem);
    }
    let mut ancestors = Vec::new();
    let mut parent = node.parent();
    for _ in 0..crate::extract_depth::AST_MAX_DEPTH {
        let Some(ancestor) = parent else { break };
        if ancestor.kind() == "mod_item" {
            if attributed(ancestor) {
                return None;
            }
            let name = ancestor
                .child_by_field_name("name")?
                .utf8_text(source)
                .ok()?;
            if name.starts_with("r#") {
                return None;
            }
            ancestors.push(name);
        }
        parent = ancestor.parent();
    }
    let inline_depth = u16::try_from(ancestors.len()).ok()?;
    for ancestor in ancestors.into_iter().rev() {
        directory.push(ancestor);
    }
    directory.push(name);
    Some(Box::new(rgctl_plugin_api::ModuleTarget {
        path: directory.to_string_lossy().into_owned().into_boxed_str(),
        inline_depth,
        requires_parent,
    }))
}

fn attributed(node: Node<'_>) -> bool {
    let mut previous = node.prev_named_sibling();
    for _ in 0..crate::extract_depth::AST_MAX_DEPTH {
        let Some(sibling) = previous else {
            return false;
        };
        if !matches!(sibling.kind(), "line_comment" | "block_comment") {
            return sibling.kind() == "attribute_item";
        }
        previous = sibling.prev_named_sibling();
    }
    true
}
