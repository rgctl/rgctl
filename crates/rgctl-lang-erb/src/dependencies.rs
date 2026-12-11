//! Ruby syntax evidence for dependencies, with template coordinates preserved.
use crate::plugin::ErbPlugin;
use rgctl_plugin_api::{Error, Result};
use std::{collections::HashMap, path::Path};
use tree_sitter::Node;

const AST_MAX_DEPTH: usize = 2048;

#[derive(Default)]
pub(crate) struct BlockDependencies {
    pub variables: Vec<String>,
    pub facts: Vec<String>,
    pub scope_refs: Vec<String>,
}

struct Owner {
    block: usize,
    start: usize,
    end: usize,
}

/// One Ruby parse and one dependency walk per template. Positions in the Ruby
/// view remain original template bytes; inert regions are spaces/newlines.
pub(crate) struct DependencyIndex {
    blocks: HashMap<usize, BlockDependencies>,
}

impl DependencyIndex {
    pub(crate) fn new(root: Node<'_>, source: &[u8], file: &Path) -> Result<Self> {
        let mut view: Vec<_> = source
            .iter()
            .map(|byte| if *byte == b'\n' { b'\n' } else { b' ' })
            .collect();
        let mut owners = Vec::new();
        let mut pending = vec![(root, 0)];
        while let Some((node, depth)) = pending.pop() {
            if depth > AST_MAX_DEPTH {
                continue;
            }
            if matches!(node.kind(), "directive" | "output_directive") {
                for child in node.named_children(&mut node.walk()) {
                    if child.kind() != "code" {
                        continue;
                    }
                    if let (Some(target), Some(code)) = (
                        view.get_mut(child.byte_range()),
                        source.get(child.byte_range()),
                    ) {
                        target.copy_from_slice(code);
                    }
                    // Adjacent ERB directives are separate Ruby statements.
                    // A semicolon in masked closing markup preserves byte/line
                    // coordinates, and remains inert inside a Ruby line comment.
                    if child.end_byte() < node.end_byte()
                        && let Some(separator) = view.get_mut(child.end_byte())
                    {
                        *separator = b';';
                    }
                    owners.push(Owner {
                        block: node.start_byte(),
                        start: child.start_byte(),
                        end: child.end_byte(),
                    });
                }
            }
            for index in (0..node.named_child_count()).rev() {
                if let Some(child) = node.named_child(index) {
                    pending.push((child, depth + 1));
                }
            }
        }
        owners.sort_by_key(|owner| owner.start);
        // Embedded Ruby uses its own pooled parser key and must not replace
        // the original ERB tree captured for lossless/Green-CST reuse.
        let tree = rgctl_plugin_api::with_thread_local_parser(
            "erb:ruby",
            tree_sitter_ruby::LANGUAGE.into(),
            |parser| parser.parse(&view, None),
        )
        .ok_or_else(|| Error::ParseError {
            file: file.to_path_buf(),
            line: 0,
            message: "parse failed for embedded Ruby".to_owned(),
        })?;
        let mut blocks = HashMap::<usize, BlockDependencies>::new();
        let mut pending = vec![(tree.root_node(), 0, false)];
        while let Some((node, depth, write_only)) = pending.pop() {
            if depth > AST_MAX_DEPTH {
                continue;
            }
            let at = owners.partition_point(|owner| owner.start <= node.start_byte());
            if let Some(owner) = at.checked_sub(1).and_then(|index| owners.get(index))
                && node.end_byte() <= owner.end
            {
                match node.kind() {
                    "instance_variable" if !write_only => {
                        if let Ok(token) = node.utf8_text(source) {
                            blocks
                                .entry(owner.block)
                                .or_default()
                                .variables
                                .extend(ErbPlugin::extract_at_variables(token));
                        }
                    }
                    "element_reference" if !write_only => {
                        // Classify only maximal chains. Rewalking every prefix
                        // would be quadratic for a deeply nested fact path.
                        let outer = node.parent().is_some_and(|parent| {
                            parent.kind() == "element_reference"
                                && parent
                                    .child_by_field_name("object")
                                    .is_some_and(|object| object.id() == node.id())
                        });
                        if !outer && let Some((base, key)) = static_access_base(node, source) {
                            if base.kind() == "instance_variable"
                                && base.utf8_text(source).ok() == Some("@facts")
                            {
                                if let Ok(text) = node.utf8_text(source) {
                                    blocks
                                        .entry(owner.block)
                                        .or_default()
                                        .facts
                                        .extend(ErbPlugin::extract_fact_paths(text));
                                }
                            } else if base.kind() == "identifier"
                                && base.utf8_text(source).ok() == Some("scope")
                                && let Some(value) = quoted_key(key, source)
                                && !value.is_empty()
                            {
                                // The CST proves one unescaped literal key.
                                // Text inside that key is never reparsed as Ruby.
                                blocks
                                    .entry(owner.block)
                                    .or_default()
                                    .scope_refs
                                    .push(value.to_owned());
                            }
                        }
                    }
                    _ => {}
                }
            }
            // Ruby gives literal content, comments and interpolation distinct
            // node kinds, including percent literals, regexes and heredocs.
            for index in (0..node.named_child_count()).rev() {
                if let Some(child) = node.named_child(index) {
                    let child_write = (node.kind() == "assignment"
                        && node
                            .child_by_field_name("left")
                            .is_some_and(|left| left.id() == child.id()))
                        || (write_only
                            && matches!(
                                node.kind(),
                                "left_assignment_list"
                                    | "destructured_left_assignment"
                                    | "rest_assignment"
                            ));
                    pending.push((child, depth + 1, child_write));
                }
            }
        }
        for dependencies in blocks.values_mut() {
            dependencies.variables.sort();
            dependencies.variables.dedup();
        }
        Ok(Self { blocks })
    }

    pub(crate) fn block(&self, start: usize) -> Option<&BlockDependencies> {
        self.blocks.get(&start)
    }
}

/// Only literal string subscripts establish the existing static fact/scope
/// path contract. Interpolated or escaped keys need separate evaluation proof.
fn static_access_base<'tree>(
    mut node: Node<'tree>,
    source: &[u8],
) -> Option<(Node<'tree>, Node<'tree>)> {
    let mut root_key = None;
    for _ in 0..AST_MAX_DEPTH {
        if node.kind() != "element_reference" {
            return Some((node, root_key?));
        }
        let object = node.child_by_field_name("object")?;
        let mut count = 0;
        for child in node.named_children(&mut node.walk()) {
            if child.id() == object.id() {
                continue;
            }
            if child.kind() != "string"
                || quoted_key(child, source).is_none()
                || child
                    .named_children(&mut child.walk())
                    .any(|part| part.kind() != "string_content")
            {
                return None;
            }
            root_key = Some(child);
            count += 1;
        }
        if count != 1 {
            return None;
        }
        node = object;
    }
    None
}

// Percent/escaped/interpolated key forms need actual Ruby value decoding.
// Conservatively retain only exact ordinary quoted keys rather than mistake
// literal content for a nested access or strip a percent-literal delimiter.
fn quoted_key<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let text = node.utf8_text(source).ok()?;
    let first = *text.as_bytes().first()?;
    if !matches!(first, b'\'' | b'"') || text.as_bytes().last().copied() != Some(first) {
        return None;
    }
    text.get(1..text.len().checked_sub(1)?)
}
