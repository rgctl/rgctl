//! cpp ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    dispatch_policy: rgctl_plugin_api::DispatchPolicy::CppLeftmost,
    version: 6,
    ..LanguageSemantics::new("cpp", CallNamespace::Values, true, no_additional_bindings)
};

// Import visibility is established once at the declaration during extraction;
// call resolution uses the resulting per-file interval index, never AST parents.
fn binding_scope(node: tree_sitter::Node<'_>) -> Option<(u32, u32)> {
    let mut parent = node.parent();
    while let Some(scope) = parent {
        if matches!(
            scope.kind(),
            "source_file"
                | "program"
                | "compilation_unit"
                | "translation_unit"
                | "namespace_definition"
                | "namespace_declaration"
                | "file_scoped_namespace_declaration"
                | "declaration_list"
                | "field_declaration_list"
                | "template_body"
                | "class_body"
                | "block"
                | "compound_statement"
                | "do_block"
        ) {
            return Some((
                u32::try_from(node.end_byte()).ok()?,
                u32::try_from(scope.end_byte()).ok()?,
            ));
        }
        parent = scope.parent();
    }
    None
}

pub(crate) fn import_binding(
    node: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<Box<rgctl_plugin_api::ImportBinding>> {
    let text = node
        .utf8_text(source)
        .ok()?
        .trim()
        .trim_end_matches(';')
        .trim();
    let type_only = node.kind() == "using_declaration"
        && text
            .strip_prefix("using ")
            .is_some_and(|target| target.trim_start().starts_with("typename "));
    let (local, target, imported) = if node.kind() == "namespace_alias_definition" {
        let (left, right) = text.strip_prefix("namespace ")?.split_once('=')?;
        (left.trim(), right.trim().trim_start_matches("::"), None)
    } else {
        let target = text.strip_prefix("using ")?.trim();
        let target = target
            .strip_prefix("typename ")
            .unwrap_or(target)
            .trim_start_matches("::");
        if target.starts_with("namespace ") || target.starts_with("enum ") || target.contains('=') {
            return None;
        }
        let (_, name) = target.rsplit_once("::")?;
        (name.trim(), target, Some(name.trim()))
    };
    if local.is_empty() || target.is_empty() {
        return None;
    }
    let module = if imported.is_some() {
        target.rsplit_once("::").map(|(module, _)| module.into())
    } else {
        Some(target.into())
    };
    Some(Box::new(rgctl_plugin_api::ImportBinding {
        local: local.into(),
        target: target.into(),
        module,
        imported: imported.map(Into::into),
        scope: binding_scope(node),
        type_only,
        ..Default::default()
    }))
}

/// Preserve the actual source callee before generic receiver inference can replace
/// it. Both the import and lexical value lookups are indexed once per file.
pub(crate) fn import_call(
    index: &rgctl_plugin_api::ImportCallIndex<'_>,
    visibility: &rgctl_plugin_api::BindingVisibility,
    node: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<rgctl_plugin_api::ImportCall> {
    let callee = node
        .child_by_field_name("function")
        .or_else(|| node.child_by_field_name("name"))
        .or_else(|| node.named_child(0))?;
    let text = callee.utf8_text(source).ok()?.trim();
    let text = text.trim_start_matches("::");
    let (local, member) = text
        .split_once("::")
        .map_or((text, None), |(local, member)| {
            (local.trim(), Some(member.trim()))
        });
    let at = u32::try_from(node.start_byte()).ok()?;
    if visibility.binding_at(local, node.start_byte()).is_some() {
        return None;
    }
    index.select(local, member, at)
}

/// Carry lexical import identity alongside the bounded extraction walk. Display
/// names may omit namespaces; import owners retain every enclosing declaration.
/// Template wrappers defer to their actual type/function child, avoiding a second
/// owner component for the same source declaration.
pub(crate) fn child_import_owner(
    parent: Option<&str>,
    node: tree_sitter::Node<'_>,
    source: &[u8],
    symbol: Option<&rgctl_plugin_api::Symbol>,
) -> Option<std::rc::Rc<str>> {
    let callable = matches!(node.kind(), "function_definition" | "lambda_expression");
    let name = match node.kind() {
        "namespace_definition" => node
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(source).ok())
            .unwrap_or("anonymous"),
        "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier" => {
            node.child_by_field_name("name")?.utf8_text(source).ok()?
        }
        "function_definition" | "lambda_expression" => {
            let symbol = symbol?;
            // An out-of-line member's declarator carries the owner absent from
            // its lexical namespace. Walk only the bounded declarator chain.
            let mut declarator = node.child_by_field_name("declarator");
            let mut qualified = None;
            for _ in 0..512 {
                let Some(current) = declarator else { break };
                if current.kind() == "qualified_identifier" {
                    qualified = current.utf8_text(source).ok();
                    break;
                }
                declarator = current.child_by_field_name("declarator");
            }
            qualified.unwrap_or_else(|| {
                symbol
                    .qualified_name
                    .as_deref()
                    .and_then(|name| name.rsplit("::").next())
                    .unwrap_or(&symbol.name)
            })
        }
        _ => return None,
    };
    let mut owner = if name.starts_with("::") {
        name.trim_start_matches("::").to_owned()
    } else if let Some(parent) = parent.filter(|parent| !parent.is_empty()) {
        if name
            .strip_prefix(parent)
            .is_some_and(|suffix| suffix.starts_with("::"))
        {
            name.to_owned()
        } else {
            format!("{parent}::{name}")
        }
    } else {
        name.to_owned()
    };
    if callable {
        if let Some(identity) = symbol
            .and_then(|symbol| symbol.identity_discriminator_str())
            .filter(|identity| !identity.is_empty())
        {
            owner.push('\u{1f}');
            owner.push_str(identity);
        }
    }
    Some(owner.into())
}

/// Runtime evidence travels with the existing bounded AST walk. Lexical scopes
/// still describe declarations; captures execute in their enclosing owner,
/// whereas a separate callable body owns its own potential runtime calls.
#[derive(Clone, Copy)]
pub(crate) struct ExecutionContext {
    pub(crate) evaluated: bool,
    pub(crate) owner: Option<usize>,
}

impl ExecutionContext {
    pub(crate) const ROOT: Self = Self {
        evaluated: true,
        owner: None,
    };

    pub(crate) fn at_node(mut self, node: tree_sitter::Node<'_>, source: &[u8]) -> Self {
        // The pinned grammar models the operator-expression form as a call
        // with the reserved noexcept head, while specifiers have a noexcept
        // node. Both forms have an unevaluated operand.
        let noexcept_expression = node.kind() == "call_expression"
            && node.child_by_field_name("function").is_some_and(|head| {
                head.kind() == "identifier" && head.utf8_text(source).ok() == Some("noexcept")
            });
        if matches!(node.kind(), "sizeof_expression" | "decltype" | "noexcept")
            || noexcept_expression
        {
            self.evaluated = false;
        }
        self
    }

    /// Reset only at an actual body. In particular, lambda capture initializers
    /// inherit both evaluation state and owner from the enclosing expression.
    pub(crate) fn for_child(
        self,
        parent: tree_sitter::Node<'_>,
        child: tree_sitter::Node<'_>,
        callable_owner: Option<usize>,
    ) -> Self {
        match parent.kind() {
            "lambda_expression" => {
                if parent.child_by_field_name("body") == Some(child) {
                    Self {
                        evaluated: true,
                        owner: callable_owner,
                    }
                } else {
                    self
                }
            }
            "function_definition" => Self {
                evaluated: self.evaluated || parent.child_by_field_name("body") == Some(child),
                owner: callable_owner.or(self.owner),
            },
            "template_declaration" if callable_owner.is_some() => Self {
                owner: callable_owner,
                ..self
            },
            _ => self,
        }
    }
}

/// Public split extraction already has a complete declaration list. Bind AST
/// declaration starts once rather than scanning all function ranges per call.
pub(crate) struct FunctionOwners {
    starts: std::collections::HashMap<usize, usize>,
    locations: std::collections::HashMap<(usize, usize), usize>,
}

impl FunctionOwners {
    pub(crate) fn new(symbols: &[rgctl_plugin_api::Symbol]) -> Self {
        let mut starts = std::collections::HashMap::new();
        let mut locations = std::collections::HashMap::new();
        for (index, symbol) in symbols.iter().enumerate() {
            if matches!(
                symbol.symbol_type,
                rgctl_plugin_api::SymbolType::Function | rgctl_plugin_api::SymbolType::Method
            ) {
                if let Some(start) = symbol.start_byte {
                    starts.entry(start as usize).or_insert(index);
                } else {
                    // Older callers may supply source locations without the
                    // optional byte spans. Their declaration starts are still
                    // indexed once rather than searched at every invocation.
                    locations
                        .entry((symbol.location.start_line, symbol.location.start_column))
                        .or_insert(index);
                }
            }
        }
        Self { starts, locations }
    }

    pub(crate) fn at(&self, node: tree_sitter::Node<'_>) -> Option<usize> {
        if matches!(
            node.kind(),
            "function_definition" | "lambda_expression" | "template_declaration"
        ) {
            self.starts.get(&node.start_byte()).copied().or_else(|| {
                let start = node.start_position();
                self.locations.get(&(start.row + 1, start.column)).copied()
            })
        } else {
            None
        }
    }
}

struct LambdaOwner {
    qualified: String,
    next: usize,
}

/// Per-file anonymous declaration state. Numeric source-symbol indices are
/// transient lookup keys only: persisted names use canonical owner identity.
#[derive(Default)]
pub(crate) struct LambdaIdentities {
    callables: Vec<Option<LambdaOwner>>,
    other_owners: std::collections::HashMap<String, LambdaOwner>,
}

impl LambdaIdentities {
    pub(crate) fn next(
        &mut self,
        owner: Option<usize>,
        symbols: &[rgctl_plugin_api::Symbol],
        scopes: &rgctl_plugin_api::ScopeStack,
    ) -> (String, String) {
        let state = if let Some((index, symbol)) =
            owner.and_then(|index| symbols.get(index).map(|symbol| (index, symbol)))
        {
            if self.callables.len() <= index {
                self.callables.resize_with(index + 1, || None);
            }
            self.callables[index].get_or_insert_with(|| LambdaOwner {
                qualified: canonical_lambda_owner(symbol),
                next: 0,
            })
        } else {
            // Non-callable namespace/type initializers share that logical
            // owner; file identity is supplied by the graph's ordinary ID salt.
            let qualified = scopes.qualified_name_sep("", "::");
            let qualified = qualified.trim_end_matches(':').to_owned();
            self.other_owners
                .entry(qualified.clone())
                .or_insert_with(|| LambdaOwner { qualified, next: 0 })
        };
        let name = format!("{}{}", "$lambda$", state.next);
        state.next += 1;
        let qualified = if state.qualified.is_empty() {
            name.clone()
        } else {
            format!("{}::{name}", state.qualified)
        };
        (name, qualified)
    }
}

fn canonical_lambda_owner(symbol: &rgctl_plugin_api::Symbol) -> String {
    let qualified = symbol.qualified_name.as_deref().unwrap_or(&symbol.name);
    // A recursively generated owner is already escaped. Re-escaping it at every
    // nesting level would inflate the same prefix repeatedly.
    let mut result = if symbol.qualified_name_origin
        == rgctl_plugin_api::QualifiedNameOrigin::Lexical
        && symbol.name.starts_with("$lambda$")
    {
        qualified.to_owned()
    } else {
        escape_lambda_owner(qualified)
    };
    if let Some(identity) = symbol
        .identity_discriminator_str()
        .filter(|identity| !identity.is_empty())
    {
        result.push_str("$overload$");
        append_hex(&mut result, identity.as_bytes());
    }
    result
}

/// Injective escaping keeps source operator punctuation and discriminator
/// delimiters out of the synthesized namespace syntax. It uses no positions,
/// source text hashes, compiler-dependent hashing, or parameter spelling.
fn escape_lambda_owner(owner: &str) -> String {
    let mut result = String::with_capacity(owner.len());
    for byte in owner.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':') {
            result.push(char::from(byte));
        } else {
            result.push('$');
            append_hex(&mut result, &[byte]);
        }
    }
    result
}

fn append_hex(output: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 15)]));
    }
}

/// Strip C++ qualifiers, pointers/references, and `unique_ptr`/`shared_ptr`/`weak_ptr`
/// wrappers to recover the nominal user type name.
fn clean_cpp_type_name<'a>(
    raw: &'a str,
    local_types: &std::collections::HashMap<&str, Option<&str>>,
) -> Option<&'a str> {
    let mut s = raw.trim();
    for _ in 0..8 {
        s = s.trim();
        for prefix in ["const ", "volatile ", "struct ", "class ", "typename "] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim_start();
            }
        }
        s = s.trim_end_matches(['*', '&', ' ']);
        if let Some(lt) = s.find('<')
            && s.ends_with('>')
        {
            let outer = s[..lt].trim();
            let tail = outer.rsplit("::").next().unwrap_or(outer);
            if matches!(tail, "unique_ptr" | "shared_ptr" | "weak_ptr") {
                let inner = s[lt + 1..s.len() - 1].trim();
                s = inner.split(',').next()?.trim();
                continue;
            }
            s = outer;
            break;
        }
        break;
    }
    let s = s.trim().trim_start_matches("::");
    let tail = s.rsplit("::").next().unwrap_or(s);
    if !rgctl_plugin_helpers::is_user_type_name(tail) {
        return None;
    }
    // Avoid mistaking single-letter template parameters (`T`, `U`) for nominal classes
    // unless a concrete type with that exact spelling is declared in this file.
    if tail.len() == 1 && !local_types.contains_key(tail) {
        return None;
    }
    Some(s)
}

/// Per-file index of C++ struct/class fields for chained member receiver dispatch
/// (`this->field->m()`, `obj.field.m()`, `obj->a->b->m()`, and implicit `field->m()`).
pub(crate) struct CppFieldChains<'a> {
    types: std::collections::HashMap<&'a str, Option<&'a str>>,
    fields: std::collections::HashMap<&'a str, std::collections::HashMap<&'a str, &'a str>>,
}

impl<'a> CppFieldChains<'a> {
    pub(crate) fn new(symbols: &'a [rgctl_plugin_api::Symbol]) -> Self {
        let mut types = std::collections::HashMap::new();
        for s in symbols.iter().filter(|s| {
            matches!(
                s.symbol_type,
                rgctl_plugin_api::SymbolType::Class | rgctl_plugin_api::SymbolType::Struct
            )
        }) {
            let qn = s.qualified_name.as_deref().unwrap_or(&s.name);
            for key in [s.name.as_str(), qn] {
                types
                    .entry(key)
                    .and_modify(|existing: &mut Option<&'a str>| {
                        if *existing != Some(qn) {
                            *existing = None;
                        }
                    })
                    .or_insert(Some(qn));
            }
        }
        let mut fields: std::collections::HashMap<
            &'a str,
            std::collections::HashMap<&'a str, &'a str>,
        > = std::collections::HashMap::new();
        for s in symbols.iter().filter(|s| {
            matches!(
                s.symbol_type,
                rgctl_plugin_api::SymbolType::Class | rgctl_plugin_api::SymbolType::Struct
            ) && !s.fields.is_empty()
        }) {
            let qn = s.qualified_name.as_deref().unwrap_or(&s.name);
            let entry = fields.entry(qn).or_default();
            for f in &s.fields {
                if let Some(raw_ty) = f.field_type.as_deref()
                    && let Some(clean) = clean_cpp_type_name(raw_ty, &types)
                {
                    entry.insert(f.name.as_str(), clean);
                }
            }
        }
        Self { types, fields }
    }

    pub(crate) fn annotate(
        &self,
        call: tree_sitter::Node<'_>,
        source: &[u8],
        from_fn: &rgctl_plugin_api::Symbol,
        scope: Option<&str>,
        relations: &mut [rgctl_plugin_api::Relation],
    ) {
        let Some(func) = call
            .child_by_field_name("function")
            .filter(|n| n.kind() == "field_expression")
        else {
            return;
        };
        let Some(argument) = func.child_by_field_name("argument") else {
            return;
        };
        let Some(method_name) = func
            .child_by_field_name("field")
            .and_then(|n| n.utf8_text(source).ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };

        let enclosing_type = from_fn
            .qualified_name
            .as_deref()
            .and_then(|qn| qn.rsplit_once("::").map(|(owner, _)| owner))
            .filter(|owner| self.types.contains_key(*owner));

        // Handle both chained `a.b.m()` / `this->a->m()` and bare member `field->m()`
        // inside a class method (when not shadowed by a parameter).
        let mut field_chain = [""; 16];
        let mut field_len = 0usize;
        let mut base = argument;
        if argument.kind() == "field_expression" {
            for _ in 0..16 {
                while matches!(
                    base.kind(),
                    "parenthesized_expression" | "pointer_expression"
                ) {
                    let Some(inner) = base
                        .child_by_field_name("argument")
                        .or_else(|| base.named_child(0))
                    else {
                        return;
                    };
                    base = inner;
                }
                if base.kind() != "field_expression" {
                    break;
                }
                let Some(fname) = base
                    .child_by_field_name("field")
                    .and_then(|n| n.utf8_text(source).ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return;
                };
                let Some(inner) = base.child_by_field_name("argument") else {
                    return;
                };
                field_chain[field_len] = fname;
                field_len += 1;
                base = inner;
            }
            if field_len == 0 || base.kind() == "field_expression" {
                return;
            }
            field_chain[..field_len].reverse();
        } else if argument.kind() == "identifier" {
            let Ok(ident) = argument.utf8_text(source).map(str::trim) else {
                return;
            };
            if from_fn.parameters.iter().any(|p| p.name == ident) {
                return;
            }
            let Some(owner) = enclosing_type else {
                return;
            };
            if !self
                .fields
                .get(owner)
                .is_some_and(|m| m.contains_key(ident))
            {
                return;
            }
            field_chain[0] = ident;
            // Synthesize `this` root by setting owner directly below.
            return self.apply_chain(owner, &field_chain[..1], method_name, scope, relations);
        } else {
            return;
        }
        let field_chain = &field_chain[..field_len];

        // Resolve chain root.
        let root_type: String = if base.kind() == "this" {
            let Some(owner) = enclosing_type else {
                return;
            };
            owner.to_owned()
        } else if base.kind() == "identifier" {
            let Ok(ident) = base.utf8_text(source).map(str::trim) else {
                return;
            };
            if let Some(raw_ty) = from_fn
                .parameters
                .iter()
                .find(|p| p.name == ident)
                .and_then(|p| p.param_type.as_deref())
            {
                let Some(clean) = clean_cpp_type_name(raw_ty, &self.types) else {
                    return;
                };
                self.qualify(clean, scope)
            } else if let Some(owner) = enclosing_type
                && let Some(&field_ty) = self.fields.get(owner).and_then(|m| m.get(ident))
            {
                self.qualify(field_ty, scope)
            } else {
                return;
            }
        } else {
            return;
        };

        self.apply_chain(&root_type, field_chain, method_name, scope, relations);
    }

    fn qualify(&self, raw: &str, scope: Option<&str>) -> String {
        if let Some(Some(local)) = self.types.get(raw) {
            return (*local).to_owned();
        }
        if raw.contains("::") {
            return raw.to_owned();
        }
        if let Some(scope) = scope.filter(|s| !s.is_empty()) {
            let ns_candidate = format!("{scope}::{raw}");
            if let Some(Some(local)) = self.types.get(ns_candidate.as_str()) {
                return (*local).to_owned();
            }
        }
        raw.to_owned()
    }

    fn lookup_scopes(&self, type_name: &str, scope: Option<&str>) -> Vec<Vec<Box<str>>> {
        if type_name.contains("::") {
            return vec![vec![type_name.into()]];
        }
        let mut scopes = Vec::new();
        if let Some(scope) = scope.filter(|s| !s.is_empty()) {
            let ns = scope
                .rsplit_once("::")
                .filter(|_| self.types.contains_key(scope))
                .map_or(scope, |(prefix, _)| prefix);
            if !ns.is_empty() {
                scopes.push(vec![format!("{ns}::{type_name}").into()]);
            }
        }
        scopes.push(vec![type_name.into()]);
        scopes
    }

    fn apply_chain(
        &self,
        root_type: &str,
        field_chain: &[&str],
        method_name: &str,
        scope: Option<&str>,
        relations: &mut [rgctl_plugin_api::Relation],
    ) {
        let mut current = root_type.to_owned();
        let mut external_lookup: Option<rgctl_plugin_api::ReceiverTypeLookup> = None;
        let mut fail_closed = false;

        for (idx, &field_name) in field_chain.iter().enumerate() {
            if let Some(&next_ty) = self
                .fields
                .get(current.as_str())
                .and_then(|m| m.get(field_name))
            {
                current = self.qualify(next_ty, scope);
            } else if self.types.contains_key(current.as_str()) {
                // Declared in this file without this field — fail closed.
                fail_closed = true;
                break;
            } else {
                let remaining = field_chain[idx..].iter().map(|f| (*f).into()).collect();
                external_lookup = Some(rgctl_plugin_api::ReceiverTypeLookup {
                    scopes: self.lookup_scopes(&current, scope),
                    field_chain: remaining,
                });
                break;
            }
        }

        if !fail_closed && external_lookup.is_none() && !self.types.contains_key(current.as_str()) {
            external_lookup = Some(rgctl_plugin_api::ReceiverTypeLookup {
                scopes: self.lookup_scopes(&current, scope),
                field_chain: Vec::new(),
            });
        }

        for relation in relations
            .iter_mut()
            .filter(|r| r.relation_type == rgctl_plugin_api::RelationType::Calls)
        {
            relation.call_binding = rgctl_plugin_api::CallBinding::Receiver;
            relation.inferred_callable_owner = false;
            relation.to = method_name.to_owned();
            if fail_closed {
                relation.to_qualified_hint = None;
                relation.to_type_hint = None;
                relation.dispatch = None;
                relation.receiver_type_lookup = None;
            } else if let Some(lookup) = external_lookup.as_ref() {
                relation.to_qualified_hint = None;
                relation.to_type_hint = None;
                relation.dispatch = None;
                relation.receiver_type_lookup = Some(Box::new(lookup.clone()));
            } else {
                relation.to_qualified_hint = Some(format!("{current}::{method_name}"));
                relation.to_type_hint = Some(current.clone());
                relation.receiver_type_lookup = None;
                relation.dispatch = Some(Box::new(rgctl_plugin_api::CallDispatch {
                    kind: rgctl_plugin_api::DispatchKind::Receiver,
                    owner: current.as_str().into(),
                    selector: None,
                }));
            }
        }
    }
}
