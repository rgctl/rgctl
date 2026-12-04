//! Java static fields reuse declaration storage; no synthetic object receiver.
use super::*;

/// Index only source-declared static fields. A receiver spelling alone never
/// proves a static access if a local/parameter declaration shadows that name.
#[allow(clippy::too_many_arguments)]
pub(super) fn index(
    root: Node<'_>,
    source: &[u8],
    scopes: &EnvironmentScopes,
    decls: &[Declaration],
    by_name: &HashMap<String, Vec<usize>>,
    stores: &HashMap<EnvironmentBinding, Vec<ValueRef>>,
    values: &HashMap<(Uuid, OperandSpan), ExpressionId>,
    limits: EnvironmentLimits,
    out: &mut EnvironmentFacts,
) -> Result<()> {
    let static_decls: Vec<_> = decls
        .iter()
        .filter(|d| d.field && scopes.is_static(d.at))
        .collect();
    for d in &static_decls {
        let Some(node) =
            root.named_descendant_for_byte_range(d.at.start as usize, d.at.end as usize)
        else {
            continue;
        };
        let Some(owner) = scopes.class_name(node).map(str::to_owned) else {
            continue;
        };
        let binding = EnvironmentBinding {
            owner: d.owner,
            declaration: d.at,
        };
        out.exports.push(EnvironmentExport {
            name: format!("{owner}.{}", d.name),
            binding,
            values: stores.get(&binding).cloned().unwrap_or_default(),
        });
    }
    let imports: HashMap<_, _> = environment_children(root)
        .filter(|n| n.kind() == "import_declaration")
        .filter_map(|n| {
            let text = n
                .utf8_text(source)
                .ok()?
                .trim()
                .trim_end_matches(';')
                .trim_start_matches("import")
                .trim();
            if text.starts_with("static ") || text.ends_with(".*") {
                return None;
            }
            Some((text.rsplit('.').next()?.to_owned(), text.to_owned()))
        })
        .collect();
    let mut declared_types = HashMap::<String, Option<String>>::new();
    let mut work = vec![root];
    let mut visited = 0;
    while let Some(n) = work.pop() {
        visited += 1;
        if visited > limits.max_nodes {
            out.diagnostics.push(EnvironmentDiagnostic::LimitReached);
            break;
        }
        if matches!(
            n.kind(),
            "class_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "record_declaration"
        ) && let Some(name) = scopes.class_name(n).map(str::to_owned)
        {
            // Index each qualified suffix once; ambiguous short names remain unresolved.
            for start in std::iter::once(0).chain(name.match_indices('.').map(|(at, _)| at + 1)) {
                declared_types
                    .entry(name[start..].to_owned())
                    .and_modify(|old| {
                        if old.as_deref() != Some(&name) {
                            *old = None;
                        }
                    })
                    .or_insert_with(|| Some(name.clone()));
            }
        }
        work.extend(environment_children(n));
    }
    let mut stack = vec![root];
    let mut count = 0;
    let static_exports: HashSet<String> = out.exports.iter().map(|e| e.name.clone()).collect();
    let is_static_type_chain = |mut expr: tree_sitter::Node<'_>| -> bool {
        for _ in 0..256 {
            match expr.kind() {
                "identifier" => {
                    return expr
                        .utf8_text(source)
                        .ok()
                        .is_some_and(|t| t != "this" && t != "super");
                }
                "scoped_identifier" => {
                    let Some(scope) = expr.child_by_field_name("scope") else {
                        return false;
                    };
                    expr = scope;
                }
                "field_access" => {
                    let Some(obj) = expr.child_by_field_name("object") else {
                        return false;
                    };
                    expr = obj;
                }
                _ => return false,
            }
        }
        false
    };
    while let Some(node) = stack.pop() {
        count += 1;
        if count > limits.max_nodes
            || out.external_reads.len() + out.external_stores.len() > limits.max_checks
        {
            out.diagnostics.push(EnvironmentDiagnostic::LimitReached);
            break;
        }
        if node.kind() == "field_access"
            && let (Some(base), Some(field)) = (
                node.child_by_field_name("object"),
                node.child_by_field_name("field"),
            )
            && (base.kind() == "this" || is_static_type_chain(base))
            && let (Ok(base_text), Ok(field_text)) =
                (base.utf8_text(source), field.utf8_text(source))
        {
            let at = span(base)?;
            // Explicit type names only; unresolved instance fields are handled
            // by receiver origins. Shadowed type names cannot be static proofs.
            let root_ident = base_text.split('.').next().unwrap_or(base_text);
            let shadow = by_name
                .get(root_ident)
                .into_iter()
                .flatten()
                .any(|&i| contains(decls[i].scope, at));
            let own = scopes.class_name(node).map(str::to_owned);
            let owner = if shadow {
                None
            } else if base.kind() == "this" {
                own.filter(|owner| static_exports.contains(&format!("{owner}.{field_text}")))
            } else if let Some(import) = imports.get(base_text) {
                Some(import.clone())
            } else {
                if let Some(Some(owner)) = declared_types.get(base_text) {
                    Some(owner.clone())
                } else if base_text.contains('.')
                    && base_text
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '.' || c == '_' || c == '$')
                {
                    Some(base_text.into())
                } else {
                    own.as_deref()
                        .and_then(|s| s.rsplit_once('.'))
                        .map(|(p, _)| format!("{p}.{base_text}"))
                }
            };
            if let Some(owner) = owner {
                let name = format!("{owner}.{field_text}");
                let function = scopes.owner(node);
                let assignment = node.parent().filter(|n| {
                    n.kind() == "assignment_expression"
                        && n.child_by_field_name("left") == Some(node)
                });
                if let Some(assignment) = assignment {
                    let value = assignment
                        .child_by_field_name("right")
                        .and_then(|n| span(n).ok())
                        .and_then(|s| values.get(&(function, s)))
                        .map(|&expression| ValueRef {
                            function,
                            expression,
                        });
                    out.external_stores.push(EnvironmentExternalStore {
                        module: "@java".into(),
                        name,
                        value,
                    });
                } else if let Some(&expression) = values.get(&(function, span(node)?)) {
                    out.external_reads.push(EnvironmentExternalRead {
                        value: ValueRef {
                            function,
                            expression,
                        },
                        module: "@java".into(),
                        name,
                    });
                }
            }
        }
        stack.extend(environment_children(node));
    }
    Ok(())
}
