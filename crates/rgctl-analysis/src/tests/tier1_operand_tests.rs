//! Canonical language correctness fixtures must compose local and cross-call flow.
use crate::call_bindings::{CallRef, InvocationTarget, ReceiverSupply, ValueRef};
use crate::cfg_builder::build_cfg_for_function;
use crate::interprocedural_cfg::InterproceduralCFG;
use crate::operands::{CallSiteId, ExpressionKind, FormalKind, OperandStatus};
use crate::value_origins::{OriginAnalysis, OriginLimits, OriginSeed};
use rgctl_graph::backend::{GraphBackend, MemoryBackend};
use rgctl_graph::schema::{Node, NodeType};
use std::collections::HashMap;
use std::path::Path;
use uuid::Uuid;

fn check(language: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native_operand_cases.json"
    ))
    .unwrap();
    let case = manifest
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["language"] == language)
        .unwrap();
    let source = std::fs::read_to_string(root.join(case["file"].as_str().unwrap())).unwrap();
    let caller_cfg = build_cfg_for_function(language, &source, "operand_relay").unwrap();
    let callee_cfg = build_cfg_for_function(language, &source, "operand_sink").unwrap();
    if !matches!(language, "c" | "bash" | "puppet" | "elixir") {
        let member = build_cfg_for_function(language, &source, "operand_member").unwrap();
        assert!(
            member.operands.calls.iter().any(|c| c.receiver.is_some()),
            "{language}: missing native member receiver: {:#?}",
            member.operands
        );
    }

    if source.contains("operand_instance") {
        let cfg = build_cfg_for_function(
            language,
            &source,
            if language == "lua" {
                "OperandSelf:operand_instance"
            } else {
                "operand_instance"
            },
        )
        .unwrap();
        let formal = cfg
            .operands
            .formals
            .iter()
            .find(|f| f.kind == FormalKind::Receiver)
            .unwrap_or_else(|| {
                panic!("{language}: missing implicit receiver: {:#?}", cfg.operands)
            });
        let receiver = cfg
            .operands
            .calls
            .iter()
            .find_map(|c| c.receiver)
            .unwrap_or_else(|| {
                panic!(
                    "{language}: missing self/this invocation receiver: {:#?}",
                    cfg.operands
                )
            });
        let value = formal.value;
        let mut backend = MemoryBackend::new();
        let mut node = Node::new(NodeType::Function, "operand_instance");
        node.id = Uuid::from_u128(4);
        backend.insert_node(node.clone()).unwrap();
        let icfg = InterproceduralCFG::from_cfg_archive(&backend, HashMap::from([(node.id, cfg)]))
            .unwrap();
        let seed = OriginSeed {
            value: ValueRef {
                function: node.id,
                expression: value,
            },
            type_id: Some(Uuid::from_u128(5)),
        };
        let result = OriginAnalysis::build(&icfg, &[seed], &[], &[], OriginLimits::default());
        assert!(
            !result
                .origins(ValueRef {
                    function: node.id,
                    expression: receiver
                })
                .is_empty(),
            "{language}: receiver origin lost: {result:#?}"
        );
    }
    if source.contains("operand_choice") {
        let cfg = build_cfg_for_function(language, &source, "operand_choice").unwrap();
        let mut backend = MemoryBackend::new();
        let mut node = Node::new(NodeType::Function, "operand_choice");
        node.id = Uuid::from_u128(6);
        backend.insert_node(node.clone()).unwrap();
        let seeds: Vec<_> = cfg
            .operands
            .formals
            .iter()
            .enumerate()
            .map(|(i, f)| OriginSeed {
                value: ValueRef {
                    function: node.id,
                    expression: f.value,
                },
                type_id: Some(Uuid::from_u128(10 + i as u128)),
            })
            .collect();
        assert_eq!(seeds.len(), 3, "{language}: choice formals");
        let returns: Vec<_> = cfg
            .operands
            .returns
            .iter()
            .flat_map(|r| r.values.slice(&cfg.operands.inputs).unwrap())
            .copied()
            .collect();
        let icfg = InterproceduralCFG::from_cfg_archive(&backend, HashMap::from([(node.id, cfg)]))
            .unwrap();
        let result = OriginAnalysis::build(&icfg, &seeds, &[], &[], OriginLimits::default());
        let types: std::collections::BTreeSet<_> = returns
            .into_iter()
            .flat_map(|expression| {
                result.origins(ValueRef {
                    function: node.id,
                    expression,
                })
            })
            .map(|origin| result.seeds[origin.0 as usize].type_id)
            .collect();
        assert_eq!(
            types,
            [Some(Uuid::from_u128(11)), Some(Uuid::from_u128(12))]
                .into_iter()
                .collect(),
            "{language}: condition must not become a selected result: {result:#?}"
        );
    }
    let facts = &caller_cfg.operands;
    assert_eq!(facts.status, OperandStatus::Captured, "{language}");
    assert!(facts.valid_references());
    let formal = facts
        .formals
        .iter()
        .find(|f| f.kind == FormalKind::Positional(0))
        .unwrap_or_else(|| panic!("{language}: missing formal: {facts:#?}"));
    let site = facts.calls.iter().position(|c| matches!(facts.expressions[c.callee.0 as usize].kind, ExpressionKind::Name(n) if facts.operand_name(n) == Some("operand_sink"))).unwrap_or_else(|| panic!("{language}: missing call: {facts:#?}"));
    let seed_expression = formal.value;
    let result_expression = facts.calls[site].result;
    let argument = facts.calls[site]
        .arguments
        .slice(&facts.arguments)
        .unwrap()
        .first()
        .unwrap()
        .value;
    let mut backend = MemoryBackend::new();
    let mut caller = Node::new(NodeType::Function, "operand_relay");
    caller.id = Uuid::from_u128(1);
    let mut callee = Node::new(NodeType::Function, "operand_sink");
    callee.id = Uuid::from_u128(2);
    backend.insert_node(caller.clone()).unwrap();
    backend.insert_node(callee.clone()).unwrap();
    let callee_formal = callee_cfg
        .operands
        .formals
        .iter()
        .find(|f| f.kind == FormalKind::Positional(0))
        .unwrap()
        .value;
    let icfg = InterproceduralCFG::from_cfg_archive(
        &backend,
        HashMap::from([(caller.id, caller_cfg), (callee.id, callee_cfg)]),
    )
    .unwrap();
    let target = InvocationTarget {
        call: CallRef {
            caller: caller.id,
            site: CallSiteId(site as u32),
        },
        callee: callee.id,
        receiver: ReceiverSupply::None,
    };
    let seed = OriginSeed {
        value: ValueRef {
            function: caller.id,
            expression: seed_expression,
        },
        type_id: Some(Uuid::from_u128(3)),
    };
    let output = OriginAnalysis::build(&icfg, &[seed], &[target], &[], OriginLimits::default());
    for (function, expression) in [(caller.id, argument), (callee.id, callee_formal)] {
        assert!(
            !output
                .origins(ValueRef {
                    function,
                    expression
                })
                .is_empty(),
            "{language}: missing alias/argument/formal flow: {output:#?}; cfg: {:#?}",
            icfg.get_cfg(caller.id).unwrap()
        );
    }
    if language != "bash" {
        assert!(
            !output
                .origins(ValueRef {
                    function: caller.id,
                    expression: result_expression
                })
                .is_empty(),
            "{language}: missing returned origin: {output:#?}"
        );
    }
}

macro_rules! cases { ($($name:ident => $language:literal),* $(,)?) => { $(#[test] fn $name() { check($language); })* }; }
cases! { c => "c", cpp => "cpp", csharp => "csharp", go => "go", groovy => "groovy", java => "java", javascript => "javascript", typescript => "typescript", kotlin => "kotlin", php => "php", puppet => "puppet", python => "python", ruby => "ruby", rust => "rust", swift => "swift", scala => "scala", dart => "dart", elixir => "elixir", lua => "lua", bash => "bash" }

#[test]
fn go_multi_return_slots_do_not_mix_and_type_switch_alias_keeps_its_origin() {
    let source = include_str!("../../../../rgctl-tests/ecommerce-go/correctness/operand_flow.go");
    let mut backend = MemoryBackend::new();
    let mut cfgs = HashMap::new();
    let mut ids = Vec::new();
    for (i, name) in ["operand_projection", "operand_pair", "operand_switch"]
        .iter()
        .enumerate()
    {
        let mut node = Node::new(NodeType::Function, *name);
        node.id = Uuid::from_u128(i as u128 + 1);
        ids.push(node.id);
        backend.insert_node(node.clone()).unwrap();
        cfgs.insert(node.id, build_cfg_for_function("go", source, name).unwrap());
    }
    let caller = &cfgs[&ids[0]];
    let left = caller.operands.formals[0].value;
    let right = caller.operands.formals[1].value;
    let projected_return = caller.operands.returns[0]
        .values
        .slice(&caller.operands.inputs)
        .unwrap()[0];
    assert_eq!(caller.operands.assignment_values.len(), 2);
    let switch = &cfgs[&ids[2]];
    let switched = switch.operands.formals[0].value;
    let switch_returns = switch
        .operands
        .returns
        .iter()
        .flat_map(|r| r.values.slice(&switch.operands.inputs).unwrap())
        .copied()
        .collect::<Vec<_>>();
    let icfg = InterproceduralCFG::from_cfg_archive(&backend, cfgs).unwrap();
    let seeds = [
        (ids[0], left, 10),
        (ids[0], right, 11),
        (ids[2], switched, 12),
    ]
    .map(|(function, expression, tag)| OriginSeed {
        value: ValueRef {
            function,
            expression,
        },
        type_id: Some(Uuid::from_u128(tag)),
    });
    let target = InvocationTarget {
        call: CallRef {
            caller: ids[0],
            site: CallSiteId(0),
        },
        callee: ids[1],
        receiver: ReceiverSupply::None,
    };
    let result = OriginAnalysis::build(&icfg, &seeds, &[target], &[], OriginLimits::default());
    let origins = result.origins(ValueRef {
        function: ids[0],
        expression: projected_return,
    });
    assert_eq!(origins.len(), 1, "{result:#?}");
    assert_eq!(result.seeds[origins[0].0 as usize].value.expression, right);
    for expression in switch_returns {
        let origins = result.origins(ValueRef {
            function: ids[2],
            expression,
        });
        assert_eq!(origins.len(), 1, "{result:#?}");
        assert_eq!(
            result.seeds[origins[0].0 as usize].type_id,
            Some(Uuid::from_u128(12))
        );
    }
}

#[test]
fn native_fixture_inventory_covers_all_applicable_tier1_languages() {
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native_operand_cases.json"
    ))
    .unwrap();
    let tier1: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/tier1_call_targets/cases.json"
    ))
    .unwrap();
    let expected: std::collections::BTreeSet<_> = tier1
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["language"].as_str().unwrap())
        .collect();
    let mut actual: std::collections::BTreeSet<_> = cases
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["language"].as_str().unwrap())
        .collect();
    // SQL dollar-quoted bodies are opaque in the bundled grammar; HCL is
    // declarative, and ERB/Markdown do not emit procedural callable bodies.
    for language in ["sql", "hcl", "erb", "markdown"] {
        let case = tier1
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["language"] == language)
            .unwrap();
        assert!(!case["reason"].as_str().unwrap().is_empty());
        assert!(actual.insert(language));
    }
    assert_eq!(actual, expected);
}

#[test]
fn sparse_shell_formals_keep_their_actual_argument_positions() {
    let source = include_str!(
        "../../../../tests/fixtures/correctness_matrix/bash/correctness/operand_flow.sh"
    );
    let caller = build_cfg_for_function("bash", source, "operand_sparse_caller").unwrap();
    let callee = build_cfg_for_function("bash", source, "operand_sparse").unwrap();
    assert_eq!(callee.operands.formals.len(), 1);
    assert_eq!(callee.operands.formals[0].kind, FormalKind::Positional(1));
    let supplied = caller.operands.formals[0].value;
    let ignored = caller.operands.calls[0]
        .arguments
        .slice(&caller.operands.arguments)
        .unwrap()[0]
        .value;
    let target_value = callee.operands.formals[0].value;
    let mut backend = MemoryBackend::new();
    let mut from = Node::new(NodeType::Function, "operand_sparse_caller");
    from.id = Uuid::from_u128(1);
    let mut to = Node::new(NodeType::Function, "operand_sparse");
    to.id = Uuid::from_u128(2);
    backend.insert_node(from.clone()).unwrap();
    backend.insert_node(to.clone()).unwrap();
    let icfg = InterproceduralCFG::from_cfg_archive(
        &backend,
        HashMap::from([(from.id, caller), (to.id, callee)]),
    )
    .unwrap();
    let seeds = [(supplied, 10), (ignored, 11)].map(|(expression, tag)| OriginSeed {
        value: ValueRef {
            function: from.id,
            expression,
        },
        type_id: Some(Uuid::from_u128(tag)),
    });
    let target = InvocationTarget {
        call: CallRef {
            caller: from.id,
            site: CallSiteId(0),
        },
        callee: to.id,
        receiver: ReceiverSupply::None,
    };
    let result = OriginAnalysis::build(&icfg, &seeds, &[target], &[], OriginLimits::default());
    let origins = result.origins(ValueRef {
        function: to.id,
        expression: target_value,
    });
    assert_eq!(origins.len(), 1, "{result:#?}");
    assert_eq!(
        result.seeds[origins[0].0 as usize].type_id,
        Some(Uuid::from_u128(10))
    );
}

#[test]
fn unsupported_parameter_patterns_do_not_renumber_later_formals() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (language, extension) in [("javascript", "js"), ("typescript", "ts")] {
        let source = std::fs::read_to_string(root.join(format!(
            "rgctl-tests/ecommerce-{language}/correctness/operand_flow.{extension}"
        )))
        .unwrap();
        let cfg = build_cfg_for_function(language, &source, "operand_pattern").unwrap();
        assert_eq!(cfg.operands.formals.len(), 1, "{language}");
        assert_eq!(
            cfg.operands.formals[0].kind,
            FormalKind::Positional(1),
            "{language}"
        );
        assert!(
            cfg.operands
                .diagnostics
                .iter()
                .any(|d| d.kind == crate::operands::OperandDiagnosticKind::ParameterPattern)
        );
    }
}

#[test]
fn storage_origins_cross_native_fields_and_elements_for_tier1() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native_operand_cases.json"
    ))
    .unwrap();
    let mut failures = Vec::new();
    for case in cases.as_array().unwrap() {
        let language = case["language"].as_str().unwrap();
        let source = std::fs::read_to_string(root.join(case["file"].as_str().unwrap())).unwrap();
        assert_eq!(
            source.contains("operand_field"),
            !matches!(language, "puppet" | "elixir" | "bash"),
            "{language}: field fixture coverage"
        );
        assert!(
            source.contains("operand_element") || source.contains("operand_container"),
            "{language}: aggregate fixture coverage"
        );
        for function in [
            "operand_field",
            "operand_element",
            "operand_container",
            "operand_box",
        ] {
            if !source.contains(function) {
                continue;
            }
            let cfg = build_cfg_for_function(language, &source, function).unwrap();
            let mut backend = MemoryBackend::new();
            let mut node = Node::new(NodeType::Function, function);
            node.id = Uuid::from_u128(100);
            backend.insert_node(node.clone()).unwrap();
            let seeds: Vec<_> = cfg
                .operands
                .formals
                .iter()
                .filter(|f| matches!(f.kind, FormalKind::Positional(_) | FormalKind::Receiver))
                .enumerate()
                .map(|(i, f)| OriginSeed {
                    value: ValueRef {
                        function: node.id,
                        expression: f.value,
                    },
                    type_id: Some(Uuid::from_u128(1000 + i as u128)),
                })
                .collect();
            let outputs: Vec<_> = if language == "bash" {
                cfg.operands.arguments.iter().map(|a| a.value).collect()
            } else {
                cfg.operands
                    .returns
                    .iter()
                    .flat_map(|r| r.values.slice(&cfg.operands.inputs).unwrap())
                    .copied()
                    .collect()
            };
            let expected = if function == "operand_container" {
                None
            } else {
                seeds.last().map(|s| s.type_id).unwrap_or(None)
            };
            let partial =
                cfg.operands.status != OperandStatus::Captured || !cfg.operands.valid_references();
            let debug = format!("{:#?}", cfg.operands);
            let icfg =
                InterproceduralCFG::from_cfg_archive(&backend, HashMap::from([(node.id, cfg)]))
                    .unwrap();
            let result = OriginAnalysis::build(&icfg, &seeds, &[], &[], OriginLimits::default());
            let actual: std::collections::BTreeSet<_> = outputs
                .into_iter()
                .flat_map(|expression| {
                    result.origins(ValueRef {
                        function: node.id,
                        expression,
                    })
                })
                .map(|o| result.seeds[o.0 as usize].type_id)
                .collect();
            if partial || seeds.is_empty() || actual != [expected].into_iter().collect() {
                let tree =
                    crate::language_profile::parse_source(language, source.as_bytes()).unwrap();
                failures.push(format!("{language} {function}: expected {expected:?}, got {actual:?}; partial={partial}\n{debug}\n{}",tree.root_node().to_sexp()));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn native_variadic_formals_keep_containers_distinct_from_actual_elements() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native_operand_cases.json"
    ))
    .unwrap();
    let mut failures = Vec::new();
    for case in cases.as_array().unwrap() {
        let language = case["language"].as_str().unwrap();
        let source = std::fs::read_to_string(root.join(case["file"].as_str().unwrap())).unwrap();
        assert_eq!(
            source.contains("operand_rest"),
            matches!(
                language,
                "csharp"
                    | "java"
                    | "groovy"
                    | "go"
                    | "javascript"
                    | "typescript"
                    | "python"
                    | "php"
                    | "ruby"
                    | "kotlin"
                    | "swift"
            ),
            "{language}: variadic fixture coverage"
        );
        if !source.contains("operand_rest") {
            continue;
        }
        let cfg = build_cfg_for_function(language, &source, "operand_rest").unwrap();
        let rest = cfg
            .operands
            .formals
            .iter()
            .find(|f| f.kind == FormalKind::VariadicPositional);
        if rest.is_none() {
            let tree = crate::language_profile::parse_source(language, source.as_bytes()).unwrap();
            failures.push(format!(
                "{language}: missing rest formal: {:#?}\n{}",
                cfg.operands,
                tree.root_node().to_sexp()
            ));
            continue;
        }
        let formal = rest.unwrap().value;
        let outputs: Vec<_> = cfg
            .operands
            .returns
            .iter()
            .flat_map(|r| r.values.slice(&cfg.operands.inputs).unwrap())
            .copied()
            .collect();
        let mut backend = MemoryBackend::new();
        let mut node = Node::new(NodeType::Function, "operand_rest");
        node.id = Uuid::from_u128(100);
        backend.insert_node(node.clone()).unwrap();
        let caller_cfg = build_cfg_for_function(language, &source, "operand_rest_relay").unwrap();
        let actual = caller_cfg
            .operands
            .formals
            .iter()
            .find(|f| f.kind == FormalKind::Positional(0))
            .unwrap()
            .value;
        let site = caller_cfg.operands.calls.iter().position(|c| matches!(caller_cfg.operands.expressions[c.callee.0 as usize].kind, ExpressionKind::Name(n) | ExpressionKind::Member(n) if caller_cfg.operands.operand_name(n) == Some("operand_rest"))).unwrap();
        let mut caller = Node::new(NodeType::Function, "operand_rest_relay");
        caller.id = Uuid::from_u128(101);
        backend.insert_node(caller.clone()).unwrap();
        let icfg = InterproceduralCFG::from_cfg_archive(
            &backend,
            HashMap::from([(node.id, cfg), (caller.id, caller_cfg)]),
        )
        .unwrap();
        let seed = OriginSeed {
            value: ValueRef {
                function: caller.id,
                expression: actual,
            },
            type_id: Some(Uuid::from_u128(1000)),
        };
        let result = OriginAnalysis::build(
            &icfg,
            &[seed],
            &[InvocationTarget {
                call: CallRef {
                    caller: caller.id,
                    site: CallSiteId(site as u32),
                },
                callee: node.id,
                receiver: ReceiverSupply::None,
            }],
            &[],
            OriginLimits::default(),
        );
        let origins = result.origins(ValueRef {
            function: node.id,
            expression: formal,
        });
        let actual: std::collections::BTreeSet<_> = outputs
            .into_iter()
            .flat_map(|expression| {
                result.origins(ValueRef {
                    function: node.id,
                    expression,
                })
            })
            .map(|o| result.seeds[o.0 as usize].type_id)
            .collect();
        if origins.is_empty()
            || origins
                .iter()
                .any(|o| result.seeds[o.0 as usize].type_id.is_some())
            || actual != [seed.type_id].into_iter().collect()
        {
            failures.push(format!(
                "{language}: invalid rest container/element flow: {result:#?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn callable_values_activate_native_invocations_across_tier1() {
    use crate::value_origins::CallableCandidate;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native_operand_cases.json"
    ))
    .unwrap();
    let mut failures = Vec::new();
    for case in cases.as_array().unwrap() {
        let language = case["language"].as_str().unwrap();
        let source = std::fs::read_to_string(root.join(case["file"].as_str().unwrap())).unwrap();
        for function in [
            "operand_callback",
            "operand_callable_field",
            "operand_callback_other",
            "operand_apply",
            "operand_partial_bind",
        ] {
            if !source.contains(function) {
                continue;
            }
            let memory = function == "operand_callable_field";
            let caller_cfg = build_cfg_for_function(language, &source, function).unwrap();
            let sink_cfg = build_cfg_for_function(language, &source, "operand_sink").unwrap();
            if caller_cfg.operands.formals.len() != if memory { 3 } else { 2 } {
                let tree =
                    crate::language_profile::parse_source(language, source.as_bytes()).unwrap();
                failures.push(format!(
                    "{language}: callback formals: {:#?}\n{}",
                    caller_cfg.operands,
                    tree.root_node().to_sexp()
                ));
                continue;
            }
            let callback = caller_cfg.operands.formals[if memory { 1 } else { 0 }].value;
            let actual = caller_cfg.operands.formals[if memory { 2 } else { 1 }].value;
            let box_value = caller_cfg.operands.formals[0].value;
            let formal = sink_cfg.operands.formals[0].value;
            let outputs: Vec<_> = caller_cfg
                .operands
                .returns
                .iter()
                .flat_map(|r| r.values.slice(&caller_cfg.operands.inputs).unwrap())
                .copied()
                .collect();
            let caller_outputs = !outputs.is_empty();
            let mut backend = MemoryBackend::new();
            let mut caller = Node::new(NodeType::Function, "operand_callback");
            caller.id = Uuid::from_u128(101);
            backend.insert_node(caller.clone()).unwrap();
            let mut sink = Node::new(NodeType::Function, "operand_sink");
            sink.id = Uuid::from_u128(102);
            backend.insert_node(sink.clone()).unwrap();
            let icfg = InterproceduralCFG::from_cfg_archive(
                &backend,
                HashMap::from([(caller.id, caller_cfg), (sink.id, sink_cfg)]),
            )
            .unwrap();
            let seed = OriginSeed {
                value: ValueRef {
                    function: caller.id,
                    expression: actual,
                },
                type_id: Some(Uuid::from_u128(1000)),
            };
            let candidate = CallableCandidate {
                value: ValueRef {
                    function: caller.id,
                    expression: callback,
                },
                callee: sink.id,
                receiver: ReceiverSupply::None,
                requirement: None,
            };
            let mut seeds = vec![seed];
            if memory {
                seeds.push(OriginSeed {
                    value: ValueRef {
                        function: caller.id,
                        expression: box_value,
                    },
                    type_id: Some(Uuid::from_u128(1001)),
                });
            }
            let result = OriginAnalysis::build_with_callables(
                &icfg,
                &seeds,
                &[],
                &[],
                &[candidate],
                OriginLimits::default(),
            );
            if function == "operand_callback_other" {
                assert!(
                    result.callable_targets.is_empty(),
                    "{language}: arbitrary member activated callable: {result:#?}"
                );
                continue;
            }
            let blocked = crate::value_origins::CallableCandidate {
                requirement: Some(crate::value_origins::OriginRequirement {
                    value: seed.value,
                    type_id: Uuid::from_u128(9999),
                }),
                ..candidate
            };
            let blocked_result = OriginAnalysis::build_with_callables(
                &icfg,
                &seeds,
                &[],
                &[],
                &[blocked],
                OriginLimits::default(),
            );
            assert!(
                blocked_result.callable_targets.is_empty(),
                "{language}: unsatisfied canonical requirement activated a callable"
            );
            if matches!(function, "operand_apply" | "operand_partial_bind") {
                assert!(
                    !result.callable_targets.is_empty(),
                    "{language}: lost conservative callable target"
                );
                assert!(
                    result.diagnostics.iter().any(|d| matches!(
                        d,
                        crate::value_origins::OriginDiagnostic::UnsupportedCallableArguments(_)
                    )),
                    "{language}: unsupported expanded arguments must remain explicit: {result:#?}"
                );
                continue;
            }
            let reached = result
                .origins(ValueRef {
                    function: sink.id,
                    expression: formal,
                })
                .iter()
                .any(|o| result.seeds[o.0 as usize].type_id == seed.type_id);
            let returned = outputs.into_iter().any(|expression| {
                result
                    .origins(ValueRef {
                        function: caller.id,
                        expression,
                    })
                    .iter()
                    .any(|o| result.seeds[o.0 as usize].type_id == seed.type_id)
            });
            if result.callable_targets.is_empty()
                || !reached
                || (language != "bash" && (!caller_outputs || !returned))
            {
                let tree =
                    crate::language_profile::parse_source(language, source.as_bytes()).unwrap();
                failures.push(format!(
                    "{language}: callable target/argument/return: {result:#?}\n{:#?}\n{}",
                    icfg.get_cfg(caller.id).unwrap().operands,
                    tree.root_node().to_sexp()
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn native_bound_callbacks_keep_receiver_and_argument_origins_separate() {
    use crate::value_origins::CallableCandidate;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native_operand_cases.json"
    ))
    .unwrap();
    let mut failures = Vec::new();
    for case in cases.as_array().unwrap() {
        let language = case["language"].as_str().unwrap();
        let source = std::fs::read_to_string(root.join(case["file"].as_str().unwrap())).unwrap();
        let applicable = !matches!(language, "c" | "puppet" | "bash" | "elixir");
        assert_eq!(
            source.contains("operand_bound_target"),
            applicable,
            "{language}: bound fixture coverage"
        );
        if !applicable {
            continue;
        }
        let caller_cfg = build_cfg_for_function(language, &source, "operand_bound").unwrap();
        let callee_cfg = build_cfg_for_function(
            language,
            &source,
            if language == "lua" {
                "OperandBound:operand_bound_target"
            } else {
                "operand_bound_target"
            },
        )
        .unwrap();
        let receiver = callee_cfg
            .operands
            .formals
            .iter()
            .find(|f| {
                f.kind == FormalKind::Receiver
                    || callee_cfg.operands.operand_name(f.name) == Some("self")
            })
            .unwrap()
            .value;
        let argument = callee_cfg.operands.formals.last().unwrap().value;
        let outputs: Vec<_> = caller_cfg
            .operands
            .returns
            .iter()
            .flat_map(|r| r.values.slice(&caller_cfg.operands.inputs).unwrap())
            .copied()
            .collect();
        assert_eq!(caller_cfg.operands.formals.len(), 3, "{language}");
        let callback = caller_cfg.operands.formals[0].value;
        let bound = caller_cfg.operands.formals[1].value;
        let actual = caller_cfg.operands.formals[2].value;
        let mut backend = MemoryBackend::new();
        let mut caller = Node::new(NodeType::Function, "operand_bound");
        caller.id = Uuid::from_u128(100);
        backend.insert_node(caller.clone()).unwrap();
        let mut callee = Node::new(NodeType::Function, "operand_bound_target");
        callee.id = Uuid::from_u128(101);
        backend.insert_node(callee.clone()).unwrap();
        let icfg = InterproceduralCFG::from_cfg_archive(
            &backend,
            HashMap::from([(caller.id, caller_cfg), (callee.id, callee_cfg)]),
        )
        .unwrap();
        let seeds = [(bound, 2000), (actual, 1000)].map(|(expression, id)| OriginSeed {
            value: ValueRef {
                function: caller.id,
                expression,
            },
            type_id: Some(Uuid::from_u128(id)),
        });
        let candidate = CallableCandidate {
            value: ValueRef {
                function: caller.id,
                expression: callback,
            },
            callee: callee.id,
            receiver: ReceiverSupply::BoundValue(ValueRef {
                function: caller.id,
                expression: bound,
            }),
            requirement: None,
        };
        let result = OriginAnalysis::build_with_callables(
            &icfg,
            &seeds,
            &[],
            &[],
            &[candidate],
            OriginLimits::default(),
        );
        let types = |function, expression| -> std::collections::BTreeSet<_> {
            result
                .origins(ValueRef {
                    function,
                    expression,
                })
                .iter()
                .map(|o| result.seeds[o.0 as usize].type_id)
                .collect()
        };
        if result.callable_targets.is_empty()
            || types(callee.id, receiver) != [seeds[0].type_id].into_iter().collect()
            || types(callee.id, argument) != [seeds[1].type_id].into_iter().collect()
            || !outputs.into_iter().all(|expression| {
                types(caller.id, expression) == [seeds[1].type_id].into_iter().collect()
            })
        {
            failures.push(format!(
                "{language}: bound receiver/argument/return mismatch: {result:#?}\n{:#?}",
                icfg.get_cfg(callee.id).unwrap().operands
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
