//! Per-file scope intervals; native reads never walk their ancestor chains.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Context {
    owner: Uuid,
    class: Option<OperandSpan>,
    body: Option<OperandSpan>,
    function_scope: (OperandSpan, bool),
    block_scope: (OperandSpan, bool),
    static_field: bool,
    capture_barrier: Option<Uuid>,
}
struct ScopeEvent {
    at: u32,
    entering: bool,
    depth: usize,
    context: usize,
}
pub(super) struct EnvironmentScopes<'source> {
    pub(super) native_bindings: Vec<rgctl_plugin_api::LexicalBinding<'source>>,
    pub(super) native_visibility: Option<rgctl_plugin_api::BindingVisibility<'source>>,
    definition_owners: HashMap<OperandSpan, Uuid>,
    literal_definitions: HashSet<OperandSpan>,
    capture_barriers: HashMap<Uuid, Option<Uuid>>,
    events: Vec<ScopeEvent>,
    contexts: Vec<Context>,
    exact: HashMap<usize, usize>,
    pub(super) class_names: HashMap<OperandSpan, String>,
    pub(super) package: String,
    pub(super) limited: bool,
    python: bool,
}
impl<'source> EnvironmentScopes<'source> {
    pub(super) fn build(
        root: Node<'_>,
        source: &'source [u8],
        language: &str,
        ids: &HashMap<OperandSpan, Uuid>,
        module: Uuid,
        limits: EnvironmentLimits,
        semantics: Option<&'static rgctl_plugin_api::LanguageSemantics>,
    ) -> Result<Self> {
        let mut native = semantics.map(rgctl_plugin_api::LexicalCallTargets::with_semantics);
        let root_span = span(root)?;
        let default = Context {
            owner: module,
            class: None,
            body: None,
            function_scope: (root_span, false),
            block_scope: (root_span, false),
            static_field: false,
            capture_barrier: None,
        };
        let package = environment_children(root)
            .find(|n| n.kind() == "package_declaration")
            .and_then(|n| {
                environment_children(n)
                    .find(|n| matches!(n.kind(), "identifier" | "scoped_identifier"))
            })
            .and_then(|n| n.utf8_text(source).ok())
            .unwrap_or("")
            .to_owned();
        let mut result = Self {
            native_bindings: Vec::new(),
            native_visibility: None,
            definition_owners: HashMap::new(),
            literal_definitions: HashSet::new(),
            capture_barriers: HashMap::new(),
            events: Vec::new(),
            contexts: vec![default],
            exact: HashMap::new(),
            class_names: HashMap::new(),
            package,
            limited: false,
            python: language == "python",
        };
        let mut stack = vec![(root, 0usize, 0usize)];
        let mut visited = 0usize;
        while let Some((node, before, depth)) = stack.pop() {
            if visited >= limits.max_nodes
                || depth > 2048
                || result.events.len() / 2 >= limits.max_declarations
            {
                result.limited = true;
                break;
            }
            visited += 1;
            if let Some(bindings) = native.as_mut() {
                bindings.observe(node, source);
            }
            let at = span(node)?;
            let before_context = result.contexts[before];
            let mut context = before_context;
            if node.parent().is_some()
                && let Some(&owner) = ids.get(&at)
            {
                result.definition_owners.insert(at, before_context.owner);
                if crate::language_profile::native_callable_literal(language, node.kind()) {
                    result.literal_definitions.insert(at);
                }
                context.owner = owner;
                context.static_field = false;
                if node.kind() == "function_item"
                    && semantics.is_some_and(|rules| !rules.function_items_capture)
                {
                    context.capture_barrier = Some(owner);
                }
                result
                    .capture_barriers
                    .insert(owner, context.capture_barrier);
            }
            if is_class(node.kind()) {
                context.function_scope = (at, true);
                context.block_scope = (at, true);
                context.static_field = false;
                if matches!(
                    node.kind(),
                    "class_declaration"
                        | "class_definition"
                        | "interface_declaration"
                        | "enum_declaration"
                        | "record_declaration"
                ) {
                    if let Some(name) = node
                        .child_by_field_name("name")
                        .and_then(|n| n.utf8_text(source).ok())
                    {
                        let prefix = before_context
                            .class
                            .and_then(|id| result.class_names.get(&id))
                            .map(String::as_str)
                            .unwrap_or(&result.package);
                        let qualified = if prefix.is_empty() {
                            name.into()
                        } else {
                            format!("{prefix}.{name}")
                        };
                        result.class_names.insert(at, qualified);
                    }
                    context.class = Some(at);
                    context.body = None;
                } else if matches!(node.kind(), "class_body" | "enum_body" | "interface_body") {
                    context.body = Some(at);
                }
            } else if ids.contains_key(&at) && node.parent().is_some() {
                context.function_scope = (at, false);
                context.block_scope = (at, false);
            } else if is_block(node.kind())
                || semantics.is_some_and(|rules| (rules.lexical_scope)(node.kind()))
            {
                context.block_scope = (at, false);
            }
            if language == "java"
                && matches!(node.kind(), "field_declaration" | "constant_declaration")
            {
                context.static_field = rgctl_plugin_helpers::java::is_static(node);
                let owner_span = if context.static_field {
                    context.class
                } else {
                    context.body
                };
                if let Some(&owner) = owner_span.and_then(|at| ids.get(&at)) {
                    context.owner = owner;
                }
            }
            let context_index = if context != before_context {
                let index = result.contexts.len();
                result.contexts.push(context);
                index
            } else {
                before
            };
            if context_index != before && at.start < at.end {
                result.events.push(ScopeEvent {
                    at: at.start,
                    entering: true,
                    depth,
                    context: context_index,
                });
                result.events.push(ScopeEvent {
                    at: at.end,
                    entering: false,
                    depth,
                    context: before,
                });
            }
            if context_index != before
                || node
                    .named_child(0)
                    .is_some_and(|child| child.start_byte() == node.start_byte())
                || node.parent().is_none()
            {
                result.exact.insert(node.id(), context_index);
            }
            let base = stack.len();
            for child in environment_children(node) {
                if stack.len() + visited >= limits.max_nodes {
                    result.limited = true;
                    break;
                }
                stack.push((child, context_index, depth + 1));
            }
            stack[base..].reverse();
            if result.limited {
                break;
            }
        }
        if let Some(native) = native.as_ref() {
            result.native_visibility = Some(native.value_visibility());
            for binding in native.binding_facts() {
                if result.native_bindings.len() >= limits.max_declarations {
                    result.limited = true;
                    break;
                }
                result.native_bindings.push(binding);
            }
        }
        result.native_bindings.sort_by_key(|binding| {
            (
                binding.identifier,
                binding.declaration,
                binding.visibility,
                binding.name,
                binding.function,
                binding.callable,
                binding.function_declaration,
            )
        });
        result.events.sort_by_key(|e| {
            (
                e.at,
                e.entering,
                if e.entering {
                    e.depth
                } else {
                    usize::MAX - e.depth
                },
            )
        });
        Ok(result)
    }
    fn at(&self, at: u32) -> Context {
        let next = self.events.partition_point(|event| event.at <= at);
        if next == 0 {
            self.contexts[0]
        } else {
            self.contexts[self.events[next - 1].context]
        }
    }
    fn for_node(&self, node: Node<'_>) -> Context {
        self.exact
            .get(&node.id())
            .map(|&id| self.contexts[id])
            .unwrap_or_else(|| self.at(node.start_byte() as u32))
    }
    fn parent(&self, node: Node<'_>) -> Context {
        node.parent()
            .map(|parent| self.for_node(parent))
            .unwrap_or(self.contexts[0])
    }
    pub(super) fn named_definition_owner(&self, at: OperandSpan) -> Option<Uuid> {
        (!self.literal_definitions.contains(&at))
            .then(|| self.definition_owners.get(&at).copied())
            .flatten()
    }
    pub(super) fn can_capture(
        &self,
        reader: Uuid,
        declaration: &Declaration,
        module: Uuid,
    ) -> bool {
        let Some(Some(barrier)) = self.capture_barriers.get(&reader) else {
            return true;
        };
        declaration.function_declaration
            || declaration.owner == module
            || self.capture_barriers.get(&declaration.owner) == Some(&Some(*barrier))
    }
    pub(super) fn owner_at(&self, byte: u32) -> Uuid {
        self.at(byte).owner
    }
    pub(super) fn owner(&self, node: Node<'_>) -> Uuid {
        self.for_node(node).owner
    }
    pub(super) fn class(&self, node: Node<'_>) -> Option<OperandSpan> {
        self.parent(node).class
    }
    pub(super) fn scope(&self, node: Node<'_>, function_scoped: bool) -> (OperandSpan, bool) {
        let context = self.parent(node);
        if function_scoped || self.python {
            context.function_scope
        } else {
            context.block_scope
        }
    }
    pub(super) fn is_static(&self, at: OperandSpan) -> bool {
        self.at(at.start).static_field
    }
    pub(super) fn class_name(&self, node: Node<'_>) -> Option<&str> {
        self.for_node(node)
            .class
            .and_then(|at| self.class_names.get(&at))
            .map(String::as_str)
    }
}
