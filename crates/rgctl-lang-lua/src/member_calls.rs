//! Proven local-table slots, independent of Lua colon/dot invocation sugar.
use rgctl_plugin_api::{BindingVisibility, Relation, RelationType, Symbol};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

type Binding = (usize, usize);
type Slot<'s> = (Binding, &'s str);

fn member(node: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    if !matches!(
        node.kind(),
        "dot_index_expression" | "method_index_expression"
    ) {
        return None;
    }
    Some((
        node.child_by_field_name("table")?,
        node.child_by_field_name("field")
            .or_else(|| node.child_by_field_name("method"))?,
    ))
}
fn binding(node: Node<'_>, source: &[u8], values: &BindingVisibility<'_>) -> Option<Binding> {
    if node.kind() != "identifier" {
        return None;
    }
    values
        .binding_at(node.utf8_text(source).ok()?, node.start_byte())?
        .identifier
}

#[derive(Default)]
pub(crate) struct MemberCalls<'tree> {
    tables: HashSet<Binding>,
    methods: Vec<(Node<'tree>, usize)>,
    writes: Vec<Node<'tree>>,
    aliases: Vec<Node<'tree>>,
    calls: Vec<Node<'tree>>,
}
impl<'tree> MemberCalls<'tree> {
    /// Observe assignments once in the existing bounded native traversal.
    pub(crate) fn observe(&mut self, node: Node<'tree>) {
        if node.kind() == "function_call" {
            self.calls.push(node);
        }
        if node.kind() == "field" {
            if let Some(value) = node
                .child_by_field_name("value")
                .filter(|value| value.kind() == "identifier")
            {
                self.aliases.push(value);
            }
        }
        if node.kind() == "return_statement" {
            for list in node
                .named_children(&mut node.walk())
                .filter(|child| child.kind() == "expression_list")
            {
                self.aliases.extend(
                    list.named_children(&mut list.walk())
                        .filter(|value| value.kind() == "identifier"),
                );
            }
        }
        if node.kind() != "assignment_statement" {
            return;
        }
        let mut cursor = node.walk();
        let mut variables = None;
        let mut expressions = None;
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "variable_list" => variables = Some(child),
                "expression_list" => expressions = Some(child),
                _ => {}
            }
        }
        let Some(variables) = variables else { return };
        let local = node
            .parent()
            .is_some_and(|parent| parent.kind() == "variable_declaration");
        let mut lhs = variables.walk();
        let mut rhs = expressions.map(|value| value.walk());
        let mut values = expressions.zip(rhs.as_mut()).map(|(value, cursor)| {
            value
                .named_children(cursor)
                .filter(|value| !value.is_extra())
        });
        for name in variables.children_by_field_name("name", &mut lhs) {
            let value = values.as_mut().and_then(Iterator::next);
            if local
                && name.kind() == "identifier"
                && value.is_some_and(|value| value.kind() == "table_constructor")
            {
                self.tables.insert((name.start_byte(), name.end_byte()));
            }
            if !local {
                self.writes.push(name);
            }
            if let Some(value) = value.filter(|value| value.kind() == "identifier") {
                self.aliases.push(value);
            }
        }
    }
    pub(crate) fn declaration(&mut self, node: Node<'tree>, index: usize) {
        if let Some(name) = node
            .child_by_field_name("name")
            .filter(|name| member(*name).is_some())
        {
            self.methods.push((name, index));
        }
    }
    pub(crate) fn finish<'s>(
        self,
        source: &'s [u8],
        values: &BindingVisibility<'_>,
    ) -> MemberTargets<'s> {
        let mut targets = MemberTargets {
            tables: self.tables,
            slots: HashMap::new(),
        };
        let mut invalid = HashSet::new();
        let mut invalid_slots = HashSet::new();
        let mut uncertain_members = HashSet::new();
        let mut computed_write = false;
        // A table passed to arbitrary code can have its slots changed. The
        // explicit self argument of a proven own dot-call is the same receiver,
        // not evidence of an unrelated alias. No argument-count gate is needed.
        let mut declared_slots = HashSet::new();
        for &(node, _) in &self.methods {
            if let Some((receiver, name)) = member(node) {
                if let (Some(key), Ok(name)) =
                    (binding(receiver, source, values), name.utf8_text(source))
                {
                    declared_slots.insert((key, name));
                }
            }
        }
        for call in self.calls {
            let own =
                call.child_by_field_name("name")
                    .and_then(member)
                    .and_then(|(receiver, name)| {
                        let key = binding(receiver, source, values)?;
                        let name = name.utf8_text(source).ok()?;
                        declared_slots.contains(&(key, name)).then_some(key)
                    });
            let mutator = call
                .child_by_field_name("name")
                .and_then(|name| name.utf8_text(source).ok())
                .is_some_and(|name| matches!(name, "rawset" | "setmetatable"));
            if let Some(arguments) = call.child_by_field_name("arguments") {
                for argument in arguments.named_children(&mut arguments.walk()) {
                    if let Some(key) = binding(argument, source, values) {
                        if targets.tables.contains(&key) && own != Some(key) {
                            invalid.insert(key);
                        } else if mutator && !targets.tables.contains(&key) {
                            computed_write = true;
                        }
                    } else if mutator && argument.kind() == "identifier" {
                        computed_write = true;
                    }
                }
            }
        }
        for alias in self.aliases {
            if let Some(key) = binding(alias, source, values) {
                invalid.insert(key);
            }
        }
        for write in self.writes {
            if let Some(key) = binding(write, source, values) {
                invalid.insert(key);
            } else if let Some((receiver, name)) = member(write) {
                if let Ok(name) = name.utf8_text(source) {
                    if let Some(key) = binding(receiver, source, values) {
                        invalid_slots.insert((key, name));
                    } else {
                        uncertain_members.insert(name);
                    }
                }
            } else if write.kind() == "bracket_index_expression" {
                computed_write = true;
            }
        }
        for (node, index) in self.methods {
            let Some((receiver, name)) = member(node) else {
                continue;
            };
            let Some(key) = binding(receiver, source, values) else {
                continue;
            };
            let Ok(name) = name.utf8_text(source) else {
                continue;
            };
            if !computed_write
                && targets.tables.contains(&key)
                && !invalid.contains(&key)
                && !invalid_slots.contains(&(key, name))
                && !uncertain_members.contains(name)
            {
                targets
                    .slots
                    .entry((key, name))
                    .and_modify(|previous| *previous = None)
                    .or_insert(Some(index));
            }
        }
        targets
    }
}

pub(crate) struct MemberTargets<'s> {
    tables: HashSet<Binding>,
    slots: HashMap<Slot<'s>, Option<usize>>,
}
impl MemberTargets<'_> {
    pub(crate) fn annotate(
        &self,
        call: Node<'_>,
        source: &[u8],
        values: &BindingVisibility<'_>,
        symbols: &[Symbol],
        relations: &mut [Relation],
    ) {
        let Some(head) = call.child_by_field_name("name") else {
            return;
        };
        if !matches!(
            head.kind(),
            "dot_index_expression" | "method_index_expression" | "bracket_index_expression"
        ) {
            return;
        }
        let selected = member(head)
            .and_then(|(receiver, name)| {
                let key = binding(receiver, source, values)?;
                if !self.tables.contains(&key) {
                    return None;
                }
                let name = name.utf8_text(source).ok()?;
                self.slots.get(&(key, name)).copied().flatten()
            })
            .and_then(|index| symbols.get(index));
        for relation in relations
            .iter_mut()
            .filter(|relation| relation.relation_type == RelationType::Calls)
        {
            relation.to_type_hint = None;
            relation.inferred_callable_owner = false;
            relation.dispatch = None;
            relation.to_identity_discriminator = None;
            relation.lexical_callable_target = false;
            relation.to_qualified_hint = None;
            relation.indirect_call = true;
            relation.exact_callable_resolution = true;
            if let Some(target) = selected {
                let qualified = target.qualified_name.as_deref().unwrap_or(&target.name);
                relation.to = qualified.into();
                relation.to_qualified_hint = Some(qualified.into());
                relation.to_qualified_hint_origin = target.qualified_name_origin;
                relation.to_identity_discriminator =
                    Some(target.identity_discriminator_str().unwrap_or("").into());
                relation.lexical_callable_target = true;
                relation.indirect_call = false;
            }
        }
    }
}
