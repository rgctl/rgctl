//! Audited SQL depth/AST corpus, plugin symbol tests, schema-qualified callable
//! identity, correctness-matrix exact call chains, and writeback/stable-key tests.
//! Existing coverage exercises many DDL kinds but mostly checks symbol presence.
//! PostgreSQL LANGUAGE sql fixtures below pin schema/overload dispatch, relation
//! versus function namespaces, CTE shadowing, identifier folding, column ownership,
//! literal isolation and integer type aliases. Bodies use the grammar's parsed
//! dollar-quoted SQL statements, not opaque external/procedural language strings.
//! No search_path, extension loading, dynamic SQL, or runtime catalog is assumed.
use super::*;
use std::collections::BTreeSet;

fn declaration<'a>(nodes: &'a [Node], source: &str, kind: NodeType, prefix: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == kind
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.trim_start().starts_with(prefix))
                    })
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected one {kind:?} declaration {prefix:?}: {nodes:#?}"
    );
    found[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &Node, expected: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = expected.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "wrong SQL callees for {caller:?}; nodes={nodes:#?}; edges={edges:#?}"
    );
}

#[test]
fn schema_qualified_function_calls_select_the_declared_schema_without_fanout() {
    let source = r#"
CREATE SCHEMA blue;
CREATE SCHEMA red;
CREATE FUNCTION blue.finish() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 1; $$;
CREATE FUNCTION red.finish() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 2; $$;
CREATE FUNCTION run_blue() RETURNS INTEGER LANGUAGE sql AS $$ SELECT blue.finish(); $$;
CREATE FUNCTION run_red() RETURNS INTEGER LANGUAGE sql AS $$ SELECT red.finish(); $$;
"#;
    let (nodes, edges) = graph(&[("schemas.sql", source)]);
    let blue = declaration(
        &nodes,
        source,
        NodeType::Function,
        "CREATE FUNCTION blue.finish",
    );
    let red = declaration(
        &nodes,
        source,
        NodeType::Function,
        "CREATE FUNCTION red.finish",
    );
    assert_ne!(
        blue.id, red.id,
        "same-named functions in separate schemas collapsed"
    );
    for (caller, target) in [
        ("CREATE FUNCTION run_blue", blue),
        ("CREATE FUNCTION run_red", red),
    ] {
        exact_calls(
            &nodes,
            &edges,
            declaration(&nodes, source, NodeType::Function, caller),
            &[target],
        );
    }
}

#[test]
fn explicit_argument_casts_select_one_overloaded_function_declaration() {
    let source = r#"
CREATE FUNCTION pick(value INTEGER) RETURNS INTEGER LANGUAGE sql AS $$ SELECT value; $$;
CREATE FUNCTION pick(value TEXT) RETURNS TEXT LANGUAGE sql AS $$ SELECT value; $$;
CREATE FUNCTION run_integer() RETURNS INTEGER LANGUAGE sql AS $$ SELECT pick(1::INTEGER); $$;
CREATE FUNCTION run_text() RETURNS TEXT LANGUAGE sql AS $$ SELECT pick('x'::TEXT); $$;
"#;
    let built = graph_with_facts(&[("overloads.sql", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let integer = declaration(
        nodes,
        source,
        NodeType::Function,
        "CREATE FUNCTION pick(value INTEGER)",
    );
    let text = declaration(
        nodes,
        source,
        NodeType::Function,
        "CREATE FUNCTION pick(value TEXT)",
    );
    assert_ne!(
        integer.id, text.id,
        "SQL parameter types are part of overload identity"
    );
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "pick")
            .count(),
        2
    );
    signature_site(
        &built,
        "overloads.sql",
        source,
        ("pick(1::INTEGER)", "pick(1::INTEGER)"),
        (
            declaration(
                nodes,
                source,
                NodeType::Function,
                "CREATE FUNCTION run_integer",
            ),
            &[integer],
        ),
    );
    signature_site(
        &built,
        "overloads.sql",
        source,
        ("pick('x'::TEXT)", "pick('x'::TEXT)"),
        (
            declaration(
                nodes,
                source,
                NodeType::Function,
                "CREATE FUNCTION run_text",
            ),
            &[text],
        ),
    );
    for (caller, target) in [
        ("CREATE FUNCTION run_integer", integer),
        ("CREATE FUNCTION run_text", text),
    ] {
        exact_calls(
            nodes,
            edges,
            declaration(nodes, source, NodeType::Function, caller),
            &[target],
        );
    }
}

#[test]
fn cte_relation_shadows_table_name_without_calling_a_same_named_function() {
    let source = r#"
CREATE TABLE data (id INTEGER);
CREATE FUNCTION data() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 9; $$;
CREATE FUNCTION helper() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 1; $$;
CREATE FUNCTION report() RETURNS INTEGER LANGUAGE sql AS $$
    WITH data AS (SELECT helper() AS id) SELECT id FROM data;
$$;
"#;
    let (nodes, edges) = graph(&[("cte.sql", source)]);
    let table = declaration(&nodes, source, NodeType::Table, "CREATE TABLE data");
    let function = declaration(&nodes, source, NodeType::Function, "CREATE FUNCTION data");
    assert_ne!(
        table.id, function.id,
        "SQL relation and function namespaces collapsed"
    );
    exact_calls(
        &nodes,
        &edges,
        declaration(&nodes, source, NodeType::Function, "CREATE FUNCTION report"),
        &[declaration(
            &nodes,
            source,
            NodeType::Function,
            "CREATE FUNCTION helper",
        )],
    );
}

#[test]
fn from_relation_names_are_not_function_invocations_even_when_names_collide() {
    let source = r#"
CREATE TABLE inventory (id INTEGER);
CREATE FUNCTION inventory() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 7; $$;
CREATE FUNCTION read_table() RETURNS INTEGER LANGUAGE sql AS $$ SELECT id FROM inventory; $$;
CREATE FUNCTION invoke_function() RETURNS INTEGER LANGUAGE sql AS $$ SELECT inventory(); $$;
"#;
    let (nodes, edges) = graph(&[("namespaces.sql", source)]);
    declaration(&nodes, source, NodeType::Table, "CREATE TABLE inventory");
    let inventory = declaration(
        &nodes,
        source,
        NodeType::Function,
        "CREATE FUNCTION inventory",
    );
    exact_calls(
        &nodes,
        &edges,
        declaration(
            &nodes,
            source,
            NodeType::Function,
            "CREATE FUNCTION read_table",
        ),
        &[],
    );
    exact_calls(
        &nodes,
        &edges,
        declaration(
            &nodes,
            source,
            NodeType::Function,
            "CREATE FUNCTION invoke_function",
        ),
        &[inventory],
    );
}

#[test]
fn quoted_identifiers_preserve_case_while_unquoted_calls_fold_to_lowercase() {
    let source = r#"
CREATE FUNCTION "Mixed"() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 1; $$;
CREATE FUNCTION mixed() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 2; $$;
CREATE FUNCTION quoted_call() RETURNS INTEGER LANGUAGE sql AS $$ SELECT "Mixed"(); $$;
CREATE FUNCTION folded_call() RETURNS INTEGER LANGUAGE sql AS $$ SELECT MIXED(); $$;
"#;
    let (nodes, edges) = graph(&[("quoted.sql", source)]);
    let quoted = declaration(
        &nodes,
        source,
        NodeType::Function,
        "CREATE FUNCTION \"Mixed\"",
    );
    let folded = declaration(&nodes, source, NodeType::Function, "CREATE FUNCTION mixed");
    assert_ne!(
        quoted.id, folded.id,
        "quoted case-sensitive function collapsed into unquoted name"
    );
    exact_calls(
        &nodes,
        &edges,
        declaration(
            &nodes,
            source,
            NodeType::Function,
            "CREATE FUNCTION quoted_call",
        ),
        &[quoted],
    );
    exact_calls(
        &nodes,
        &edges,
        declaration(
            &nodes,
            source,
            NodeType::Function,
            "CREATE FUNCTION folded_call",
        ),
        &[folded],
    );
}

#[test]
fn schema_tables_keep_distinct_column_identity_and_exact_contains_ownership() {
    let source = r#"
CREATE SCHEMA alpha;
CREATE SCHEMA beta;
CREATE TABLE alpha.users (id INTEGER, label TEXT);
CREATE TABLE beta.users (id INTEGER, label TEXT);
"#;
    let (nodes, edges) = graph(&[("columns.sql", source)]);
    let alpha = declaration(&nodes, source, NodeType::Table, "CREATE TABLE alpha.users");
    let beta = declaration(&nodes, source, NodeType::Table, "CREATE TABLE beta.users");
    assert_ne!(alpha.id, beta.id);
    let columns: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Variable && matches!(node.name.as_str(), "id" | "label")
        })
        .collect();
    assert_eq!(
        columns.len(),
        4,
        "same-named columns in different tables collapsed: {nodes:#?}"
    );
    assert_eq!(
        columns
            .iter()
            .map(|node| node.id)
            .collect::<BTreeSet<_>>()
            .len(),
        4
    );
    for table in [alpha, beta] {
        let start = table.start_byte.expect("table start");
        let end = table.end_byte.expect("table end");
        let owned: BTreeSet<_> = columns
            .iter()
            .filter(|column| {
                column
                    .start_byte
                    .zip(column.end_byte)
                    .is_some_and(|(s, e)| start <= s && e <= end)
            })
            .map(|column| column.id)
            .collect();
        assert_eq!(owned.len(), 2, "table must have its two source columns");
        for name in ["id", "label"] {
            let declared: Vec<_> = columns
                .iter()
                .filter(|column| {
                    owned.contains(&column.id)
                        && column
                            .start_byte
                            .zip(column.end_byte)
                            .is_some_and(|(s, e)| {
                                source[s as usize..e as usize]
                                    .trim_start()
                                    .starts_with(name)
                            })
                })
                .collect();
            assert_eq!(declared.len(), 1, "missing source column {name}");
            assert_eq!(
                declared[0].name.as_str(),
                name,
                "column semantic name disagrees with its declaration"
            );
        }
        let actual: BTreeSet<_> = edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Contains && edge.from == table.id)
            .map(|edge| edge.to)
            .collect();
        assert_eq!(actual, owned, "column ownership crossed SQL schemas");
        for column in &owned {
            let source_owners: BTreeSet<_> = edges
                .iter()
                .filter(|edge| {
                    edge.edge_type == EdgeType::Contains
                        && edge.to == *column
                        && nodes.iter().any(|node| {
                            node.id == edge.from
                                && node.node_type != NodeType::File
                                && node.start_byte.is_some()
                        })
                })
                .map(|edge| edge.from)
                .collect();
            assert_eq!(
                source_owners,
                BTreeSet::from([table.id]),
                "column has an extra or incorrect source owner"
            );
        }
    }
}

#[test]
fn sql_literals_and_comments_do_not_create_calls_or_declarations() {
    let source = r#"
CREATE FUNCTION phantom() RETURNS TEXT LANGUAGE sql AS $$ SELECT 'unused'; $$;
CREATE FUNCTION live() RETURNS TEXT LANGUAGE sql AS $$ SELECT 'ok'; $$;
CREATE FUNCTION documentation() RETURNS TEXT LANGUAGE sql AS $$
    SELECT 'phantom(); CREATE FUNCTION fabricated() RETURNS INTEGER;';
$$;
-- phantom(); CREATE FUNCTION invented() RETURNS INTEGER;
/* phantom(); */
CREATE FUNCTION actual() RETURNS TEXT LANGUAGE sql AS $$ SELECT live(); $$;
"#;
    let (nodes, edges) = graph(&[("literals.sql", source)]);
    exact_calls(
        &nodes,
        &edges,
        declaration(
            &nodes,
            source,
            NodeType::Function,
            "CREATE FUNCTION documentation",
        ),
        &[],
    );
    exact_calls(
        &nodes,
        &edges,
        declaration(&nodes, source, NodeType::Function, "CREATE FUNCTION actual"),
        &[declaration(
            &nodes,
            source,
            NodeType::Function,
            "CREATE FUNCTION live",
        )],
    );
    assert!(
        !nodes
            .iter()
            .any(|node| matches!(node.name.as_str(), "fabricated" | "invented")),
        "quoted or commented SQL manufactured a declaration"
    );
}

#[test]
fn integer_type_alias_spelling_does_not_change_callable_identity() {
    let short =
        "CREATE FUNCTION normalize(value INT) RETURNS INTEGER LANGUAGE sql AS $$ SELECT value; $$;";
    let canonical = "CREATE FUNCTION normalize(value INTEGER) RETURNS INTEGER LANGUAGE sql AS $$ SELECT value; $$;";
    let short_nodes = graph(&[("aliases.sql", short)]).0;
    let canonical_nodes = graph(&[("aliases.sql", canonical)]).0;
    let before = declaration(
        &short_nodes,
        short,
        NodeType::Function,
        "CREATE FUNCTION normalize",
    );
    let after = declaration(
        &canonical_nodes,
        canonical,
        NodeType::Function,
        "CREATE FUNCTION normalize",
    );
    assert_eq!(
        before.id, after.id,
        "INT and INTEGER denote the same PostgreSQL argument type"
    );
    assert_eq!(before.qualified_name, after.qualified_name);
    assert_eq!(
        before.identity_discriminator(),
        after.identity_discriminator()
    );
}

#[test]
fn schema_table_and_column_ids_survive_unrelated_table_insertion_and_reordering() {
    let original = "CREATE TABLE alpha.users (id INTEGER, label TEXT);\nCREATE TABLE beta.users (id INTEGER, label TEXT);\n";
    let edited = "-- unrelated table and body edit\nCREATE TABLE spare.extra (value INTEGER);\nCREATE TABLE beta.users (id BIGINT, label TEXT);\nCREATE TABLE alpha.users (id INTEGER, label TEXT);\n";
    let (before, before_edges) = graph(&[("stable.sql", original)]);
    let (after, after_edges) = graph(&[("stable.sql", edited)]);
    for schema in ["alpha", "beta"] {
        let prefix = format!("CREATE TABLE {schema}.users");
        let left = declaration(&before, original, NodeType::Table, &prefix);
        let right = declaration(&after, edited, NodeType::Table, &prefix);
        assert_eq!(
            left.id, right.id,
            "table identity depends on source ordinal"
        );
        for name in ["id", "label"] {
            let select = |nodes: &[Node], edges: &[Edge], owner: &Node| {
                let matches: Vec<_> = nodes
                    .iter()
                    .filter(|node| {
                        node.node_type == NodeType::Variable
                            && node.name.as_str() == name
                            && edges.iter().any(|edge| {
                                edge.edge_type == EdgeType::Contains
                                    && edge.from == owner.id
                                    && edge.to == node.id
                            })
                    })
                    .collect();
                assert_eq!(matches.len(), 1);
                matches[0].id
            };
            assert_eq!(
                select(&before, &before_edges, left),
                select(&after, &after_edges, right),
                "column identity depends on source ordinal"
            );
        }
    }
}

// Source spans select declarations independently of display signature spelling.
fn signature_source<'a>(nodes: &'a [Node], file: &str, source: &str, prefix: &str) -> &'a Node {
    assert_eq!(
        source.matches(prefix).count(),
        1,
        "unique declaration marker"
    );
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .and_then(|(start, end)| source.get(start as usize..end as usize))
                    .is_some_and(|body| body.trim_start().starts_with(prefix))
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected source declaration {prefix}: {nodes:#?}"
    );
    matches[0]
}

fn signature_site(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    (marker, invocation): (&str, &str),
    (caller, expected): (&Node, &[&Node]),
) {
    assert_eq!(
        source.matches(marker).count(),
        1,
        "unique invocation marker"
    );
    assert_eq!(
        marker.matches(invocation).count(),
        1,
        "unique invocation in marker"
    );
    let at = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    let facts = call_facts_at(built, file, at);
    assert_eq!(
        facts.len(),
        1,
        "retain one original native call at {marker}: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller
            .qualified_name
            .as_deref()
            .unwrap_or(caller.name.as_str()),
        "native call owner"
    );
    assert!(
        !facts[0].indirect_call,
        "known declaration call became an unknown value"
    );
    let (_, edges) = graph_from_call_sites(built, file, &[at]);
    let actual: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(|target| target.id).collect(),
        "wrong isolated source call at {marker}: {edges:#?}"
    );
}

#[test]
fn cast_types_override_literal_shape_without_escaping_the_explicit_schema() {
    let file = "cast_collisions.sql";
    let source = r#"
CREATE SCHEMA cast_scope;
CREATE SCHEMA cast_decoy;
CREATE FUNCTION cast_scope.pick(value INTEGER) RETURNS INTEGER LANGUAGE sql AS $$ SELECT value; $$;
CREATE FUNCTION cast_scope.pick(value TEXT) RETURNS TEXT LANGUAGE sql AS $$ SELECT value; $$;
CREATE FUNCTION cast_scope.pick(value DATE) RETURNS DATE LANGUAGE sql AS $$ SELECT value; $$;
CREATE FUNCTION cast_decoy.pick(value INTEGER) RETURNS INTEGER LANGUAGE sql AS $$ SELECT value; $$;
CREATE FUNCTION cast_decoy.pick(value TEXT) RETURNS TEXT LANGUAGE sql AS $$ SELECT value; $$;
CREATE FUNCTION cast_decoy.pick(value DATE) RETURNS DATE LANGUAGE sql AS $$ SELECT value; $$;
CREATE FUNCTION standard_cast() RETURNS INTEGER LANGUAGE sql AS $$ SELECT cast_scope.pick(CAST('7' AS INTEGER)); $$;
CREATE FUNCTION postfix_cast() RETURNS TEXT LANGUAGE sql AS $$ SELECT cast_scope.pick(7::TEXT); $$;
CREATE FUNCTION date_cast() RETURNS DATE LANGUAGE sql AS $$ SELECT cast_scope.pick('2020-01-01'::DATE); $$;
CREATE FUNCTION outer_cast() RETURNS TEXT LANGUAGE sql AS $$ SELECT cast_scope.pick(CAST(7 AS INTEGER)::TEXT); $$;
"#;
    let built = graph_with_facts(&[(file, source)]);
    let integer = signature_source(
        &built.nodes,
        file,
        source,
        "CREATE FUNCTION cast_scope.pick(value INTEGER)",
    );
    let text = signature_source(
        &built.nodes,
        file,
        source,
        "CREATE FUNCTION cast_scope.pick(value TEXT)",
    );
    let date = signature_source(
        &built.nodes,
        file,
        source,
        "CREATE FUNCTION cast_scope.pick(value DATE)",
    );
    let decoys: Vec<_> = ["INTEGER", "TEXT", "DATE"]
        .into_iter()
        .map(|ty| {
            signature_source(
                &built.nodes,
                file,
                source,
                &format!("CREATE FUNCTION cast_decoy.pick(value {ty})"),
            )
        })
        .collect();
    let inventory: BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str().rsplit('.').next() == Some("pick")
        })
        .map(|node| node.id)
        .collect();
    let expected: BTreeSet<_> = [integer.id, text.id, date.id]
        .into_iter()
        .chain(decoys.iter().map(|node| node.id))
        .collect();
    assert_eq!(inventory, expected);
    assert_eq!(
        inventory.len(),
        6,
        "each cast-type and schema collision must remain a distinct declaration"
    );
    for (owner, invocation, target) in [
        (
            "CREATE FUNCTION standard_cast",
            "cast_scope.pick(CAST('7' AS INTEGER))",
            integer,
        ),
        (
            "CREATE FUNCTION postfix_cast",
            "cast_scope.pick(7::TEXT)",
            text,
        ),
        (
            "CREATE FUNCTION date_cast",
            "cast_scope.pick('2020-01-01'::DATE)",
            date,
        ),
        (
            "CREATE FUNCTION outer_cast",
            "cast_scope.pick(CAST(7 AS INTEGER)::TEXT)",
            text,
        ),
    ] {
        let caller = declaration(&built.nodes, source, NodeType::Function, owner);
        signature_site(
            &built,
            file,
            source,
            (invocation, invocation),
            (caller, &[target]),
        );
        exact_calls(&built.nodes, &built.edges, caller, &[target]);
    }
}

mod receiver_binding_contract {
    use super::*;

    fn inventory(built: &AcceptanceGraph, expected: &[&Node]) {
        let actual: BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.id)
            .collect();
        assert_eq!(
            actual,
            expected.iter().map(|node| node.id).collect(),
            "retain exactly the source callable declarations, without external stubs"
        );
    }

    fn invocation(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        spelling: &str,
        native_name: &str,
        caller: &Node,
        targets: &[&Node],
    ) {
        assert_eq!(source.matches(spelling).count(), 1);
        let at = source.find(spelling).unwrap()
            + if spelling.starts_with("SELECT ") {
                "SELECT ".len()
            } else {
                0
            };
        let facts = call_facts_at(built, file, at);
        assert_eq!(
            facts.len(),
            1,
            "retain the original SQL invocation evidence"
        );
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        assert_eq!(
            facts[0].to, native_name,
            "retain schema and identifier case"
        );
        let (nodes, edges) = graph_from_call_sites(built, file, &[at]);
        exact_calls(&nodes, &edges, caller, targets);
        exact_calls(&built.nodes, &built.edges, caller, targets);
    }

    #[test]
    fn missing_schema_routine_does_not_bind_one_same_file_other_schema_routine() {
        // external_api.finish is supplied by a dependency outside this graph.
        let file = "missing_schema.sql";
        let source = r#"
CREATE SCHEMA unrelated;
CREATE FUNCTION unrelated.finish() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 1; $$;
CREATE FUNCTION run() RETURNS INTEGER LANGUAGE sql AS $$ SELECT external_api.finish(); $$;
"#;
        let built = graph_with_facts(&[(file, source)]);
        let decoy = signature_source(
            &built.nodes,
            file,
            source,
            "CREATE FUNCTION unrelated.finish",
        );
        let caller = signature_source(&built.nodes, file, source, "CREATE FUNCTION run");
        inventory(&built, &[decoy, caller]);
        invocation(
            &built,
            file,
            source,
            "external_api.finish()",
            "external_api.finish",
            caller,
            &[],
        );
    }

    #[test]
    fn missing_schema_routine_does_not_bind_one_cross_file_sql_routine() {
        let file = "external_caller.sql";
        let source = "CREATE FUNCTION run() RETURNS INTEGER LANGUAGE sql AS $$ SELECT external_api.finish(); $$;";
        let other = "CREATE SCHEMA unrelated; CREATE FUNCTION unrelated.finish() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 1; $$;";
        let built = graph_with_facts(&[(file, source), ("unrelated.sql", other)]);
        let caller = signature_source(&built.nodes, file, source, "CREATE FUNCTION run");
        let decoy = signature_source(
            &built.nodes,
            "unrelated.sql",
            other,
            "CREATE FUNCTION unrelated.finish",
        );
        inventory(&built, &[caller, decoy]);
        invocation(
            &built,
            file,
            source,
            "external_api.finish()",
            "external_api.finish",
            caller,
            &[],
        );
    }

    #[test]
    fn missing_schema_routine_does_not_bind_one_foreign_c_function() {
        let file = "foreign_caller.sql";
        let source = "CREATE FUNCTION run() RETURNS INTEGER LANGUAGE sql AS $$ SELECT external_api.finish(); $$;";
        let built = graph_with_facts(&[
            (file, source),
            ("foreign_decoy.c", "int finish(void) { return 1; }"),
        ]);
        let caller = signature_source(&built.nodes, file, source, "CREATE FUNCTION run");
        let decoys: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Function
                    && node.qualified_name.as_deref() == Some("foreign_decoy::finish")
            })
            .collect();
        assert_eq!(decoys.len(), 1, "retain the real foreign callable");
        inventory(&built, &[caller, decoys[0]]);
        invocation(
            &built,
            file,
            source,
            "external_api.finish()",
            "external_api.finish",
            caller,
            &[],
        );
    }

    #[test]
    fn alias_cte_and_column_qualification_remain_non_call_references() {
        let file = "relation_references.sql";
        let source = r#"
CREATE TABLE ledger (finish INTEGER);
CREATE FUNCTION finish() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 1; $$;
CREATE FUNCTION report() RETURNS INTEGER LANGUAGE sql AS $$
    WITH finish AS (SELECT item.finish FROM ledger AS item)
    SELECT finish.finish FROM finish;
$$;
"#;
        let built = graph_with_facts(&[(file, source)]);
        let decoy = signature_source(&built.nodes, file, source, "CREATE FUNCTION finish");
        let caller = signature_source(&built.nodes, file, source, "CREATE FUNCTION report");
        inventory(&built, &[decoy, caller]);
        declaration(&built.nodes, source, NodeType::Table, "CREATE TABLE ledger");
        declaration(&built.nodes, source, NodeType::Variable, "finish INTEGER");
        for spelling in ["item.finish", "finish.finish", "FROM ledger", "FROM finish"] {
            assert_eq!(source.matches(spelling).count(), 1);
            assert!(
                call_facts_at(&built, file, source.find(spelling).unwrap()).is_empty(),
                "a relation/column reference is not a native invocation: {spelling}"
            );
        }
        assert!(
            built
                .extractions
                .iter()
                .flat_map(|file| &file.relations)
                .all(|fact| fact.relation_type != rgctl_plugin_api::RelationType::Calls),
            "non-call SQL syntax manufactured invocation evidence"
        );
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn explicit_schema_folded_quoted_and_local_calls_keep_exact_targets() {
        let file = "proven_schema.sql";
        let source = r#"
CREATE SCHEMA api;
CREATE SCHEMA unrelated;
CREATE FUNCTION api.finish() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 1; $$;
CREATE FUNCTION unrelated.finish() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 2; $$;
CREATE FUNCTION api."Finish"() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 3; $$;
CREATE FUNCTION local_value() RETURNS INTEGER LANGUAGE sql AS $$ SELECT 4; $$;
CREATE FUNCTION folded() RETURNS INTEGER LANGUAGE sql AS $$ SELECT API.FINISH(); $$;
CREATE FUNCTION quoted() RETURNS INTEGER LANGUAGE sql AS $$ SELECT api."Finish"(); $$;
CREATE FUNCTION local_call() RETURNS INTEGER LANGUAGE sql AS $$ SELECT local_value(); $$;
"#;
        let built = graph_with_facts(&[(file, source)]);
        let prefixes = [
            "CREATE FUNCTION api.finish",
            "CREATE FUNCTION unrelated.finish",
            "CREATE FUNCTION api.\"Finish\"",
            "CREATE FUNCTION local_value",
            "CREATE FUNCTION folded",
            "CREATE FUNCTION quoted",
            "CREATE FUNCTION local_call",
        ];
        let declarations: Vec<_> = prefixes
            .iter()
            .map(|prefix| signature_source(&built.nodes, file, source, prefix))
            .collect();
        inventory(&built, &declarations);
        for (caller, spelling, name, target) in [
            (
                declarations[4],
                "API.FINISH()",
                "api.finish",
                declarations[0],
            ),
            (
                declarations[5],
                "SELECT api.\"Finish\"()",
                "api.\"Finish\"",
                declarations[2],
            ),
            (
                declarations[6],
                "SELECT local_value()",
                "local_value",
                declarations[3],
            ),
        ] {
            invocation(&built, file, source, spelling, name, caller, &[target]);
        }
    }
}
