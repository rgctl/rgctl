//! Elixir's callable namespace is qualified by source arity, including pipelines.
use rgctl_plugin_api::{
    CallSignature, CallableSignature, Relation, RelationType, SignatureArgument,
    SignatureParameter, Symbol,
};
use tree_sitter::Node;
fn child<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).find(|n| n.kind() == kind)
}

pub(crate) fn symbol(
    mut symbol: Symbol,
    node: Node<'_>,
    source: &[u8],
    policy: rgctl_plugin_helpers::callable_identity::Policy,
) -> Symbol {
    symbol = rgctl_plugin_helpers::callable_identity::symbol(symbol, node, source, policy);
    let head = node
        .child_by_field_name("target")
        .or_else(|| node.named_child(0))
        .and_then(|n| n.utf8_text(source).ok());
    if !matches!(head, Some("def" | "defp" | "defmacro" | "defmacrop")) {
        return symbol;
    }
    let head = child(node, "arguments").and_then(|n| n.named_child(0));
    let head = head.map(|n| {
        if n.kind() == "binary_operator" {
            n.child_by_field_name("left").unwrap_or(n)
        } else {
            n
        }
    });
    let mut parameters = Vec::new();
    if let Some(arguments) = head.and_then(|n| child(n, "arguments")) {
        let mut cursor = arguments.walk();
        for parameter in arguments
            .named_children(&mut cursor)
            .filter(|n| !n.is_extra())
        {
            let raw = parameter.utf8_text(source).unwrap_or("");
            parameters.push(SignatureParameter {
                name: if parameter.kind() == "identifier" {
                    Some(raw.into())
                } else {
                    None
                },
                optional: raw.contains("\\\\"),
                ..Default::default()
            });
        }
    }
    symbol.callable_signature = Some(Box::new(CallableSignature {
        parameters,
        ..Default::default()
    }));
    symbol
}
pub(crate) fn annotate(node: Node<'_>, relations: &mut [Relation], source: &[u8]) {
    let mut arguments = Vec::new();
    if let Some(parent) = node.parent().filter(|p| p.kind() == "binary_operator") {
        if parent
            .child_by_field_name("right")
            .is_some_and(|right| right.id() == node.id())
            && parent
                .child_by_field_name("operator")
                .and_then(|op| op.utf8_text(source).ok())
                == Some("|>")
        {
            arguments.push(SignatureArgument::default());
        }
    }
    if let Some(args) = child(node, "arguments") {
        let mut cursor = args.walk();
        arguments.extend(
            args.named_children(&mut cursor)
                .filter(|n| !n.is_extra())
                .map(|_| SignatureArgument::default()),
        );
    }
    if child(node, "do_block").is_some() {
        arguments.push(SignatureArgument::default());
    }
    let signature = CallSignature {
        arguments,
        ..Default::default()
    };
    for relation in relations
        .iter_mut()
        .filter(|r| r.relation_type == RelationType::Calls)
    {
        relation.call_signature = Some(Box::new(signature.clone()));
    }
}
