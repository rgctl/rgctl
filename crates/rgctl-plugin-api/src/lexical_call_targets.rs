//! Language-aware value-call facts, fed by existing bounded plugin traversals.
use crate::{Relation, RelationType, SourceLocation, Symbol, SymbolType, intern_language_cow};
use std::{borrow::Cow, collections::HashMap, path::Path};
use tree_sitter::Node;

type Point = (usize, usize);
fn point(node: Node<'_>) -> Point {
    (node.start_position().row + 1, node.start_position().column)
}
fn symbol_point(symbol: &Symbol) -> Point {
    (symbol.location.start_line, symbol.location.start_column)
}
fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or("")
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetLang {
    Disabled,
    Bash,
    C,
    Cpp,
    Dart,
    Elixir,
    Javascript,
    Kotlin,
    Lua,
    Php,
    Puppet,
    Python,
    Ruby,
    Rust,
    Swift,
    Typescript,
    Other,
}

impl TargetLang {
    fn from_id(language: &str) -> Self {
        match language {
            "go" | "java" => Self::Disabled,
            "bash" => Self::Bash,
            "c" => Self::C,
            "cpp" => Self::Cpp,
            "dart" => Self::Dart,
            "elixir" => Self::Elixir,
            "javascript" => Self::Javascript,
            "kotlin" => Self::Kotlin,
            "lua" => Self::Lua,
            "php" => Self::Php,
            "puppet" => Self::Puppet,
            "python" => Self::Python,
            "ruby" => Self::Ruby,
            "rust" => Self::Rust,
            "swift" => Self::Swift,
            "typescript" => Self::Typescript,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy)]
struct Scope {
    start: usize,
    end: usize,
    start_point: Point,
    end_point: Point,
    captures: bool,
}
#[derive(Clone, Copy)]
struct Binding {
    start: usize,
    end: usize,
    declaration: (Point, Point),
    function: Option<usize>,
    function_declaration: bool,
    callable: bool,
    identifier: Option<(usize, usize)>,
    declaration_bytes: (usize, usize),
}
/// A native binding's source identity and visibility, shared with analysis.
/// These are transient per-file facts, not a second graph representation.
#[derive(Clone, Copy)]
pub struct LexicalBinding<'s> {
    pub name: &'s str,
    pub identifier: Option<(usize, usize)>,
    pub declaration: (usize, usize),
    pub visibility: (usize, usize),
    pub callable: bool,
    pub function_declaration: bool,
    pub function: Option<usize>,
}
struct Bindings {
    values: Vec<Binding>,
    maxima: Vec<usize>,
    leaves: usize,
}
impl Bindings {
    fn new(mut values: Vec<Binding>) -> Self {
        values.sort_unstable_by_key(|b| (b.start, b.declaration.0));
        let leaves = values.len().next_power_of_two();
        let mut maxima = vec![0; leaves * 2];
        for (i, b) in values.iter().enumerate() {
            maxima[leaves + i] = b.end;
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
        let limit = self.values.partition_point(|b| b.start <= position);
        self.rightmost(1, 0, self.leaves, limit, position)
            .map(|i| &self.values[i])
    }
    // Segment-tree recursion is bounded by usize::BITS, not source depth.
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
        let middle = lo + (hi - lo) / 2;
        self.rightmost(node * 2 + 1, middle, hi, limit, position)
            .or_else(|| self.rightmost(node * 2, lo, middle, limit, position))
    }
}
/// Indexed view of value-binding visibility for language-owned receiver policies.
pub struct BindingVisibility<'s> {
    bindings: HashMap<&'s str, Bindings>,
}
impl<'s> BindingVisibility<'s> {
    pub fn contains(&self, name: &str, at: usize) -> bool {
        self.binding_at(name, at).is_some()
    }
    /// The winning declaration, preserving absent versus bound-but-unknown
    /// evidence for language-owned receiver resolution.
    pub fn binding_at(&self, name: &str, at: usize) -> Option<LexicalBinding<'s>> {
        let (&name, bindings) = self.bindings.get_key_value(name)?;
        let binding = bindings.at(at)?;
        Some(LexicalBinding {
            name,
            identifier: binding.identifier,
            declaration: binding.declaration_bytes,
            visibility: (binding.start, binding.end),
            callable: binding.callable,
            function_declaration: binding.function_declaration,
            function: binding.function,
        })
    }
}
struct Call<'s> {
    location: SourceLocation,
    name: &'s str,
    byte: usize,
    force: bool,
    function: Option<Scope>,
}

/// A per-file collector. `observe` consumes the caller's existing preorder
/// visits; `apply` indexes declarations once and never scans symbols per call.
pub struct LexicalCallTargets<'s> {
    lang: TargetLang,
    semantics: Option<&'static crate::LanguageSemantics>,
    language: Cow<'static, str>,
    scopes: Vec<Scope>,
    functions: Vec<Scope>,
    param_lists: Vec<(usize, usize)>,
    bindings: HashMap<&'s str, Vec<Binding>>,
    calls: Vec<Call<'s>>,
    redirected_globals: Vec<(usize, usize)>,
}
impl<'s> LexicalCallTargets<'s> {
    /// Select the native language's value-invocation and scope rules.
    pub fn new(language: &str) -> Self {
        Self {
            lang: TargetLang::from_id(language),
            semantics: None,
            language: intern_language_cow(language),
            scopes: Vec::new(),
            functions: Vec::new(),
            param_lists: Vec::new(),
            bindings: HashMap::new(),
            calls: Vec::new(),
            redirected_globals: Vec::new(),
        }
    }
    /// Select the language-owned contract once per extraction.
    pub fn with_semantics(rules: &'static crate::LanguageSemantics) -> Self {
        let mut collector = Self::new(rules.id);
        collector.semantics = Some(rules);
        collector
    }
    /// Feed each node once, before visiting its children.
    #[inline]
    pub fn observe(&mut self, node: Node<'_>, source: &'s [u8]) {
        if self.lang == TargetLang::Disabled
            || !node.is_named()
            || self
                .semantics
                .is_some_and(|rules| rules.call_namespace == crate::CallNamespace::Structural)
        {
            return;
        }
        let start_byte = node.start_byte();
        let end_byte = node.end_byte();
        while self
            .scopes
            .last()
            .is_some_and(|s| start_byte < s.start || end_byte > s.end)
        {
            self.scopes.pop();
        }
        while self
            .functions
            .last()
            .is_some_and(|scope| start_byte < scope.start || end_byte > scope.end)
        {
            self.functions.pop();
        }
        while self
            .param_lists
            .last()
            .is_some_and(|&(s, e)| start_byte < s || end_byte > e)
        {
            self.param_lists.pop();
        }

        let kind = node.kind();
        if matches!(
            kind,
            "parameters"
                | "formal_parameters"
                | "parameter_list"
                | "function_value_parameters"
                | "formal_parameter_list"
                | "method_parameters"
                | "lambda_parameters"
        ) {
            self.param_lists.push((start_byte, end_byte));
        }

        let function = (self.lang == TargetLang::Elixir
            && kind == "call"
            && node.child_by_field_name("target").is_some_and(|n| {
                matches!(text(n, source), "def" | "defp" | "defmacro" | "defmacrop")
            }))
            || matches!(
                kind,
                "function_definition"
                    | "function_declaration"
                    | "generator_function_declaration"
                    | "function_item"
                    | "method_declaration"
                    | "method_definition"
                    | "method"
                    | "singleton_method"
                    | "arrow_function"
                    | "function_expression"
                    | "generator_function"
                    | "lambda_expression"
                    | "lambda_literal"
                    | "closure_expression"
                    | "anonymous_function"
                    | "local_function_statement"
            );
        let native_bindings = self.semantics.is_some_and(|rules| rules.native_bindings);
        let block = self
            .semantics
            .is_some_and(|rules| (rules.lexical_scope)(kind))
            || matches!(
                kind,
                "program"
                    | "source_file"
                    | "translation_unit"
                    | "compilation_unit"
                    | "module"
                    | "chunk"
                    | "source"
                    | "block"
                    | "statement_block"
                    | "compound_statement"
                    | "function_body"
                    | "template_body"
                    | "class_body"
                    | "for_statement"
                    | "foreach_statement"
                    | "for_in_statement"
                    | "if_statement"
                    | "catch_clause"
                    | "switch_section"
            );
        let push_scope =
            function || (block && (self.lang != TargetLang::Python || self.scopes.is_empty()));
        let captures = self.semantics.map_or(
            !(self.lang == TargetLang::Rust && kind == "function_item"),
            |rules| rules.function_items_capture || kind != "function_item",
        );
        if function
            && !native_bindings
            && !(matches!(self.lang, TargetLang::Javascript | TargetLang::Typescript)
                && matches!(kind, "function_expression" | "generator_function"))
            && !self.functions.is_empty()
            && !matches!(
                self.lang,
                TargetLang::Ruby
                    | TargetLang::Bash
                    | TargetLang::Php
                    | TargetLang::Puppet
                    | TargetLang::Elixir
            )
            && let Some(name) = node.child_by_field_name("name")
            && matches!(name.kind(), "identifier" | "simple_identifier")
        {
            // A nested named function is a declaration, not an unknown value.
            // Keep its lexical binding so a same-named outer declaration
            // cannot hijack it; apply() uses the native callable's identity.
            self.record(name, node, kind, source, true, false);
        }
        if push_scope {
            let scope_val = Scope {
                start: start_byte,
                end: end_byte,
                start_point: point(node),
                end_point: (node.end_position().row + 1, node.end_position().column),
                captures,
            };
            self.scopes.push(scope_val);
            if function {
                self.functions.push(scope_val);
            }
        }
        if !native_bindings {
            if !matches!(self.lang, TargetLang::Javascript | TargetLang::Typescript)
                && (!self.param_lists.is_empty()
                    || (self.lang == TargetLang::Swift && kind == "parameter"))
            {
                self.parameters(node, kind, source);
            }
            self.declaration(node, kind, source);
        }
        if let Some(rules) = self.semantics {
            (rules.observe_bindings)(node, source, self);
        }
        if let Some((target, force)) = self.target(node, kind, source) {
            let p = node.start_position();
            let end = node.end_position();
            self.calls.push(Call {
                location: SourceLocation {
                    file: String::new(),
                    start_line: p.row + 1,
                    end_line: end.row + 1,
                    start_column: p.column,
                    end_column: end.column,
                },
                name: text(target, source).trim_start_matches('$'),
                byte: target.start_byte(),
                force,
                function: self.functions.last().copied(),
            });
        }
    }
    /// Borrow native binding facts without parsing or allocating another index.
    pub fn binding_facts(&self) -> impl Iterator<Item = LexicalBinding<'s>> + '_ {
        self.bindings.iter().flat_map(|(&name, bindings)| {
            bindings.iter().map(move |binding| LexicalBinding {
                name,
                identifier: binding.identifier,
                declaration: binding.declaration_bytes,
                visibility: (binding.start, binding.end),
                callable: binding.callable,
                function_declaration: binding.function_declaration,
                function: binding.function,
            })
        })
    }
    /// Current lexical container, already tracked by the native preorder walk.
    pub fn current_scope_range(&self) -> Option<(usize, usize)> {
        self.scopes.last().map(|scope| (scope.start, scope.end))
    }
    /// Mark lexical regions where free names are read through a rebound global
    /// environment. Proven per-name bindings still take precedence.
    pub fn redirect_unbound_calls_in_range(&mut self, start: usize, end: usize) {
        if start < end {
            self.redirected_globals.push((start, end));
        }
    }
    /// Compile a reusable visibility index once, after observing the file.
    pub fn value_visibility(&self) -> BindingVisibility<'s> {
        BindingVisibility {
            bindings: self
                .bindings
                .iter()
                .map(|(&name, values)| (name, Bindings::new(values.clone())))
                .collect(),
        }
    }
    /// Record language-proven binders over an explicit half-open visibility range.
    /// Pattern traversal records identifiers only; adapters exclude expressions/types.
    pub fn bind_value_in_range(
        &mut self,
        name: Node<'_>,
        declaration: Node<'_>,
        source: &'s [u8],
        start: usize,
        end: usize,
    ) {
        self.bind_value_name(
            text(name, source).trim_start_matches('$'),
            Some((name.start_byte(), name.end_byte())),
            declaration,
            start,
            end,
        );
    }
    /// Bind implicit parameters whose name is language-defined rather than
    /// represented by an identifier token (for example Lua method self).
    pub fn bind_value_name_in_range(
        &mut self,
        name: &'s str,
        declaration: Node<'_>,
        start: usize,
        end: usize,
    ) {
        self.bind_value_name(name, None, declaration, start, end);
    }
    fn bind_value_name(
        &mut self,
        name: &'s str,
        identifier: Option<(usize, usize)>,
        declaration: Node<'_>,
        start: usize,
        end: usize,
    ) {
        if name.is_empty() || (name == "_" && self.lang != TargetLang::Lua) || start >= end {
            return;
        }
        self.bindings.entry(name).or_default().push(Binding {
            start,
            end,
            declaration: (
                point(declaration),
                (
                    declaration.end_position().row + 1,
                    declaration.end_position().column,
                ),
            ),
            function: self.functions.last().map(|scope| scope.start),
            function_declaration: false,
            callable: false,
            identifier,
            declaration_bytes: (declaration.start_byte(), declaration.end_byte()),
        });
    }
    /// Bind a callable's source declaration even when its displayed name differs
    /// from its private lexical name (for example a named function expression).
    pub fn bind_callable_in_range(
        &mut self,
        name: Node<'_>,
        declaration: Node<'_>,
        source: &'s [u8],
        start: usize,
        end: usize,
    ) {
        let (name_node_start, name_node_end) = (name.start_byte(), name.end_byte());
        let name = text(name, source).trim_start_matches('$');
        if name.is_empty() || (name == "_" && self.lang != TargetLang::Lua) || start >= end {
            return;
        }
        self.bindings.entry(name).or_default().push(Binding {
            start,
            end,
            declaration: (
                point(declaration),
                (
                    declaration.end_position().row + 1,
                    declaration.end_position().column,
                ),
            ),
            function: self.functions.last().map(|scope| scope.start),
            function_declaration: true,
            callable: true,
            identifier: Some((name_node_start, name_node_end)),
            declaration_bytes: (declaration.start_byte(), declaration.end_byte()),
        });
    }
    fn record(
        &mut self,
        name: Node<'_>,
        declaration: Node<'_>,
        declaration_kind: &str,
        source: &'s [u8],
        parameter: bool,
        hoist: bool,
    ) {
        let Some(scope) = (if hoist {
            self.functions.last()
        } else {
            self.scopes.last()
        })
        .copied()
        .or_else(|| self.scopes.last().copied()) else {
            return;
        };
        let identifier = Some((name.start_byte(), name.end_byte()));
        let name = text(name, source).trim_start_matches('$');
        if name.is_empty() || (name == "_" && self.lang != TargetLang::Lua) {
            return;
        }
        let end = declaration.end_position();
        let start = if parameter
            || hoist
            || matches!(self.lang, TargetLang::Javascript | TargetLang::Typescript)
        {
            scope.start
        } else {
            declaration.end_byte()
        };
        self.bindings.entry(name).or_default().push(Binding {
            start,
            end: scope.end,
            declaration: (point(declaration), (end.row + 1, end.column)),
            function: self.functions.last().map(|scope| scope.start),
            function_declaration: matches!(
                declaration_kind,
                "function_declaration"
                    | "generator_function_declaration"
                    | "function_definition"
                    | "function_item"
                    | "local_function_statement"
            ),
            callable: matches!(
                declaration_kind,
                "function_declaration"
                    | "generator_function_declaration"
                    | "function_definition"
                    | "function_item"
                    | "local_function_statement"
            ),
            identifier,
            declaration_bytes: (declaration.start_byte(), declaration.end_byte()),
        });
    }
    fn identifier(mut node: Node<'_>) -> Option<Node<'_>> {
        for _ in 0..64 {
            let k = node.kind();
            if matches!(
                k,
                "identifier" | "simple_identifier" | "variable_name" | "word" | "name"
            ) {
                return Some(node);
            }
            // Property/element mutations (`obj.prop = ...`, `arr[i] = ...`, `self.x = ...`)
            // mutate an existing receiver rather than introducing a lexical binding.
            if matches!(
                k,
                "attribute"
                    | "member_expression"
                    | "field_expression"
                    | "subscript"
                    | "subscript_expression"
                    | "index_expression"
                    | "navigation_expression"
                    | "call"
                    | "call_expression"
                    | "method_invocation"
                    | "scoped_identifier"
                    | "qualified_identifier"
                    | "binary_expression"
                    | "await_expression"
                    | "await"
            ) {
                return None;
            }
            node = node
                .child_by_field_name("declarator")
                .or_else(|| node.child_by_field_name("pattern"))
                .or_else(|| node.named_child(0))?;
        }
        None
    }
    fn parameters(&mut self, node: Node<'_>, kind: &str, source: &'s [u8]) {
        if !matches!(
            kind,
            "identifier"
                | "simple_identifier"
                | "variable_name"
                | "parameter"
                | "parameter_declaration"
                | "formal_parameter"
                | "simple_parameter"
                | "optional_parameter"
                | "required_parameter"
                | "typed_parameter"
                | "default_parameter"
                | "typed_default_parameter"
                | "rest_pattern"
        ) {
            return;
        }
        let Some(parent) = node.parent() else {
            return;
        };
        let list = matches!(
            parent.kind(),
            "parameters"
                | "formal_parameters"
                | "parameter_list"
                | "function_value_parameters"
                | "formal_parameter_list"
                | "method_parameters"
                | "lambda_parameters"
        );
        if !list && !(self.lang == TargetLang::Swift && kind == "parameter") {
            return;
        }
        // Names in callback *types* do not enter the enclosing body's scope.
        if parent.parent().is_some_and(|n| {
            matches!(
                n.kind(),
                "function_type" | "function_pointer_type" | "function_type_parameters"
            )
        }) {
            return;
        }
        if matches!(self.lang, TargetLang::C | TargetLang::Cpp)
            && let Some(declarator) = parent.parent()
            && declarator.kind() == "function_declarator"
        {
            let mut owner = declarator.parent();
            for _ in 0..64 {
                let Some(node) = owner else { break };
                if matches!(
                    node.kind(),
                    "parameter_declaration" | "init_declarator" | "type_definition"
                ) {
                    return;
                }
                if node.kind() == "function_definition" {
                    break;
                }
                owner = node.parent();
            }
        }
        let name = match kind {
            "identifier" | "simple_identifier" | "variable_name" => Some(node),
            _ => node
                .child_by_field_name("pattern")
                .and_then(Self::identifier)
                .or_else(|| {
                    node.child_by_field_name("declarator")
                        .and_then(Self::identifier)
                })
                .or_else(|| {
                    let mut cursor = node.walk();
                    node.children_by_field_name("name", &mut cursor).find(|n| {
                        matches!(
                            n.kind(),
                            "identifier" | "simple_identifier" | "variable_name" | "name"
                        )
                    })
                })
                .or_else(|| {
                    let mut c = node.walk();
                    node.named_children(&mut c).find(|n| {
                        matches!(n.kind(), "identifier" | "simple_identifier" | "variable")
                    })
                }),
        };
        if let Some(name) = name {
            self.record(name, node, kind, source, true, true);
        }
    }
    fn declaration(&mut self, node: Node<'_>, kind: &str, source: &'s [u8]) {
        if matches!(
            self.lang,
            TargetLang::Disabled
                | TargetLang::Puppet
                | TargetLang::Elixir
                | TargetLang::Bash
                | TargetLang::Ruby
        ) {
            return;
        }
        let candidate = match kind {
            "variable_declarator" | "init_declarator" | "initialized_variable_definition" => node
                .child_by_field_name("name")
                .or_else(|| node.child_by_field_name("declarator")),
            "let_declaration"
            | "assignment"
            | "assignment_statement"
            | "assignment_expression"
            | "val_definition"
            | "var_definition"
            | "local_variable_declaration"
            | "local_declaration" => node
                .child_by_field_name("pattern")
                .or_else(|| node.child_by_field_name("left"))
                .or_else(|| node.child_by_field_name("name")),
            "variable_declaration"
                if matches!(
                    self.lang,
                    TargetLang::Swift | TargetLang::Dart | TargetLang::Lua | TargetLang::Kotlin
                ) =>
            {
                node.child_by_field_name("name")
                    .or_else(|| node.child_by_field_name("pattern"))
            }
            "property_declaration" | "variable_declaration_statement" => {
                node.child_by_field_name("name").or_else(|| {
                    let mut c = node.walk();
                    node.named_children(&mut c)
                        .find(|n| matches!(n.kind(), "variable_declaration" | "pattern"))
                })
            }
            _ => None,
        };
        if let Some(name) = candidate.and_then(Self::identifier) {
            let hoist = self.lang == TargetLang::Python
                || (matches!(self.lang, TargetLang::Javascript | TargetLang::Typescript)
                    && node
                        .parent()
                        .is_some_and(|p| p.kind() == "variable_declaration"));
            let (declaration, decl_kind) = if matches!(
                kind,
                "variable_declarator" | "initialized_variable_definition"
            ) {
                match node.parent().filter(|p| {
                    matches!(
                        p.kind(),
                        "lexical_declaration"
                            | "variable_declaration"
                            | "local_variable_declaration"
                    )
                }) {
                    Some(p) => (p, p.kind()),
                    None => (node, kind),
                }
            } else {
                (node, kind)
            };
            self.record(name, declaration, decl_kind, source, false, hoist);
            // A callable passed to a factory is not the value returned by
            // that factory. Only a direct literal initializer proves identity.
            let mut initializer = node
                .child_by_field_name("value")
                .or_else(|| node.child_by_field_name("right"));
            for _ in 0..64 {
                let Some(value) = initializer else { break };
                if value.kind() == "parenthesized_expression" {
                    initializer = value.named_child(0);
                    continue;
                }
                if matches!(
                    value.kind(),
                    "function_expression"
                        | "generator_function"
                        | "arrow_function"
                        | "function_definition"
                        | "anonymous_function"
                        | "lambda_expression"
                        | "lambda_literal"
                        | "closure_expression"
                        | "lambda"
                ) && let Some(binding) = self
                    .bindings
                    .get_mut(text(name, source).trim_start_matches('$'))
                    .and_then(|values| values.last_mut())
                {
                    binding.callable = true;
                    binding.declaration = (
                        point(value),
                        (value.end_position().row + 1, value.end_position().column),
                    );
                    binding.declaration_bytes = (value.start_byte(), value.end_byte());
                }
                break;
            }
        }
    }
    fn target<'n>(&self, node: Node<'n>, kind: &str, source: &[u8]) -> Option<(Node<'n>, bool)> {
        if self.lang == TargetLang::Bash && kind == "command" {
            let name = node.child_by_field_name("name")?;
            let raw = text(name, source);
            return raw.contains('$').then_some((name, true));
        }
        if self.lang == TargetLang::Puppet && kind == "function_call" {
            let mut c = node.walk();
            let mut children = node.named_children(&mut c);
            if text(children.next()?, source) == "call" {
                return children.find(|n| n.kind() == "variable").map(|n| (n, true));
            }
            return None;
        }
        if self.lang == TargetLang::Ruby && kind == "call" {
            if text(node.child_by_field_name("method")?, source) == "call" {
                return node
                    .child_by_field_name("receiver")
                    .and_then(Self::identifier)
                    .map(|n| (n, true));
            }
            return None;
        }
        if self.lang == TargetLang::Elixir && kind == "call" {
            let target = node.child_by_field_name("target")?;
            return (target.kind() == "dot" && target.child_by_field_name("right").is_none())
                .then(|| target.child_by_field_name("left").map(|n| (n, true)))
                .flatten();
        }
        if !matches!(
            kind,
            "call"
                | "call_expression"
                | "invocation_expression"
                | "method_invocation"
                | "function_call"
                | "function_call_expression"
        ) {
            return None;
        }
        let mut target = node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("name"))
            .or_else(|| {
                let mut c = node.walk();
                node.named_children(&mut c)
                    .find(|n| matches!(n.kind(), "identifier" | "simple_identifier"))
            })?;
        if self.lang == TargetLang::Php {
            return (target.kind() == "variable_name").then_some((target, true));
        }
        if self
            .semantics
            .is_some_and(|rules| rules.call_namespace == crate::CallNamespace::NamedCallables)
        {
            return None;
        }
        if node.child_by_field_name("object").is_some()
            || node.child_by_field_name("receiver").is_some()
        {
            return None;
        }
        for _ in 0..512 {
            match target.kind() {
                "identifier" | "simple_identifier" => return Some((target, false)),
                "parenthesized_expression" | "pointer_expression" | "generic_function" => {
                    target = target
                        .child_by_field_name("function")
                        .or_else(|| target.named_child(0))?
                }
                _ => return None,
            }
        }
        None
    }
    /// Attach proven value-call provenance after native finalization. Existing
    /// callable symbols inside a binding declaration retain their precise target.
    pub fn apply(mut self, path: &Path, symbols: &[Symbol], relations: &mut Vec<Relation>) {
        if self.calls.is_empty()
            || (self.bindings.is_empty()
                && self.redirected_globals.is_empty()
                && !self.calls.iter().any(|call| call.force))
        {
            return;
        }
        let bindings: HashMap<_, _> = std::mem::take(&mut self.bindings)
            .into_iter()
            .map(|(n, v)| (n, Bindings::new(v)))
            .collect();
        self.apply_with_bindings(path, symbols, relations, &bindings);
    }

    /// Apply lexical call targets reusing an already-compiled [`BindingVisibility`]
    /// so segment trees are constructed only once per file (`PRACTICES.md` P2).
    pub fn apply_with_visibility(
        self,
        path: &Path,
        symbols: &[Symbol],
        relations: &mut Vec<Relation>,
        visibility: &BindingVisibility<'s>,
    ) {
        if self.calls.is_empty()
            || (visibility.bindings.is_empty()
                && self.redirected_globals.is_empty()
                && !self.calls.iter().any(|call| call.force))
        {
            return;
        }
        self.apply_with_bindings(path, symbols, relations, &visibility.bindings);
    }

    fn apply_with_bindings(
        self,
        path: &Path,
        symbols: &[Symbol],
        relations: &mut Vec<Relation>,
        bindings: &HashMap<&'s str, Bindings>,
    ) {
        let mut owners: Vec<&Symbol> = Vec::new();
        for symbol in symbols.iter().filter(|s| {
            matches!(s.symbol_type, SymbolType::Function | SymbolType::Method)
                && (self.lang == TargetLang::Elixir || s.callable_role_str() != Some("declaration"))
        }) {
            owners.push(symbol);
        }
        owners.sort_unstable_by_key(|s| {
            (
                symbol_point(s),
                std::cmp::Reverse((s.location.end_line, s.location.end_column)),
            )
        });
        let mut sites: HashMap<Point, Vec<usize>> = HashMap::new();
        for (i, r) in relations
            .iter()
            .enumerate()
            .filter(|(_, r)| r.relation_type == RelationType::Calls)
        {
            sites
                .entry((r.location.start_line, r.location.start_column))
                .or_default()
                .push(i);
        }
        let mut redirected = self.redirected_globals;
        redirected.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in redirected {
            if let Some(last) = merged.last_mut().filter(|last| start <= last.1) {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        for call in self.calls {
            let binding = bindings
                .get(call.name)
                .and_then(|b| b.at(call.byte))
                .filter(|binding| {
                    // Rust fn items do not capture enclosing value bindings;
                    // closures do. Function declarations remain visible items.
                    binding.function_declaration
                        || call.function.is_none_or(|scope| {
                            scope.captures || binding.function == Some(scope.start)
                        })
                });
            let global_region = merged.partition_point(|&(start, _)| start <= call.byte);
            let redirected_global =
                binding.is_none() && global_region > 0 && call.byte < merged[global_region - 1].1;
            if !call.force && binding.is_none() && !redirected_global {
                continue;
            }
            let known = binding
                .filter(|binding| binding.callable)
                .and_then(|binding| {
                    // Source identity is authoritative: private self names and aliases
                    // can differ from the canonical symbol's displayed name.
                    let first = owners.partition_point(|s| symbol_point(s) < binding.declaration.0);
                    let last = owners.partition_point(|s| symbol_point(s) <= binding.declaration.0);
                    // The declaration itself must match, never a sole descendant
                    // left after a closure or other callable was filtered out.
                    (last == first + 1
                        && (
                            owners[first].location.end_line,
                            owners[first].location.end_column,
                        ) <= binding.declaration.1)
                        .then(|| owners[first])
                });
            let mut indices = sites
                .get(&(call.location.start_line, call.location.start_column))
                .cloned()
                .unwrap_or_default();
            if indices.is_empty() {
                // A native emitter may omit an anonymous invocation entirely.
                // The traversal already established its lexical callable scope.
                // Resolve that exact source start in the per-file index instead
                // of searching every preceding function at every omitted site.
                let owner = call.function.and_then(|scope| {
                    if scope.end_point < (call.location.end_line, call.location.end_column) {
                        return None;
                    }
                    let first =
                        owners.partition_point(|symbol| symbol_point(symbol) < scope.start_point);
                    let last =
                        owners.partition_point(|symbol| symbol_point(symbol) <= scope.start_point);
                    (last == first + 1).then(|| owners[first])
                });
                if let Some(owner) = owner {
                    let mut location = call.location.clone();
                    location.file = path.to_string_lossy().into_owned();
                    indices.push(relations.len());
                    relations.push(Relation {
                        from: owner
                            .qualified_name
                            .clone()
                            .unwrap_or_else(|| owner.name.clone()),
                        to: call.name.into(),
                        relation_type: RelationType::Calls,
                        location,
                        language: Some(self.language.clone()),
                        exact_callable_resolution: true,
                        from_identity_discriminator: Some(
                            owner.identity_discriminator.as_deref().unwrap_or("").into(),
                        ),
                        call_site_start_byte: u32::try_from(call.byte).ok(),
                        ..Default::default()
                    });
                }
            }
            for index in indices {
                let r = &mut relations[index];
                if self.lang == TargetLang::Ruby
                    && r.to_type_hint.is_some()
                    && !r.inferred_callable_owner
                {
                    // Preserve a receiver type proven by the native plugin;
                    // project objects may define an ordinary `call` method.
                    continue;
                }
                if let Some(target) = known {
                    let qualified = target.qualified_name.as_deref().unwrap_or(&target.name);
                    if binding.is_some_and(|binding| binding.function_declaration)
                        && r.exact_callable_resolution
                        && r.to_identity_discriminator.is_some()
                        && r.to_qualified_hint.as_deref().unwrap_or(&r.to) == qualified
                    {
                        r.lexical_callable_target = target.qualified_name_origin
                            == crate::QualifiedNameOrigin::Lexical
                            && r.to_identity_discriminator_str()
                                == target.identity_discriminator_str();
                        // The native signature resolver already selected a member
                        // of this lexical overload family; visibility does not
                        // change its argument-based overload selection.
                        continue;
                    }
                    r.to = qualified.to_owned();
                    r.to_qualified_hint = Some(qualified.to_owned());
                    r.to_qualified_hint_origin = target.qualified_name_origin;
                    r.to_identity_discriminator =
                        Some(target.identity_discriminator_str().unwrap_or("").into());
                    r.lexical_callable_target =
                        target.qualified_name_origin == crate::QualifiedNameOrigin::Lexical;
                    r.to_type_hint = None;
                    r.inferred_callable_owner = false;
                    r.indirect_call = false;
                    r.exact_callable_resolution = true;
                    continue;
                }
                r.to = call.name.into();
                r.to_type_hint = None;
                r.inferred_callable_owner = false;
                r.to_identity_discriminator = None;
                r.lexical_callable_target = false;
                r.to_qualified_hint = None;
                r.to_qualified_hint_origin = crate::QualifiedNameOrigin::Native;
                r.exact_callable_resolution = true;
                r.indirect_call = true;
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_mutation_does_not_shadow_rust_function_call() {
        let src = br#"
struct State { count: i32 }
fn helper() -> i32 { 1 }
fn mutate_and_call(mut helper_state: State) -> i32 {
    helper_state.count = 2;
    helper()
}
"#;
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(src, None).unwrap();
        let mut lct = LexicalCallTargets::new("rust");
        let mut stack = vec![tree.root_node()];
        while let Some(n) = stack.pop() {
            lct.observe(n, src);
            for i in (0..n.child_count()).rev() {
                if let Some(c) = n.child(i) {
                    stack.push(c);
                }
            }
        }
        assert!(
            !lct.bindings.contains_key("helper"),
            "field mutation must not bind helper"
        );
        assert_eq!(
            lct.bindings.get("helper_state").map(Vec::len),
            Some(1),
            "field mutation `helper_state.count = 2` must not record a second binding"
        );
    }
}
