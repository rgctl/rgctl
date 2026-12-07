//! Regression controls for the receiver fixes brought in by PR #273 remediation.
use rgctl_analysis::{
    call_bindings::{CallRef, InvocationTarget, ReceiverSupply, ValueRef},
    cfg_builder::build_cfg_for_function,
    context_receivers::ContextReceiverProgram,
    interprocedural_cfg::InterproceduralCFG,
    operands::{CallSiteId, ExpressionKind, InvocationKind},
    receiver_closure::ResolvedConstruction,
    receiver_program::{ReceiverProgramInputs, closed_program_receivers},
    value_origins::OriginLimits,
};
use rgctl_graph::{
    backend::{GraphBackend, MemoryBackend},
    schema::{Node, NodeType},
};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

struct ReceiverValidationFixture {
    icfg: InterproceduralCFG,
    functions: Vec<Uuid>,
    roots: Vec<ResolvedConstruction>,
    targets: Vec<InvocationTarget>,
    ids: HashMap<String, Uuid>,
}

fn receiver_validation_fixture(source: &str, names: &[&str]) -> ReceiverValidationFixture {
    let ids: HashMap<String, Uuid> = names
        .iter()
        .enumerate()
        .map(|(index, name)| ((*name).to_owned(), Uuid::from_u128(index as u128 + 1)))
        .collect();
    let mut graph = MemoryBackend::new();
    let mut cfgs = HashMap::new();
    for &name in names {
        let id = ids[name];
        let mut node = Node::new(NodeType::Function, name);
        node.id = id;
        graph.insert_node(node).unwrap();
        cfgs.insert(
            id,
            build_cfg_for_function("typescript", source, name).unwrap(),
        );
    }
    let mut roots = Vec::new();
    let mut targets = Vec::new();
    for (&function, cfg) in &cfgs {
        for (index, call) in cfg.operands.calls.iter().enumerate() {
            let label = match cfg.operands.expressions[call.callee.0 as usize].kind {
                ExpressionKind::Name(name) | ExpressionKind::Member(name) => {
                    cfg.operands.operand_name(name)
                }
                _ => None,
            };
            if call.kind == InvocationKind::Construction {
                if let Some(label @ ("W" | "X")) = label {
                    roots.push(ResolvedConstruction {
                        value: ValueRef {
                            function,
                            expression: call.result,
                        },
                        type_id: Uuid::from_u128(if label == "W" { 101 } else { 102 }),
                    });
                }
            } else if let Some(&callee) = label.and_then(|label| ids.get(label)) {
                targets.push(InvocationTarget {
                    call: CallRef {
                        caller: function,
                        site: CallSiteId(index as u32),
                    },
                    callee,
                    receiver: ReceiverSupply::None,
                });
            }
        }
    }
    let functions = names.iter().map(|name| ids[*name]).collect();
    let icfg = InterproceduralCFG::from_cfg_archive(&graph, cfgs).unwrap();
    ReceiverValidationFixture {
        icfg,
        functions,
        roots,
        targets,
        ids,
    }
}

fn context_validation_program(fixture: &ReceiverValidationFixture) -> ContextReceiverProgram {
    ContextReceiverProgram::build(
        &fixture.icfg,
        &fixture.functions,
        &fixture.roots,
        &fixture.targets,
        OriginLimits::default(),
    )
}

#[test]
fn context_closure_mutation_declines_a_proof_while_the_unmodified_local_qualifies() {
    for (source, expected) in [
        (
            "function exercise(){let value=new W();value.execute();}",
            true,
        ),
        (
            "function exercise(){let value=new W();const mutate=()=>{value=new X();};mutate();value.execute();}",
            false,
        ),
    ] {
        let fixture = receiver_validation_fixture(source, &["exercise"]);
        let result = context_validation_program(&fixture).receivers(
            &fixture.icfg,
            fixture.ids["exercise"],
            &[],
            4096,
        );
        assert_eq!(!result.is_empty(), expected, "{source}");
        if expected {
            assert_eq!(result[0].types, vec![Uuid::from_u128(101)]);
        }
    }
}

#[test]
fn context_self_recursive_actual_arguments_pop_the_invocation_frame() {
    let fixture = receiver_validation_fixture(
        "function consume(value,again){if(again){consume(value,false);}return value.execute();}function entry(){consume(new W(),true);}",
        &["consume", "entry"],
    );
    let outer = *fixture
        .targets
        .iter()
        .find(|target| target.call.caller == fixture.ids["entry"])
        .unwrap();
    let recursive = *fixture
        .targets
        .iter()
        .find(|target| target.call.caller == fixture.ids["consume"])
        .unwrap();
    let result = context_validation_program(&fixture).receivers(
        &fixture.icfg,
        fixture.ids["consume"],
        &[outer, recursive],
        4096,
    );
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].types, vec![Uuid::from_u128(101)]);
}

#[test]
fn context_diamond_producers_fit_a_linear_budget_on_a_small_stack() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let mut source = String::from(
                "function exercise(flag){const a=new W();const b=new X();const v0=flag?a:b;",
            );
            for level in 1..=20 {
                source.push_str(&format!(
                    "const v{level}=flag?v{}:v{};",
                    level - 1,
                    level - 1
                ));
            }
            source.push_str("v20.execute();}");
            let fixture = receiver_validation_fixture(&source, &["exercise"]);
            let result = context_validation_program(&fixture).receivers(
                &fixture.icfg,
                fixture.ids["exercise"],
                &[],
                4096,
            );
            assert_eq!(result.len(), 1);
            assert_eq!(
                result[0].types,
                vec![Uuid::from_u128(101), Uuid::from_u128(102)]
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn context_input_permutations_and_duplicates_preserve_the_same_proof_under_limits() {
    let fixture = receiver_validation_fixture(
        "function consume(value){return value.execute();}function entry(){consume(new W());}",
        &["consume", "entry"],
    );
    let limits = OriginLimits {
        max_functions: 2,
        max_targets: 1,
        max_facts: 100,
        max_transfers: 100,
        ..Default::default()
    };
    let program = ContextReceiverProgram::build(
        &fixture.icfg,
        &fixture.functions,
        &fixture.roots,
        &fixture.targets,
        limits,
    );
    let mut functions = fixture.functions.clone();
    functions.reverse();
    functions.extend(fixture.functions.iter().copied());
    let mut targets = fixture.targets.clone();
    targets.reverse();
    targets.extend(fixture.targets.iter().copied());
    let permuted =
        ContextReceiverProgram::build(&fixture.icfg, &functions, &fixture.roots, &targets, limits);
    assert!(!program.limited && !permuted.limited);
    let context = [fixture.targets[0]];
    let expected = program.receivers(&fixture.icfg, fixture.ids["consume"], &context, 4096);
    let actual = permuted.receivers(&fixture.icfg, fixture.ids["consume"], &context, 4096);
    assert_eq!(expected.len(), 1);
    assert_eq!(
        serde_json::to_value(actual).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
}

#[test]
fn context_callee_present_in_cfg_storage_must_also_belong_to_the_inventory() {
    let fixture = receiver_validation_fixture(
        "function produce(){return new W();}function entry(){const value=produce();value.execute();}",
        &["produce", "entry"],
    );
    let positive = context_validation_program(&fixture).receivers(
        &fixture.icfg,
        fixture.ids["entry"],
        &[],
        4096,
    );
    assert_eq!(positive.len(), 1);
    let program = ContextReceiverProgram::build(
        &fixture.icfg,
        &[fixture.ids["entry"]],
        &fixture.roots,
        &fixture.targets,
        OriginLimits::default(),
    );
    assert!(
        program
            .receivers(&fixture.icfg, fixture.ids["entry"], &[], 4096)
            .is_empty()
    );
}

#[test]
fn program_multi_target_results_require_a_scalar_return_from_every_target() {
    let fixture = receiver_validation_fixture(
        "function produce(){return new W();}function empty(){}function entry(){const value=choose();value.execute();}",
        &["produce", "empty", "entry"],
    );
    let entry = fixture.ids["entry"];
    let cfg = &fixture.icfg.function_cfgs[&entry];
    let site = cfg
        .operands
        .calls
        .iter()
        .position(
            |call| match cfg.operands.expressions[call.callee.0 as usize].kind {
                ExpressionKind::Name(name) => cfg.operands.operand_name(name) == Some("choose"),
                _ => false,
            },
        )
        .unwrap();
    let target = |callee| InvocationTarget {
        call: CallRef {
            caller: entry,
            site: CallSiteId(site as u32),
        },
        callee,
        receiver: ReceiverSupply::None,
    };
    let targets = [target(fixture.ids["produce"]), target(fixture.ids["empty"])];
    for count in [1, 2] {
        let result = closed_program_receivers(
            &fixture.icfg,
            ReceiverProgramInputs {
                functions: &fixture.functions,
                roots: &fixture.roots,
                targets: &targets[..count],
                closed_formals: &HashSet::new(),
            },
            OriginLimits::default(),
        );
        assert!(!result.limited);
        assert_eq!(result.receivers.len(), if count == 1 { 1 } else { 0 });
        if count == 1 {
            assert_eq!(result.receivers[0].types, vec![Uuid::from_u128(101)]);
        }
    }
}

#[test]
fn go_embedded_interface_calls_retain_the_canonical_source_contract() {
    use rgctl_extraction::{Extractor, GraphBuilder};
    use rgctl_graph::schema::EdgeType;
    use std::{path::Path, sync::Arc};
    let source = b"package sample\ntype Base interface { Run() int }\ntype Child interface { Base }\nfunc invoke(value Child) int { return value.Run() }\n";
    let extractor =
        Extractor::new(Arc::new(rgctl_languages::default_registry())).with_repo_root("/repo");
    let file = extractor
        .extract_file_with_source(Path::new("/repo/contracts.go"), source.to_vec())
        .unwrap();
    let mut builder = GraphBuilder::new();
    extractor.populate_graph(&[file], &mut builder).unwrap();
    let (nodes, edges) = builder.into_graph();
    let declarations: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "Run")
        .collect();
    assert_eq!(
        declarations.len(),
        1,
        "do not manufacture promoted method declarations"
    );
    let declared = declarations[0];
    assert_eq!(declared.qualified_name.as_deref(), Some("Base.Run"));
    let caller = nodes
        .iter()
        .find(|node| node.node_type == NodeType::Function && node.name.as_str() == "invoke")
        .unwrap();
    let actual: HashSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(actual, HashSet::from([declared.id]));
    let base = nodes
        .iter()
        .find(|node| node.node_type == NodeType::Interface && node.name.as_str() == "Base")
        .unwrap();
    let child = nodes
        .iter()
        .find(|node| node.node_type == NodeType::Interface && node.name.as_str() == "Child")
        .unwrap();
    assert!(edges.iter().any(|edge| edge.edge_type == EdgeType::Extends
        && edge.from == child.id
        && edge.to == base.id));
}

#[test]
fn context_roots_must_be_exact_constructions_not_arbitrary_receiver_values() {
    for source in [
        "function exercise(){const value=external();value.execute();}",
        "function exercise(value){value.execute();}",
    ] {
        let mut fixture = receiver_validation_fixture(source, &["exercise"]);
        let function = fixture.ids["exercise"];
        let receiver = fixture.icfg.function_cfgs[&function]
            .operands
            .calls
            .iter()
            .find_map(|call| call.receiver)
            .unwrap();
        fixture.roots = vec![ResolvedConstruction {
            value: ValueRef {
                function,
                expression: receiver,
            },
            type_id: Uuid::from_u128(101),
        }];
        assert!(
            context_validation_program(&fixture)
                .receivers(&fixture.icfg, function, &[], 4096)
                .is_empty(),
            "{source}"
        );
    }
}

#[test]
fn context_factory_results_are_not_construction_roots() {
    let mut fixture = receiver_validation_fixture(
        "function exercise(){const value=external();value.execute();}",
        &["exercise"],
    );
    let function = fixture.ids["exercise"];
    let result = fixture.icfg.function_cfgs[&function].operands.calls[0].result;
    fixture.roots = vec![ResolvedConstruction {
        value: ValueRef {
            function,
            expression: result,
        },
        type_id: Uuid::from_u128(101),
    }];
    assert!(
        context_validation_program(&fixture)
            .receivers(&fixture.icfg, function, &[], 4096)
            .is_empty()
    );
}

#[test]
fn context_roots_outside_the_selected_inventory_cannot_qualify_receivers() {
    let fixture =
        receiver_validation_fixture("function exercise(){new W().execute();}", &["exercise"]);
    let function = fixture.ids["exercise"];
    assert_eq!(
        context_validation_program(&fixture)
            .receivers(&fixture.icfg, function, &[], 4096)
            .len(),
        1
    );
    let program = ContextReceiverProgram::build(
        &fixture.icfg,
        &[],
        &fixture.roots,
        &[],
        OriginLimits::default(),
    );
    assert!(
        program
            .receivers(&fixture.icfg, function, &[], 4096)
            .is_empty()
    );
}

fn receiver_budget_program_result(
    fixture: &ReceiverValidationFixture,
    max_steps: usize,
) -> rgctl_analysis::receiver_program::ReceiverProgramResult {
    closed_program_receivers(
        &fixture.icfg,
        ReceiverProgramInputs {
            functions: &fixture.functions,
            roots: &fixture.roots,
            targets: &fixture.targets,
            closed_formals: &HashSet::new(),
        },
        OriginLimits {
            max_steps,
            ..Default::default()
        },
    )
}

#[test]
fn context_budget_exactly_sufficient_preserves_the_completed_proof() {
    // A receiver that is itself an allocation root needs one producer visit.
    let fixture =
        receiver_validation_fixture("function exercise(){new W().execute();}", &["exercise"]);
    let program = context_validation_program(&fixture);
    let function = fixture.ids["exercise"];
    assert!(
        program
            .receivers(&fixture.icfg, function, &[], 0)
            .is_empty()
    );
    let result = program.receivers(&fixture.icfg, function, &[], 1);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].types, vec![Uuid::from_u128(101)]);
    assert_eq!(result[0].allocations, vec![fixture.roots[0].value]);
}

#[test]
fn program_budget_exactly_sufficient_is_not_reported_as_exhaustion() {
    let fixture =
        receiver_validation_fixture("function exercise(){new W().execute();}", &["exercise"]);
    let short = receiver_budget_program_result(&fixture, 0);
    assert!(short.limited && short.receivers.is_empty());
    let exact = receiver_budget_program_result(&fixture, 1);
    assert!(!exact.limited, "{exact:?}");
    assert_eq!(exact.receivers.len(), 1);
    assert_eq!(exact.receivers[0].types, vec![Uuid::from_u128(101)]);
    assert_eq!(exact.receivers[0].allocations, vec![fixture.roots[0].value]);
}

#[test]
fn context_budget_overrun_discards_earlier_proofs_but_exact_completion_keeps_both() {
    // Distinct allocation roots each require a separate producer visit.
    let fixture = receiver_validation_fixture(
        "function exercise(){new W().execute();new X().execute();}",
        &["exercise"],
    );
    let program = context_validation_program(&fixture);
    let function = fixture.ids["exercise"];
    assert_eq!(program.receivers(&fixture.icfg, function, &[], 3).len(), 2);
    assert!(
        program
            .receivers(&fixture.icfg, function, &[], 1)
            .is_empty()
    );
    let exact = program.receivers(&fixture.icfg, function, &[], 2);
    assert_eq!(exact.len(), 2);
    let types: HashSet<_> = exact.iter().flat_map(|r| r.types.iter().copied()).collect();
    assert_eq!(
        types,
        HashSet::from([Uuid::from_u128(101), Uuid::from_u128(102)])
    );
}

#[test]
fn program_budget_overrun_discards_earlier_proofs_but_exact_completion_keeps_both() {
    let fixture = receiver_validation_fixture(
        "function exercise(){new W().execute();new X().execute();}",
        &["exercise"],
    );
    assert_eq!(
        receiver_budget_program_result(&fixture, 3).receivers.len(),
        2
    );
    let short = receiver_budget_program_result(&fixture, 1);
    assert!(short.limited && short.receivers.is_empty());
    let exact = receiver_budget_program_result(&fixture, 2);
    assert!(!exact.limited, "{exact:?}");
    assert_eq!(exact.receivers.len(), 2);
    let types: HashSet<_> = exact
        .receivers
        .iter()
        .flat_map(|r| r.types.iter().copied())
        .collect();
    assert_eq!(
        types,
        HashSet::from([Uuid::from_u128(101), Uuid::from_u128(102)])
    );
}

#[test]
fn context_budget_a_final_unresolved_receiver_does_not_erase_a_completed_proof() {
    let fixture = receiver_validation_fixture(
        "function exercise(){new W().execute();external().execute();}",
        &["exercise"],
    );
    let result = context_validation_program(&fixture).receivers(
        &fixture.icfg,
        fixture.ids["exercise"],
        &[],
        2,
    );
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].types, vec![Uuid::from_u128(101)]);
}

#[test]
fn program_budget_a_final_unresolved_receiver_is_not_an_overrun() {
    let fixture = receiver_validation_fixture(
        "function exercise(){new W().execute();external().execute();}",
        &["exercise"],
    );
    let result = receiver_budget_program_result(&fixture, 2);
    assert!(!result.limited, "{result:?}");
    assert_eq!(result.receivers.len(), 1);
    assert_eq!(result.receivers[0].types, vec![Uuid::from_u128(101)]);
}

#[test]
fn program_budget_zero_is_sufficient_when_there_are_no_receiver_queries() {
    let fixture = receiver_validation_fixture("function exercise(){external();}", &["exercise"]);
    let result = receiver_budget_program_result(&fixture, 0);
    assert!(!result.limited, "{result:?}");
    assert!(result.receivers.is_empty());
}
