//! Audited Lua depth/AST-dispatch tests, shared lexical/callable identity cases,
//! correctness expected-facts, and operand/environment fixtures. Existing tests
//! cover basic dotted/colon declarations, direct calls, callback parameters,
//! block-local shadowing, table fields, and CFG/taint presence. These contracts
//! add colon desugaring, recursive-local versus initializer scope, repeat/generic
//! for visibility, local _ENV, shorthand arguments/varargs, and long-bracket text.
//! Unknown callback destinations, metatable dispatch, and custom require loaders
//! are not guessed. Lua has no native interface or generic declaration system.
use super::*;
use std::collections::BTreeSet;

fn function<'a>(nodes: &'a [Node], name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == name)
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected unique Lua function {name}: {nodes:#?}"
    );
    found[0]
}

fn definition<'a>(nodes: &'a [Node], source: &str, name: &str, marker: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == name
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.contains(marker))
                    })
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected {name} declaration containing {marker:?}: {nodes:#?}"
    );
    found[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &Node, targets: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = targets.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "wrong Lua callees of {caller:?}: {nodes:#?}; {edges:#?}"
    );
}

fn has_call(edges: &[Edge], caller: &Node, target: &Node) -> bool {
    edges.iter().any(|edge| {
        edge.edge_type == EdgeType::Calls && edge.from == caller.id && edge.to == target.id
    })
}

fn source_call_site(source: &str, owner: &str, marker: &str, callee: &str) -> usize {
    let owner_start = source.find(owner).expect("source owner marker");
    let marker_start = owner_start
        + source[owner_start..]
            .find(marker)
            .expect("source call marker");
    marker_start + marker.find(callee).expect("callee inside call marker")
}

fn assert_source_call(
    graph: &AcceptanceGraph,
    file: &str,
    site: usize,
    caller: &Node,
    expected: &[&Node],
    indirect: bool,
) {
    let facts = call_facts_at(graph, file, site);
    assert_eq!(
        facts.len(),
        1,
        "expected exactly one native call fact at {file}:{site}: {facts:#?}"
    );
    let fact = facts[0];
    assert_eq!(
        fact.from,
        caller
            .qualified_name
            .as_deref()
            .unwrap_or(caller.name.as_str()),
        "wrong native owner at {file}:{site}"
    );
    assert_eq!(
        fact.indirect_call, indirect,
        "wrong indirect classification at {file}:{site}: {fact:#?}"
    );
    if indirect {
        assert!(
            fact.to_qualified_hint.is_none(),
            "unknown callback acquired a direct qualified target: {fact:#?}"
        );
        assert!(
            fact.to_identity_discriminator.is_none(),
            "unknown callback acquired a declaration identity: {fact:#?}"
        );
    }
    let (nodes, edges) = graph_from_call_sites(graph, file, &[site]);
    exact_calls(&nodes, &edges, caller, expected);
    assert!(
        edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls)
            .all(|edge| edge.from == caller.id),
        "isolated call acquired a different caller: {edges:#?}"
    );
}

#[test]
fn colon_and_dot_call_sugar_select_the_same_table_method_without_sibling_capture() {
    let (nodes, edges) = graph(&[(
        "methods.lua",
        r#"
local Left = {}
local Right = {}
function Left:finish() return 1 end
function Right:finish() return 2 end
function colon_call() return Left:finish() end
function dot_call() return Left.finish(Left) end
function right_call() return Right:finish() end
"#,
    )]);
    let left = function(&nodes, "Left:finish");
    let right = function(&nodes, "Right:finish");
    assert_ne!(left.id, right.id);
    for caller in ["colon_call", "dot_call"] {
        exact_calls(&nodes, &edges, function(&nodes, caller), &[left]);
    }
    exact_calls(&nodes, &edges, function(&nodes, "right_call"), &[right]);
}

#[test]
fn local_function_recursion_uses_the_new_binding_in_its_own_body() {
    let source = r#"
function helper(n) return 99 end
function run()
    local function helper(n)
        if n > 0 then return helper(n - 1) end
        return 0
    end
    return helper(2)
end
"#;
    let (nodes, edges) = graph(&[("recursive.lua", source)]);
    let global = definition(&nodes, source, "helper", "return 99");
    let local = definition(&nodes, source, "helper", "if n > 0");
    assert_ne!(
        global.id, local.id,
        "local function collapsed into global declaration"
    );
    exact_calls(&nodes, &edges, local, &[local]);
    exact_calls(&nodes, &edges, global, &[]);
    exact_calls(&nodes, &edges, function(&nodes, "run"), &[local]);
}

#[test]
fn local_assignment_binding_is_not_visible_in_its_function_initializer() {
    let source = r#"
function helper() return 99 end
function run()
    local helper = function() return helper() end
    return helper()
end
"#;
    let (nodes, edges) = graph(&[("initializer.lua", source)]);
    let global = definition(&nodes, source, "helper", "return 99");
    let local = definition(&nodes, source, "helper", "return helper()");
    assert_ne!(
        global.id, local.id,
        "assignment closure collapsed into global declaration"
    );
    // Unlike `local function helper`, the initializer sees the outer helper.
    exact_calls(&nodes, &edges, local, &[global]);
    exact_calls(&nodes, &edges, function(&nodes, "run"), &[local]);
}

#[test]
fn repeat_body_locals_remain_visible_in_until_but_do_not_escape_the_loop() {
    let file = "repeat_scope.lua";
    let source = r#"
function helper() return true end
function shadowed(callback)
    repeat
        local helper = callback
    until helper()
end
function restored(callback)
    repeat
        local helper = callback
    until helper()
    return helper()
end
"#;
    let graph = graph_with_facts(&[(file, source)]);
    let (nodes, edges) = (&graph.nodes, &graph.edges);
    let helper = function(nodes, "helper");
    assert!(
        !has_call(edges, function(nodes, "shadowed"), helper),
        "until condition lost the repeat-body local scope"
    );
    assert!(
        has_call(edges, function(nodes, "restored"), helper),
        "repeat-body local leaked after the loop"
    );
    for owner in ["function shadowed(", "function restored("] {
        let caller = function(
            nodes,
            if owner.contains("shadowed") {
                "shadowed"
            } else {
                "restored"
            },
        );
        let until = source_call_site(source, owner, "until helper()", "helper");
        assert_source_call(&graph, file, until, caller, &[], true);
    }
    let after = source_call_site(source, "function restored(", "return helper()", "helper");
    assert_source_call(
        &graph,
        file,
        after,
        function(nodes, "restored"),
        &[helper],
        false,
    );
}

#[test]
fn generic_for_control_variable_shadows_only_inside_the_loop() {
    let file = "for_scope.lua";
    let source = r#"
function helper() return 1 end
function shadowed(iterator)
    for helper in iterator do helper() end
end
function restored(iterator)
    for helper in iterator do helper() end
    return helper()
end
"#;
    let graph = graph_with_facts(&[(file, source)]);
    let (nodes, edges) = (&graph.nodes, &graph.edges);
    let helper = function(nodes, "helper");
    assert!(
        !has_call(edges, function(nodes, "shadowed"), helper),
        "loop variable rebound to an unrelated global function"
    );
    assert!(
        has_call(edges, function(nodes, "restored"), helper),
        "for variable leaked after the loop"
    );
    for owner in ["function shadowed(", "function restored("] {
        let caller = function(
            nodes,
            if owner.contains("shadowed") {
                "shadowed"
            } else {
                "restored"
            },
        );
        let body = source_call_site(source, owner, "do helper()", "helper");
        assert_source_call(&graph, file, body, caller, &[], true);
    }
    let after = source_call_site(source, "function restored(", "return helper()", "helper");
    assert_source_call(
        &graph,
        file,
        after,
        function(nodes, "restored"),
        &[helper],
        false,
    );
}

#[test]
fn local_environment_rebinding_prevents_false_global_function_resolution() {
    let file = "environment.lua";
    let source = r#"
function helper() return 1 end
function indirect(callbacks)
    local _ENV = callbacks
    return helper()
end
function direct() return helper() end
"#;
    let graph = graph_with_facts(&[(file, source)]);
    let (nodes, edges) = (&graph.nodes, &graph.edges);
    let helper = function(nodes, "helper");
    assert!(
        !has_call(edges, function(nodes, "indirect"), helper),
        "Lua free names resolve through the local _ENV table"
    );
    exact_calls(nodes, edges, function(nodes, "direct"), &[helper]);
    let unknown = source_call_site(source, "function indirect(", "return helper()", "helper");
    assert_source_call(
        &graph,
        file,
        unknown,
        function(nodes, "indirect"),
        &[],
        true,
    );
    let direct = source_call_site(source, "function direct(", "return helper()", "helper");
    assert_source_call(
        &graph,
        file,
        direct,
        function(nodes, "direct"),
        &[helper],
        false,
    );
}

#[test]
fn shorthand_table_and_string_arguments_and_varargs_keep_exact_call_ownership() {
    let (nodes, edges) = graph(&[(
        "arguments.lua",
        r#"
function sink(...) return ... end
function value() return 1 end
function run()
    sink { item = value() }
    return sink "value()"
end
function forward(...) return sink(...) end
"#,
    )]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "run"),
        &[function(&nodes, "sink"), function(&nodes, "value")],
    );
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "forward"),
        &[function(&nodes, "sink")],
    );
    exact_calls(&nodes, &edges, function(&nodes, "sink"), &[]);
}

#[test]
fn long_bracket_strings_and_comments_do_not_emit_calls_or_declarations() {
    let (nodes, edges) = graph(&[(
        "long_text.lua",
        r##"
function phantom() return 1 end
function real() return 2 end
function run()
    local text = [=[phantom(); function fabricated() end; [[nested-looking text]]]=]
    --[==[ phantom(); function commented() end; ]=] ]==]
    -- phantom()
    return real()
end
"##,
    )]);
    function(&nodes, "phantom");
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "run"),
        &[function(&nodes, "real")],
    );
    assert!(
        !nodes
            .iter()
            .any(|node| matches!(node.name.as_str(), "fabricated" | "commented")),
        "long-bracket source text invented executable declarations"
    );
}

#[test]
fn local_environment_preserves_lexical_callables_and_restores_free_names_after_block() {
    let file = "environment_locals.lua";
    let source = r#"
function helper() return 1 end
function other() return 3 end
function run(callbacks)
    do
        local helper = function() return 2 end
        local _ENV = callbacks
        helper()
        other()
    end
    return helper()
end
"#;
    let graph = graph_with_facts(&[(file, source)]);
    let nodes = &graph.nodes;
    let global = definition(nodes, source, "helper", "return 1");
    let local = definition(nodes, source, "helper", "return 2");
    let run = function(nodes, "run");
    assert_ne!(global.id, local.id);
    exact_calls(nodes, &graph.edges, run, &[local, global]);
    let known_local = source_call_site(source, "function run(", "\n        helper()", "helper");
    assert_source_call(&graph, file, known_local, run, &[local], false);
    let unknown_free = source_call_site(source, "function run(", "\n        other()", "other");
    assert_source_call(&graph, file, unknown_free, run, &[], true);
    let restored = source_call_site(source, "function run(", "return helper()", "helper");
    assert_source_call(&graph, file, restored, run, &[global], false);
}

mod receiver_binding_contract {
    use super::*;

    fn inventory(graph: &AcceptanceGraph, expected: &[&str]) {
        let mut actual: Vec<_> = graph
            .nodes
            .iter()
            .filter(|node| matches!(node.node_type, NodeType::Function))
            .map(|node| node.name.as_str())
            .collect();
        let mut expected = expected.to_vec();
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(
            actual, expected,
            "member calls must preserve declarations without phantom callees"
        );
    }

    // Assert source evidence and graph destinations, without prescribing how the
    // implementation marks uncertainty or represents a proven member binding.
    fn call(
        graph: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        caller: &Node,
        targets: &[&Node],
    ) {
        let owner = format!("function {}(", caller.name);
        let site = source_call_site(source, &owner, invocation, invocation);
        let facts = call_facts_at(graph, file, site);
        assert_eq!(
            facts.len(),
            1,
            "native evidence for {invocation}: {facts:#?}"
        );
        assert_eq!(
            facts[0].from,
            caller
                .qualified_name
                .as_deref()
                .unwrap_or(caller.name.as_str())
        );
        let extraction = graph
            .extractions
            .iter()
            .find(|extraction| extraction.path.ends_with(file))
            .expect("source extraction");
        assert_eq!(
            native_call_span(extraction, facts[0]),
            Some((site, site + invocation.len()))
        );
        let (nodes, edges) = graph_from_call_sites(graph, file, &[site]);
        exact_calls(&nodes, &edges, caller, targets);
        assert!(
            edges
                .iter()
                .filter(|edge| edge.edge_type == EdgeType::Calls)
                .all(|edge| edge.from == caller.id)
        );
    }

    fn unresolved_pair(graph: &AcceptanceGraph, file: &str, source: &str) {
        for (name, invocation) in [
            ("colon_call", "receiver:finish()"),
            ("dot_call", "receiver.finish(receiver)"),
        ] {
            let caller = function(&graph.nodes, name);
            call(graph, file, source, invocation, caller, &[]);
            exact_calls(&graph.nodes, &graph.edges, caller, &[]);
        }
    }

    #[test]
    fn unknown_table_parameter_does_not_capture_same_file_free_function() {
        let file = "receiver_same.lua";
        let source = r#"
function finish() return 1 end
function colon_call(receiver) return receiver:finish() end
function dot_call(receiver) return receiver.finish(receiver) end
"#;
        let graph = graph_with_facts(&[(file, source)]);
        inventory(&graph, &["finish", "colon_call", "dot_call"]);
        unresolved_pair(&graph, file, source);
        exact_calls(
            &graph.nodes,
            &graph.edges,
            function(&graph.nodes, "finish"),
            &[],
        );
    }

    #[test]
    fn unknown_table_parameter_does_not_capture_cross_file_free_function() {
        let file = "receiver_cross.lua";
        let source = r#"
function colon_call(receiver) return receiver:finish() end
function dot_call(receiver) return receiver.finish(receiver) end
"#;
        let graph = graph_with_facts(&[
            (file, source),
            ("unrelated.lua", "function finish() return 1 end"),
        ]);
        inventory(&graph, &["finish", "colon_call", "dot_call"]);
        unresolved_pair(&graph, file, source);
        exact_calls(
            &graph.nodes,
            &graph.edges,
            function(&graph.nodes, "finish"),
            &[],
        );
    }

    #[test]
    fn unknown_table_parameter_does_not_capture_foreign_language_callable() {
        let file = "receiver_foreign.lua";
        let source = r#"
function colon_call(receiver) return receiver:finish() end
function dot_call(receiver) return receiver.finish(receiver) end
"#;
        let graph = graph_with_facts(&[
            (file, source),
            ("foreign.c", "int finish(void) { return 1; }"),
        ]);
        inventory(&graph, &["finish", "colon_call", "dot_call"]);
        assert_eq!(
            function(&graph.nodes, "finish").qualified_name.as_deref(),
            Some("foreign::finish")
        );
        unresolved_pair(&graph, file, source);
        exact_calls(
            &graph.nodes,
            &graph.edges,
            function(&graph.nodes, "finish"),
            &[],
        );
    }

    #[test]
    fn unknown_table_parameter_does_not_inherit_unrelated_local_table_shape() {
        let file = "receiver_table.lua";
        let source = r#"
local Other = {}
function Other:finish() return 1 end
function colon_call(receiver) return receiver:finish() end
function dot_call(receiver) return receiver.finish(receiver) end
"#;
        let graph = graph_with_facts(&[(file, source)]);
        inventory(&graph, &["Other:finish", "colon_call", "dot_call"]);
        unresolved_pair(&graph, file, source);
        exact_calls(
            &graph.nodes,
            &graph.edges,
            function(&graph.nodes, "Other:finish"),
            &[],
        );
    }

    #[test]
    fn proven_local_table_slots_preserve_colon_dot_and_free_calls() {
        let file = "receiver_proven.lua";
        let source = r#"
local Left = {}
local Right = {}
function Left:finish() return 1 end
function Right.finish(self) return 2 end
function finish() return 1 end
function colon_call() return Left:finish() end
function dot_call() return Left.finish(Left) end
function qualified_call() return Right.finish(Right) end
function free_call() return finish() end
"#;
        let graph = graph_with_facts(&[(file, source)]);
        inventory(
            &graph,
            &[
                "Left:finish",
                "Right.finish",
                "finish",
                "colon_call",
                "dot_call",
                "qualified_call",
                "free_call",
            ],
        );
        // Both tables are local, unmutated and unescaped. Colon inserts self;
        // the equivalent dot invocation supplies that same receiver explicitly.
        for (name, invocation, target) in [
            ("colon_call", "Left:finish()", "Left:finish"),
            ("dot_call", "Left.finish(Left)", "Left:finish"),
            ("qualified_call", "Right.finish(Right)", "Right.finish"),
            ("free_call", "finish()", "finish"),
        ] {
            let caller = function(&graph.nodes, name);
            let target = function(&graph.nodes, target);
            call(&graph, file, source, invocation, caller, &[target]);
            exact_calls(&graph.nodes, &graph.edges, caller, &[target]);
        }
        for name in ["Left:finish", "Right.finish", "finish"] {
            exact_calls(
                &graph.nodes,
                &graph.edges,
                function(&graph.nodes, name),
                &[],
            );
        }
    }
}
