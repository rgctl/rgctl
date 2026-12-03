//! Supplemental default-import boundaries, added before fixing the exposed paths.
use rgctl_extraction::{Extractor, GraphBuilder};
use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
use std::{collections::BTreeSet, path::Path, sync::Arc};

struct Built {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
}
fn graph(files: &[(&str, &str)]) -> Built {
    let registry = Arc::new(rgctl_languages::default_registry());
    let extractor = Extractor::new(Arc::clone(&registry)).with_repo_root("/repo");
    let facts: Vec<_> = files
        .iter()
        .map(|(file, source)| {
            let path = Path::new("/repo").join(file);
            let plugin = registry.get_plugin_for_file(&path).expect("fixture plugin");
            let tree = rgctl_plugin_helpers::parse_source(
                source.as_bytes(),
                &path,
                plugin.grammar().unwrap(),
            )
            .unwrap();
            assert!(
                !tree.root_node().has_error(),
                "valid pinned grammar {file}: {}",
                tree.root_node().to_sexp()
            );
            extractor
                .extract_file_with_source(&path, source.as_bytes().to_vec())
                .unwrap()
        })
        .collect();
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    extractor.populate_graph(&facts, &mut builder).unwrap();
    let (nodes, edges) = builder.into_graph();
    Built { nodes, edges }
}
fn at<'a>(built: &'a Built, file: &str, kind: NodeType, name: Option<&str>) -> &'a Node {
    let matches: Vec<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == kind
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path == format!("/repo/{file}"))
                && name.is_none_or(|name| node.name.as_str() == name)
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "unique {file}:{name:?}: {:#?}",
        built.nodes
    );
    matches[0]
}
fn exact(built: &Built, from: &Node, edge_type: EdgeType, expected: &[&Node]) {
    let actual: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| edge.from == from.id && edge.edge_type == edge_type)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(|node| node.id).collect::<BTreeSet<_>>(),
        "exact {edge_type:?} from {from:#?}: {:#?}",
        built.edges
    );
}
fn shadowed_constructor(ext: &str) {
    let target = format!("shadow/target.{ext}");
    let client = format!("shadow/client.{ext}");
    let decoy = format!("shadow/decoy.{ext}");
    let source = format!(
        "import Selected from './target.{ext}'; function shadowed(Selected) {{ return new Selected(); }} function real() {{ return new Selected(); }}"
    );
    let built = graph(&[
        (&target, "export default class Original {}"),
        (&client, &source),
        (&decoy, "export class Selected {}"),
    ]);
    let class = at(&built, &target, NodeType::Class, Some("Original"));
    let shadowed = at(&built, &client, NodeType::Function, Some("shadowed"));
    let real = at(&built, &client, NodeType::Function, Some("real"));
    // Positive control ensures suppressing all imported constructors cannot pass.
    exact(&built, real, EdgeType::Instantiates, &[class]);
    exact(&built, shadowed, EdgeType::Instantiates, &[]);

}
fn imported_identifier(ext: &str) {
    for local_export in ["export default original;", "export {original as default};"] {
        let provider = format!("alias/provider.{ext}");
        let target = format!("alias/target.{ext}");
        let client = format!("alias/client.{ext}");
        let decoy = format!("alias/decoy.{ext}");
        let exporting =
            format!("import {{finish as original}} from './provider.{ext}'; {local_export}");
        let source = format!(
            "import selected from './target.{ext}'; export function run() {{ selected(); }}"
        );
        let built = graph(&[
            (&provider, "export function finish() {}"),
            (&target, &exporting),
            (&client, &source),
            (
                &decoy,
                "export function original() {} export function selected() {} export function finish() {}",
            ),
        ]);
        let run = at(&built, &client, NodeType::Function, Some("run"));
        let finish = at(&built, &provider, NodeType::Function, Some("finish"));
        exact(&built, run, EdgeType::Calls, &[finish]);
        exact(&built, finish, EdgeType::Calls, &[]);
    }
}
fn anonymous_class(ext: &str) {
    let target = format!("anonymous/target.{ext}");
    let client = format!("anonymous/client.{ext}");
    let decoy = format!("anonymous/decoy.{ext}");
    let declaration = "export default class { finish() {} }";
    let source = format!(
        "import Selected from './target.{ext}'; export function run() {{ return new Selected(); }}"
    );
    let built = graph(&[
        (&target, declaration),
        (&client, &source),
        (&decoy, "export class Selected {}"),
    ]);
    let class = at(&built, &target, NodeType::Class, None);
    assert_eq!(
        class.start_byte,
        Some(declaration.find("class").unwrap() as u32)
    );
    assert_eq!(class.end_byte, Some(declaration.len() as u32));
    let imports: Vec<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Import
                && node.file_path.as_deref() == Some(format!("/repo/{client}").as_str())
                && node.start_byte == Some(source.find("Selected").unwrap() as u32)
        })
        .collect();
    assert_eq!(
        imports.len(),
        1,
        "exact source-written default import identifier"
    );
    exact(&built, imports[0], EdgeType::Uses, &[class]);
    let run = at(&built, &client, NodeType::Function, Some("run"));
    exact(&built, run, EdgeType::Instantiates, &[class]);
    let finish = at(&built, &target, NodeType::Function, Some("finish"));
    assert!(
        !built.edges.iter().any(|edge| edge.from == run.id
            && edge.to == finish.id
            && edge.edge_type == EdgeType::Calls),
        "construction does not invoke arbitrary methods"
    );
}
fn grouped_arrow(ext: &str) {
    let target = format!("grouped/target.{ext}");
    let client = format!("grouped/client.{ext}");
    let decoy = format!("grouped/decoy.{ext}");
    let source = format!(
        "import selected from './target.{ext}'; export function run() {{ return selected(); }}"
    );
    let mut identities = Vec::new();
    for declaration in [
        "export default (() => 7);",
        "\n// layout only\n\nexport default (() => 7);",
    ] {
        let built = graph(&[
            (&target, declaration),
            (&client, &source),
            (&decoy, "export function selected() {}"),
        ]);
        let arrow = at(&built, &target, NodeType::Function, None);
        let start = declaration.find("() => 7").unwrap() as u32;
        assert_eq!(arrow.start_byte, Some(start));
        assert_eq!(arrow.end_byte, Some(start + "() => 7".len() as u32));
        exact(
            &built,
            at(&built, &client, NodeType::Function, Some("run")),
            EdgeType::Calls,
            &[arrow],
        );
        identities.push((arrow.id, arrow.qualified_name.clone()));
    }
    assert_eq!(
        identities[0], identities[1],
        "grouping and source-line shifts preserve declaration identity"
    );
}
macro_rules! language {
    ($module:ident, $ext:literal) => {
        mod $module {
            #[test]
            fn shadowed_constructor() {
                super::shadowed_constructor($ext);
            }
            #[test]
            fn imported_identifier() {
                super::imported_identifier($ext);
            }
            #[test]
            fn anonymous_class() {
                super::anonymous_class($ext);
            }
            #[test]
            fn grouped_arrow() {
                super::grouped_arrow($ext);
            }
        }
    };
}
language!(javascript, "js");
language!(typescript, "ts");
