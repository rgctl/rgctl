//! Audited Bash plugin/depth/AST-dispatch tests, correctness-matrix exact call
//! chains, shared callable/lexical identity, and operand/environment fixtures.
//! Those cover ordinary commands, local variable callbacks, basic CFG and spans.
//! New contracts pin Bash's separate variable/command namespaces, command/builtin
//! bypass, heredoc quoting, process/command substitution, non-command identifiers,
//! nested function ownership, and both declaration syntaxes. Unknown expanded
//! commands and external executable lookup are not guessed. These contracts use
//! native extraction/materialization only; they need no MRO or module-load stage.
use super::*;
use std::collections::BTreeSet;

fn function<'a>(nodes: &'a [Node], name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == name
                && node.start_byte.is_some()
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected unique Bash function {name}: {nodes:#?}"
    );
    found[0]
}

fn exact_local_calls(nodes: &[Node], edges: &[Edge], caller: &str, expected: &[&str]) {
    let source_functions: BTreeSet<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.file_path.is_some()
                && node.start_byte.is_some()
        })
        .map(|node| node.id)
        .collect();
    let caller = function(nodes, caller);
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| {
            edge.edge_type == EdgeType::Calls
                && edge.from == caller.id
                && source_functions.contains(&edge.to)
        })
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = expected
        .iter()
        .map(|name| function(nodes, name).id)
        .collect();
    assert_eq!(
        actual, expected,
        "wrong source-defined Bash calls from {caller:?}; nodes={nodes:#?}; edges={edges:#?}"
    );
}

#[test]
fn loop_variable_binding_does_not_shadow_the_command_namespace() {
    let (nodes, edges) = graph(&[(
        "namespaces.sh",
        r#"helper() { :; }
run() {
    local helper=unused
    for helper in one two; do
        helper
    done
}
"#,
    )]);
    exact_local_calls(&nodes, &edges, "run", &["helper"]);
    exact_local_calls(&nodes, &edges, "helper", &[]);
}

#[test]
fn command_and_builtin_prefixes_bypass_same_named_shell_functions() {
    let (nodes, edges) = graph(&[(
        "bypass.sh",
        r#"helper() { :; }
printf() { :; }
bypass() {
    command helper
    builtin printf '%s' literal
}
direct() {
    helper
    printf '%s' literal
}
"#,
    )]);
    exact_local_calls(&nodes, &edges, "bypass", &[]);
    exact_local_calls(&nodes, &edges, "direct", &["helper", "printf"]);
}

#[test]
fn heredoc_delimiter_quoting_controls_command_substitution_execution() {
    let (nodes, edges) = graph(&[(
        "heredocs.sh",
        r#"live() { :; }
ghost() { :; }
run() {
    cat <<ACTIVE
$(live)
ACTIVE
    cat <<'INERT'
$(ghost)
fabricated() { ghost; }
INERT
}
"#,
    )]);
    exact_local_calls(&nodes, &edges, "run", &["live"]);
    assert!(
        !nodes
            .iter()
            .any(|node| node.node_type == NodeType::Function && node.name == "fabricated"),
        "heredoc text must not declare executable functions"
    );
}

#[test]
fn pipelines_subshells_and_process_substitutions_keep_their_function_owner() {
    let (nodes, edges) = graph(&[(
        "processes.sh",
        r#"producer() { :; }
consumer() { :; }
run() {
    producer | consumer
    consumer < <(producer)
    ( producer )
}
neighbor() { :; }
"#,
    )]);
    exact_local_calls(&nodes, &edges, "run", &["producer", "consumer"]);
    for name in ["producer", "consumer", "neighbor"] {
        exact_local_calls(&nodes, &edges, name, &[]);
    }
}

#[test]
fn double_quoted_substitutions_execute_while_single_quoted_text_is_inert() {
    let (nodes, edges) = graph(&[(
        "quotes.sh",
        r#"live() { :; }
ghost() { :; }
run() {
    local active="$(live)"
    local inert='$(ghost); fabricated() { ghost; }'
    # ghost
    printf '%s %s' "$active" "$inert"
}
"#,
    )]);
    exact_local_calls(&nodes, &edges, "run", &["live"]);
    assert!(
        !nodes
            .iter()
            .any(|node| node.node_type == NodeType::Function && node.name == "fabricated"),
        "quoted documentation cannot create function declarations"
    );
}

#[test]
fn arithmetic_variables_and_redirection_names_are_not_commands() {
    let (nodes, edges) = graph(&[(
        "operands.sh",
        r#"helper() { :; }
operands() {
    local helper=7
    printf '%s' "$((helper + 1))" >helper
}
direct() { helper; }
"#,
    )]);
    exact_local_calls(&nodes, &edges, "operands", &[]);
    exact_local_calls(&nodes, &edges, "direct", &["helper"]);
}

#[test]
fn nested_function_bodies_do_not_steal_or_leak_call_ownership() {
    let (nodes, edges) = graph(&[(
        "nested.sh",
        r#"leaf() { :; }
outer() {
    inner() { leaf; }
    inner
}
"#,
    )]);
    exact_local_calls(&nodes, &edges, "outer", &["inner"]);
    exact_local_calls(&nodes, &edges, "inner", &["leaf"]);
    exact_local_calls(&nodes, &edges, "leaf", &[]);
}

#[test]
fn function_keyword_and_parenthesized_declarations_preserve_spans_and_calls() {
    let source = "# café 🐈\nleaf() { :; }\nfunction alternate { leaf; }\nusual() { leaf; }\n";
    let (nodes, edges) = graph(&[("declarations.sh", source)]);
    exact_local_calls(&nodes, &edges, "alternate", &["leaf"]);
    exact_local_calls(&nodes, &edges, "usual", &["leaf"]);
    let alternate = function(&nodes, "alternate");
    let (start, end) = alternate
        .start_byte
        .zip(alternate.end_byte)
        .expect("declaration byte span");
    assert_eq!(
        &source[start as usize..end as usize],
        "function alternate { leaf; }"
    );
    assert_ne!(alternate.id, function(&nodes, "usual").id);
}

mod receiver_binding_contract {
    use super::*;

    // Bash has no OO receiver/member calls. These contracts cover the nearest
    // applicable distinction: a command word is an executable/function name,
    // never a selector whose basename can bind an unrelated function.
    fn inventory(built: &AcceptanceGraph, expected: &[(&str, &str)]) {
        let mut actual: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| {
                assert!(node.start_byte.is_some(), "phantom callable: {node:#?}");
                let path = node.file_path.as_ref().expect("source callable path");
                let file = Path::new(path.as_str())
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap();
                (file.to_owned(), node.name.to_string())
            })
            .collect();
        actual.sort();
        let mut expected: Vec<_> = expected
            .iter()
            .map(|(file, name)| ((*file).to_owned(), (*name).to_owned()))
            .collect();
        expected.sort();
        assert_eq!(actual, expected, "full callable inventory");
    }

    fn calls(built: &AcceptanceGraph, caller: &str, expected: &[&str]) {
        let caller = function(&built.nodes, caller);
        let actual: BTreeSet<_> = built
            .edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
            .map(|edge| edge.to)
            .collect();
        let expected: BTreeSet<_> = expected
            .iter()
            .map(|name| function(&built.nodes, name).id)
            .collect();
        assert_eq!(actual, expected, "full Calls targets from {}", caller.name);
    }

    fn native_command(built: &AcceptanceGraph, file: &str, source: &str, command: &str) {
        let start = source.find(command).expect("unique command source");
        assert_eq!(source.matches(command).count(), 1);
        let facts = call_facts_at(built, file, start);
        assert_eq!(facts.len(), 1, "preserve original native command evidence");
        let extraction = built
            .extractions
            .iter()
            .find(|extraction| extraction.path.ends_with(file))
            .unwrap();
        let (actual_start, end) = native_call_span(extraction, facts[0]).unwrap();
        assert_eq!(
            &source[actual_start..end],
            command,
            "exact native command span"
        );
    }

    #[test]
    fn explicit_external_path_does_not_capture_local_basename() {
        let source = "helper() { :; }\nrun() { /opt/vendor/bin/helper; }\ndirect() { helper; }\n";
        let built = graph_with_facts(&[("local.sh", source)]);
        inventory(
            &built,
            &[
                ("local.sh", "helper"),
                ("local.sh", "run"),
                ("local.sh", "direct"),
            ],
        );
        native_command(&built, "local.sh", source, "/opt/vendor/bin/helper");
        calls(&built, "run", &[]);
        calls(&built, "direct", &["helper"]);
        calls(&built, "helper", &[]);
    }

    #[test]
    fn explicit_path_does_not_capture_other_shell_file_basename() {
        let source = "run() { ./bin/helper; }\n";
        let built =
            graph_with_facts(&[("caller.sh", source), ("unrelated.sh", "helper() { :; }\n")]);
        inventory(&built, &[("caller.sh", "run"), ("unrelated.sh", "helper")]);
        native_command(&built, "caller.sh", source, "./bin/helper");
        calls(&built, "run", &[]);
        calls(&built, "helper", &[]);
    }

    #[test]
    fn explicit_path_does_not_capture_foreign_language_basename() {
        let source = "run() { ./bin/helper; }\n";
        let built = graph_with_facts(&[
            ("caller.sh", source),
            ("foreign.py", "def helper():\n    pass\n"),
        ]);
        inventory(&built, &[("caller.sh", "run"), ("foreign.py", "helper")]);
        native_command(&built, "caller.sh", source, "./bin/helper");
        calls(&built, "run", &[]);
        calls(&built, "helper", &[]);
    }

    #[test]
    fn dotted_executable_name_is_not_a_member_selector() {
        let source = "helper() { :; }\nrun() { vendor.helper; }\n";
        let built = graph_with_facts(&[("dotted.sh", source)]);
        inventory(&built, &[("dotted.sh", "helper"), ("dotted.sh", "run")]);
        native_command(&built, "dotted.sh", source, "vendor.helper");
        calls(&built, "run", &[]);
        calls(&built, "helper", &[]);
    }

    #[test]
    fn command_prefix_bypasses_function_but_direct_call_retains_it() {
        let source = "helper() { :; }\nrun() { command helper; }\ndirect() { helper; }\n";
        let built = graph_with_facts(&[("bypass.sh", source)]);
        inventory(
            &built,
            &[
                ("bypass.sh", "helper"),
                ("bypass.sh", "run"),
                ("bypass.sh", "direct"),
            ],
        );
        native_command(&built, "bypass.sh", source, "command helper");
        calls(&built, "run", &[]);
        calls(&built, "direct", &["helper"]);
        calls(&built, "helper", &[]);
    }

    #[test]
    fn unknown_expanded_command_does_not_invent_function_target() {
        let source = "helper() { :; }\nrun() { $1; }\n";
        let built = graph_with_facts(&[("dynamic.sh", source)]);
        inventory(&built, &[("dynamic.sh", "helper"), ("dynamic.sh", "run")]);
        native_command(&built, "dynamic.sh", source, "$1");
        calls(&built, "run", &[]);
        calls(&built, "helper", &[]);
    }
}
