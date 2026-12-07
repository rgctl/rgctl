//! Source-written ECMAScript default imports resolve to actual declarations.
//! These contracts intentionally include competing aliases and declarations.
use super::*;
use std::collections::BTreeSet;

fn in_file(node: &Node, file: &str) -> bool {
    node.file_path
        .as_deref()
        .is_some_and(|path| path.ends_with(file))
}

fn named<'a>(nodes: &'a [Node], file: &str, kind: NodeType, name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| in_file(node, file) && node.node_type == kind && node.name.as_str() == name)
        .collect();
    assert_eq!(found.len(), 1, "unique {file}:{name}: {nodes:#?}");
    found[0]
}

/// Anonymous declarations are selected by their source body, never display name.
fn containing<'a>(nodes: &'a [Node], file: &str, source: &str, marker: &str) -> &'a Node {
    assert_eq!(source.matches(marker).count(), 1);
    let start = source.find(marker).unwrap() as u32;
    let end = start + marker.len() as u32;
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            in_file(node, file)
                && node.node_type == NodeType::Function
                && node.start_byte.is_some_and(|value| value <= start)
                && node.end_byte.is_some_and(|value| end <= value)
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "unique source declaration {file}:{marker}: {nodes:#?}"
    );
    found[0]
}

fn calls(built: &AcceptanceGraph, caller: &Node, expected: &[&Node]) {
    let actual: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let wanted: BTreeSet<_> = expected.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, wanted,
        "exact Calls from {caller:#?}: {:#?}",
        built.edges
    );
}

fn binding<'a>(built: &'a AcceptanceGraph, file: &str, source: &str, marker: &str) -> &'a Node {
    let marker = marker
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim();
    let clause = source.split(';').next().unwrap();
    assert_eq!(clause.matches(marker).count(), 1);
    let start = clause.find(marker).unwrap() as u32;
    let end = start + marker.len() as u32;
    let found: Vec<_> = built
        .nodes
        .iter()
        .filter(|node| {
            in_file(node, file)
                && node.node_type == NodeType::Import
                && node.start_byte.is_some_and(|value| value <= start)
                && node.end_byte.is_some_and(|value| end <= value)
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .and_then(|(a, b)| source.get(a as usize..b as usize))
                    .is_some_and(|text| !text.trim_start().starts_with("import "))
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "source binding {file}:{marker}: {:#?}",
        built.nodes
    );
    found[0]
}

fn site_uses(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    text: &str,
    caller: &Node,
    import: &Node,
) {
    assert_eq!(source.matches(text).count(), 1);
    let start = source.find(text).unwrap();
    let facts = call_facts_for_span(built, file, start, start + text.len());
    assert_eq!(
        facts.len(),
        1,
        "one original call fact at {text}: {facts:#?}"
    );
    assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
    assert!(
        !facts[0].indirect_call,
        "default import remains a named binding"
    );
    let (_, edges) = graph_from_call_spans(built, file, &[(start, start + text.len())]);
    let imports: BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Import)
        .map(|n| n.id)
        .collect();
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| {
            edge.from == caller.id && edge.edge_type == EdgeType::Uses && imports.contains(&edge.to)
        })
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        BTreeSet::from([import.id]),
        "exact call-site import usage"
    );
    assert!(
        !edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls && imports.contains(&edge.to)),
        "Import nodes are not executable targets"
    );
}

fn direct_default(ext: &str, exported: &str, body: &str, import_clause: &str) {
    let target_file = format!("defaults/target.{ext}");
    let client_file = format!("defaults/client.{ext}");
    let decoy_file = format!("defaults/decoy.{ext}");
    let client = format!(
        "import {import_clause} from './target.{ext}'; export function run() {{ return selected(); }}"
    );
    let built = graph_with_facts(&[
        (&target_file, exported),
        (&client_file, &client),
        (
            &decoy_file,
            "export function selected() { return 99; } export function original() { return 100; }",
        ),
    ]);
    let target = containing(&built.nodes, &target_file, exported, body);
    let caller = named(&built.nodes, &client_file, NodeType::Function, "run");
    calls(&built, caller, &[target]);
    calls(&built, target, &[]);
    let import = binding(&built, &client_file, &client, import_clause);
    site_uses(&built, &client_file, &client, "selected()", caller, import);
}

fn mixed_imports(ext: &str) {
    let target_file = format!("mixed/target.{ext}");
    let client_file = format!("mixed/client.{ext}");
    let target =
        "export default function original() { return 7; } export function named() { return 8; }";
    let client = format!(
        "import selected, {{named as other}} from './target.{ext}'; export function run() {{ selected(); other(); }}"
    );
    let decoy_file = format!("mixed/decoy.{ext}");
    let built = graph_with_facts(&[
        (&target_file, target),
        (&client_file, &client),
        (
            &decoy_file,
            "export function selected() {} export function other() {} export function original() {} export function named() {}",
        ),
    ]);
    let caller = named(&built.nodes, &client_file, NodeType::Function, "run");
    calls(
        &built,
        caller,
        &[
            named(&built.nodes, &target_file, NodeType::Function, "original"),
            named(&built.nodes, &target_file, NodeType::Function, "named"),
        ],
    );
    site_uses(
        &built,
        &client_file,
        &client,
        "selected()",
        caller,
        binding(&built, &client_file, &client, "selected"),
    );
    site_uses(
        &built,
        &client_file,
        &client,
        "other()",
        caller,
        binding(&built, &client_file, &client, "named as other"),
    );
}

fn barrel(ext: &str, target: &str, reexport: &str, client_clause: &str) {
    let target_file = format!("barrel/target.{ext}");
    let barrel_file = format!("barrel/index.{ext}");
    let client_file = format!("barrel/client.{ext}");
    let decoy_file = format!("barrel/decoy.{ext}");
    let reexport = reexport.replace("TARGET", &format!("./target.{ext}"));
    let client = format!(
        "import {client_clause} from './index.{ext}'; export function run() {{ return selected(); }}"
    );
    let built = graph_with_facts(&[
        (&target_file, target),
        (&barrel_file, &reexport),
        (&client_file, &client),
        (
            &decoy_file,
            "export function original() {} export function selected() {}",
        ),
    ]);
    let original = named(&built.nodes, &target_file, NodeType::Function, "original");
    let caller = named(&built.nodes, &client_file, NodeType::Function, "run");
    calls(&built, caller, &[original]);
    site_uses(
        &built,
        &client_file,
        &client,
        "selected()",
        caller,
        binding(&built, &client_file, &client, client_clause),
    );
}

fn unresolved(ext: &str, star: bool) {
    let client_file = format!("unresolved/client.{ext}");
    let barrel_file = format!("unresolved/index.{ext}");
    let decoy_file = format!("unresolved/decoy.{ext}");
    let target_file = format!("unresolved/target.{ext}");
    let module = if star {
        format!("./index.{ext}")
    } else {
        "absent-package".to_owned()
    };
    let client =
        format!("import selected from '{module}'; export function run() {{ selected(); }}");
    let index = format!("export * from './target.{ext}';");
    let built = graph_with_facts(&[
        (&client_file, &client),
        (&barrel_file, &index),
        (&target_file, "export default function original() {}"),
        (
            &decoy_file,
            "export function selected() {} export function original() {}",
        ),
    ]);
    let caller = named(&built.nodes, &client_file, NodeType::Function, "run");
    calls(&built, caller, &[]);
    site_uses(
        &built,
        &client_file,
        &client,
        "selected()",
        caller,
        binding(&built, &client_file, &client, "selected"),
    );
}

fn present_without_default(ext: &str) {
    let target_file = format!("named_only/target.{ext}");
    let client_file = format!("named_only/client.{ext}");
    let decoy_file = format!("named_only/decoy.{ext}");
    let client = format!("import selected from './target.{ext}'; function run() {{ selected(); }}");
    let built = graph_with_facts(&[
        (&target_file, "export function original() {}"),
        (&client_file, &client),
        (&decoy_file, "export default function selected() {}"),
    ]);
    let caller = named(&built.nodes, &client_file, NodeType::Function, "run");
    calls(&built, caller, &[]);
    site_uses(
        &built,
        &client_file,
        &client,
        "selected()",
        caller,
        binding(&built, &client_file, &client, "selected"),
    );
}

fn shadowing(ext: &str) {
    let target_file = format!("shadow/target.{ext}");
    let client_file = format!("shadow/client.{ext}");
    let client = format!(
        "import selected from './target.{ext}'; function shadowed(selected) {{ selected(1); }} function restored() {{ selected(2); }}"
    );
    let built = graph_with_facts(&[
        (&target_file, "export default function original(value) {}"),
        (&client_file, &client),
    ]);
    let shadowed = named(&built.nodes, &client_file, NodeType::Function, "shadowed");
    let restored = named(&built.nodes, &client_file, NodeType::Function, "restored");
    let import = binding(&built, &client_file, &client, "selected");
    calls(&built, shadowed, &[]);
    let site = client.find("selected(1)").unwrap();
    let facts = call_facts_at(&built, &client_file, site);
    assert_eq!(facts.len(), 1);
    assert!(
        facts[0].indirect_call,
        "parameter callback is not the hidden default import"
    );
    assert!(!built.edges.iter().any(|edge| edge.from == shadowed.id
        && edge.to == import.id
        && matches!(edge.edge_type, EdgeType::Calls | EdgeType::Uses)));
    calls(
        &built,
        restored,
        &[named(
            &built.nodes,
            &target_file,
            NodeType::Function,
            "original",
        )],
    );
    site_uses(
        &built,
        &client_file,
        &client,
        "selected(2)",
        restored,
        import,
    );
}

fn default_class(ext: &str) {
    let target_file = format!("classes/target.{ext}");
    let client_file = format!("classes/client.{ext}");
    let decoy_file = format!("classes/decoy.{ext}");
    let client = format!(
        "import Selected from './target.{ext}'; function run() {{ return new Selected(); }}"
    );
    let built = graph_with_facts(&[
        (
            &target_file,
            "export default class Original { finish() {} }",
        ),
        (&client_file, &client),
        (
            &decoy_file,
            "export class Selected {} export class Original {}",
        ),
    ]);
    let class = named(&built.nodes, &target_file, NodeType::Class, "Original");
    let caller = named(&built.nodes, &client_file, NodeType::Function, "run");
    let import = binding(&built, &client_file, &client, "Selected");
    let targets: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| edge.from == import.id && edge.edge_type == EdgeType::Uses)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        targets,
        BTreeSet::from([class.id]),
        "source import binds actual default class, not aliases/decoys"
    );
    let instantiated: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| edge.from == caller.id && edge.edge_type == EdgeType::Instantiates)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        instantiated,
        BTreeSet::from([class.id]),
        "construction selects exactly the actual default class, excluding both name/alias decoys"
    );
    let extraction = built
        .extractions
        .iter()
        .find(|item| item.path.ends_with(&client_file))
        .unwrap();
    let native: Vec<_> = extraction
        .relations
        .iter()
        .filter(|relation| relation.relation_type == rgctl_plugin_api::RelationType::Instantiates)
        .collect();
    assert_eq!(native.len(), 1, "retain actual constructor source fact");
    assert_eq!(native[0].from, caller.qualified_name.as_deref().unwrap());
    assert!(
        !built
            .edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls
                && edge.from == caller.id
                && edge.to == import.id)
    );
    let finish = named(&built.nodes, &target_file, NodeType::Function, "finish");
    assert!(
        !built
            .edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls
                && edge.from == caller.id
                && edge.to == finish.id),
        "construction does not invoke arbitrary methods"
    );
}

macro_rules! defaults {
    ($module:ident, $ext:literal) => {
        mod $module {
            use super::*;
            #[test]
            fn named_function() {
                direct_default(
                    $ext,
                    "export default function original() { return 7; }",
                    "return 7",
                    "selected",
                );
            }
            #[test]
            fn anonymous_function() {
                direct_default(
                    $ext,
                    "export default function () { return 7; }",
                    "return 7",
                    "selected",
                );
            }
            #[test]
            fn arrow_function() {
                direct_default($ext, "export default () => 7;", "=> 7", "selected");
            }
            #[test]
            fn identifier_export() {
                direct_default(
                    $ext,
                    "function original() { return 7; } export default original;",
                    "return 7",
                    "selected",
                );
            }
            #[test]
            fn local_named_export_as_default() {
                direct_default(
                    $ext,
                    "function original() { return 7; } export {original as default};",
                    "return 7",
                    "selected",
                );
            }
            #[test]
            fn present_module_without_default_does_not_capture_named_export() {
                present_without_default($ext);
            }
            #[test]
            fn named_default_specifier() {
                direct_default(
                    $ext,
                    "export default function original() { return 7; }",
                    "return 7",
                    "{default as selected}",
                );
            }
            #[test]
            fn mixed_named_and_default() {
                mixed_imports($ext);
            }
            #[test]
            fn named_to_default_barrel() {
                barrel(
                    $ext,
                    "export function original() {}",
                    "export {original as default} from 'TARGET';",
                    "selected",
                );
            }
            #[test]
            fn default_to_named_barrel() {
                barrel(
                    $ext,
                    "export default function original() {}",
                    "export {default as alias} from 'TARGET';",
                    "{alias as selected}",
                );
            }
            #[test]
            fn default_to_default_barrel() {
                barrel(
                    $ext,
                    "export default function original() {}",
                    "export {default} from 'TARGET';",
                    "selected",
                );
            }
            #[test]
            fn missing_default_never_captures_decoys() {
                unresolved($ext, false);
            }
            #[test]
            fn star_export_does_not_forward_default() {
                unresolved($ext, true);
            }
            #[test]
            fn parameter_shadowing_and_restoration() {
                shadowing($ext);
            }
            #[test]
            fn named_class_default_identity() {
                default_class($ext);
            }
        }
    };
}
defaults!(javascript, "js");
defaults!(typescript, "ts");

#[test]
fn typescript_type_only_default_import_is_not_executed() {
    let source =
        "import type Selected from './target.ts'; function run(value: Selected) { return value; }";
    let built = graph_with_facts(&[
        ("type_only/client.ts", source),
        (
            "type_only/target.ts",
            "export default class Original { finish() {} }",
        ),
        ("type_only/decoy.ts", "export function Selected() {}"),
    ]);
    let caller = named(
        &built.nodes,
        "type_only/client.ts",
        NodeType::Function,
        "run",
    );
    calls(&built, caller, &[]);
    let native = built
        .extractions
        .iter()
        .find(|extraction| extraction.path.ends_with("type_only/client.ts"))
        .unwrap();
    let imported = binding(&built, "type_only/client.ts", source, "Selected");
    let class = named(
        &built.nodes,
        "type_only/target.ts",
        NodeType::Class,
        "Original",
    );
    let facts: Vec<_> = native
        .symbols
        .iter()
        .filter(|symbol| {
            symbol
                .import_binding
                .as_ref()
                .is_some_and(|binding| binding.local.as_ref() == "Selected")
        })
        .collect();
    assert_eq!(facts.len(), 1, "one actual type-only import fact");
    let fact = facts[0].import_binding.as_ref().unwrap();
    assert!(
        fact.type_only,
        "type-only source role must survive native extraction"
    );
    assert_eq!(
        facts[0].start_byte, imported.start_byte,
        "native and graph import are the same source binding"
    );
    let targets: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| edge.from == imported.id && edge.edge_type == EdgeType::Uses)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        targets,
        BTreeSet::from([class.id]),
        "type-only default binding retains the actual class identity"
    );
    assert!(
        !native
            .relations
            .iter()
            .any(|relation| relation.relation_type == rgctl_plugin_api::RelationType::Calls),
        "type syntax must not manufacture executable native calls"
    );
    assert!(
        !built
            .edges
            .iter()
            .any(|edge| edge.from == caller.id && edge.edge_type == EdgeType::Instantiates),
        "type annotation does not instantiate the default class"
    );
}
