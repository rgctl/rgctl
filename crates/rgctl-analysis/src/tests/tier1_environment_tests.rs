//! Public environment APIs qualified against canonical language fixture sources.
use crate::call_bindings::ValueRef;
use crate::cfg_builder::ParsedSourceFile;
use crate::environment::*;
use crate::interprocedural_cfg::InterproceduralCFG;
use crate::operands::*;
use crate::value_origins::*;
use rgctl_graph::backend::{GraphBackend, MemoryBackend};
use rgctl_graph::schema::{Node, NodeType};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use uuid::Uuid;
fn environment_cases() -> Vec<serde_json::Value> {
    serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native_environment_cases.json"
    ))
    .unwrap()
}
fn environment_source(case: &serde_json::Value) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(case["file"].as_str().unwrap()),
    )
    .unwrap()
}
#[test]
fn environment_inventory_covers_all_procedural_tier1_languages() {
    let ordinary: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native_operand_cases.json"
    ))
    .unwrap();
    assert_eq!(
        environment_cases()
            .iter()
            .map(|c| c["language"].as_str().unwrap().to_owned())
            .collect::<BTreeSet<_>>(),
        ordinary
            .iter()
            .map(|c| c["language"].as_str().unwrap().to_owned())
            .collect()
    );
}
#[test]
fn native_shared_declarations_reach_readers_across_tier1() {
    let mut failures = Vec::new();
    for case in environment_cases() {
        if case["shared_mode"] == "closure_only" {
            continue;
        }
        let language = case["language"].as_str().unwrap();
        let source = environment_source(&case);
        let parsed = ParsedSourceFile::parse(language, source.as_bytes()).unwrap();
        let module = Uuid::from_u128(1000);
        let reader = Uuid::from_u128(1001);
        let init = Uuid::from_u128(1002);
        let mut cfgs = HashMap::from([
            (
                module,
                parsed
                    .build_module_cfg(language, source.as_bytes())
                    .unwrap(),
            ),
            (
                reader,
                parsed
                    .build_cfg(language, source.as_bytes(), "operand_environment_read")
                    .unwrap(),
            ),
        ]);
        let owner = if language == "java" {
            cfgs.insert(
                init,
                parsed
                    .build_cfg(language, source.as_bytes(), "<clinit>")
                    .unwrap(),
            );
            init
        } else {
            module
        };
        let procedures: Vec<_> = cfgs
            .iter()
            .map(|(&id, cfg)| EnvironmentProcedure {
                id,
                operands: &cfg.operands,
            })
            .collect();
        let facts = parsed
            .environment_facts(
                language,
                source.as_bytes(),
                module,
                &procedures,
                EnvironmentLimits::default(),
            )
            .unwrap();
        let seed = cfgs[&owner]
            .operands
            .expressions
            .iter()
            .enumerate()
            .find(|(_, e)| {
                e.span
                    .is_some_and(|s| source.get(s.start as usize..s.end as usize) == Some("7"))
            })
            .map(|(i, _)| OriginSeed {
                value: ValueRef {
                    function: owner,
                    expression: ExpressionId(i as u32),
                },
                type_id: Some(Uuid::from_u128(2000)),
            });
        let Some(seed) = seed else {
            failures.push(format!(
                "{language}: missing producer literal: {:#?}\n{}",
                cfgs[&owner].operands,
                parsed.tree().root_node().to_sexp()
            ));
            continue;
        };
        let mut backend = MemoryBackend::new();
        for &id in cfgs.keys() {
            let mut node = Node::new(NodeType::Function, "environment_fixture");
            node.id = id;
            backend.insert_node(node).unwrap();
        }
        let outputs: Vec<_> = cfgs[&reader]
            .operands
            .returns
            .iter()
            .flat_map(|r| r.values.slice(&cfgs[&reader].operands.inputs).unwrap())
            .copied()
            .collect();
        let names:Vec<_>=cfgs[&reader].operands.expressions.iter().enumerate().filter(|(_,e)|matches!(e.kind,ExpressionKind::Name(n) if cfgs[&reader].operands.operand_name(n).is_some_and(|s|s.ends_with("selected")))).map(|(i,_)|ExpressionId(i as u32)).collect();
        let icfg = InterproceduralCFG::from_cfg_archive(&backend, cfgs).unwrap();
        let result = OriginAnalysis::build_with_environment(
            &icfg,
            OriginInputs {
                seeds: &[seed],
                ..OriginInputs::default()
            },
            &facts,
            OriginLimits::default(),
        );
        let reached = if language == "bash" { &names } else { &outputs };
        let good = !reached.is_empty()
            && reached.iter().any(|&expression| {
                result
                    .origins(ValueRef {
                        function: reader,
                        expression,
                    })
                    .iter()
                    .any(|id| result.seeds[id.0 as usize].type_id == seed.type_id)
            });
        if !good {
            failures.push(format!(
                "{language}: shared cell lost: {facts:#?}\n{result:#?}\n{:#?}\n{}",
                icfg.get_cfg(reader).unwrap().operands,
                parsed.tree().root_node().to_sexp()
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn native_captures_link_owning_formals_to_separate_bodies_across_tier1() {
    let mut failures = Vec::new();
    for case in environment_cases().into_iter().flat_map(|case| {
        let mut variants = vec![case.clone()];
        if case["blocked_capture_kind"].is_string() {
            let mut blocked = case;
            blocked["capture_kind"] = blocked["blocked_capture_kind"].clone();
            blocked["blocked"] = true.into();
            variants.push(blocked);
        }
        variants
    }) {
        let Some(kind) = case["capture_kind"].as_str() else {
            continue;
        };
        let language = case["language"].as_str().unwrap();
        let source = environment_source(&case);
        let parsed = ParsedSourceFile::parse(language, source.as_bytes()).unwrap();
        let outer = parsed
            .build_cfg(
                language,
                source.as_bytes(),
                if case["blocked"] == true {
                    "operand_environment_no_capture"
                } else {
                    "operand_environment_capture"
                },
            )
            .unwrap();
        let outer_span = outer.operands.span.unwrap();
        let mut stack = vec![parsed.tree().root_node()];
        let mut literal = None;
        while let Some(node) = stack.pop() {
            if node.kind() == kind
                && node.start_byte() > outer_span.start as usize
                && node.end_byte() <= outer_span.end as usize
            {
                literal = Some(node);
                break;
            }
            let mut cursor = node.walk();
            stack.extend(node.named_children(&mut cursor));
        }
        let Some(literal) = literal else {
            failures.push(format!(
                "{language}: missing capture kind {kind}\n{}",
                parsed.tree().root_node().to_sexp()
            ));
            continue;
        };
        let body = parsed.build_cfg_for_byte_range(
            language,
            source.as_bytes(),
            "environment_literal",
            literal.start_byte(),
            literal.end_byte(),
        );
        let Ok(body) = body else {
            failures.push(format!(
                "{language}: native body: {body:?}\n{}",
                literal.to_sexp()
            ));
            continue;
        };
        if body.operands.span
            != Some(OperandSpan {
                start: literal.start_byte() as u32,
                end: literal.end_byte() as u32,
            })
        {
            failures.push(format!(
                "{language}: sought literal fell back to enclosing function"
            ));
            continue;
        }
        let outer_id = Uuid::from_u128(3001);
        let body_id = Uuid::from_u128(3002);
        let module = Uuid::from_u128(3000);
        let formals = &outer.operands.formals;
        let seed = OriginSeed {
            value: ValueRef {
                function: outer_id,
                expression: formals.last().unwrap().value,
            },
            type_id: Some(Uuid::from_u128(4000)),
        };
        let refs:Vec<_>=body.operands.expressions.iter().enumerate().filter(|(_,e)|matches!(e.kind,ExpressionKind::Name(n) if body.operands.operand_name(n)==Some("selected"))).map(|(i,_)|ExpressionId(i as u32)).collect();
        let facts = parsed
            .environment_facts(
                language,
                source.as_bytes(),
                module,
                &[
                    EnvironmentProcedure {
                        id: outer_id,
                        operands: &outer.operands,
                    },
                    EnvironmentProcedure {
                        id: body_id,
                        operands: &body.operands,
                    },
                ],
                EnvironmentLimits::default(),
            )
            .unwrap();
        let mut backend = MemoryBackend::new();
        for id in [outer_id, body_id] {
            let mut node = Node::new(NodeType::Function, "capture_fixture");
            node.id = id;
            backend.insert_node(node).unwrap();
        }
        let icfg = InterproceduralCFG::from_cfg_archive(
            &backend,
            HashMap::from([(outer_id, outer), (body_id, body)]),
        )
        .unwrap();
        let result = OriginAnalysis::build_with_environment(
            &icfg,
            OriginInputs {
                seeds: &[seed],
                ..OriginInputs::default()
            },
            &facts,
            OriginLimits::default(),
        );
        let reached = refs.iter().any(|&expression| {
            result
                .origins(ValueRef {
                    function: body_id,
                    expression,
                })
                .iter()
                .any(|id| result.seeds[id.0 as usize].type_id == seed.type_id)
        });
        let callable_produced = result.callable_values.iter().any(|v| {
            result.seeds[v.origin.0 as usize].value.function == outer_id && v.callee == body_id
        });
        let invoked = result
            .callable_targets
            .iter()
            .any(|t| t.target.call.caller == outer_id && t.target.callee == body_id);
        let returned = icfg
            .get_cfg(outer_id)
            .unwrap()
            .operands
            .returns
            .iter()
            .flat_map(|ret| {
                ret.values
                    .slice(&icfg.get_cfg(outer_id).unwrap().operands.inputs)
                    .unwrap()
            })
            .copied()
            .any(|expression| {
                result
                    .origins(ValueRef {
                        function: outer_id,
                        expression,
                    })
                    .iter()
                    .any(|id| result.seeds[id.0 as usize].type_id == seed.type_id)
            });
        if refs.is_empty()
            || reached == (case["blocked"] == true)
            || (case["blocked"] != true && !callable_produced)
            || (case["blocked"] != true && language != "puppet" && (!invoked || !returned))
            || (case["blocked"] != true
                && !facts
                    .callables
                    .iter()
                    .any(|c| c.value.function == outer_id && c.callee == body_id))
        {
            failures.push(format!(
                "{language}: capture/body identity lost: {facts:#?}\n{result:#?}\n{:#?}\n{}",
                icfg.get_cfg(body_id).unwrap().operands,
                literal.to_sexp()
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
