//! Durable checks for native adapter facts consumed by environment analysis.
//! The adapter comes from the same registry used by the graph acceptance tests.
use super::acceptance_registry;
use rgctl_analysis::{
    ParsedSourceFile,
    call_bindings::ValueRef,
    cfg::ControlFlowGraph,
    environment::{
        EnvironmentDiagnostic, EnvironmentFacts, EnvironmentLimits, EnvironmentProcedure,
        EnvironmentTransfer,
    },
    operands::OperandSpan,
};
use std::{collections::HashMap, path::Path};
use uuid::Uuid;

struct PreparedEnvironment {
    source: &'static str,
    cfgs: HashMap<Uuid, ControlFlowGraph>,
    ids: HashMap<String, Uuid>,
    facts: EnvironmentFacts,
}

impl PreparedEnvironment {
    fn new(
        file: &str,
        source: &'static str,
        functions: &[&str],
        literals: &[(&str, &str)],
    ) -> Self {
        let plugin = acceptance_registry()
            .get_plugin_for_file_with_source(Path::new(file), source.as_bytes())
            .unwrap();
        let language = plugin.language_id();
        let semantics = plugin.semantics().expect("selected native adapter");
        let parsed =
            ParsedSourceFile::parse_with_semantics(language, source.as_bytes(), semantics).unwrap();
        assert!(std::ptr::eq(parsed.semantics().unwrap(), semantics));
        assert!(
            !parsed.tree().root_node().has_error(),
            "invalid environment fixture"
        );
        let module = Uuid::from_u128(1);
        let mut cfgs = HashMap::from([(
            module,
            parsed
                .build_module_cfg(language, source.as_bytes())
                .unwrap(),
        )]);
        let mut ids = HashMap::from([("module".to_owned(), module)]);
        for &name in functions {
            let id = Uuid::from_u128(ids.len() as u128 + 1);
            let cfg = parsed.build_cfg(language, source.as_bytes(), name).unwrap();
            assert!(
                cfg.operands.span.is_some(),
                "prepared function needs its native body span"
            );
            cfgs.insert(id, cfg);
            assert!(ids.insert(name.to_owned(), id).is_none());
        }
        for &(label, text) in literals {
            let start = source.find(text).expect("literal source marker");
            let end = start + text.len();
            let cfg = parsed
                .build_cfg_for_byte_range(
                    language,
                    source.as_bytes(),
                    "$lambda$acceptance",
                    start,
                    end,
                )
                .unwrap();
            assert_eq!(
                cfg.operands.span,
                Some(OperandSpan {
                    start: start as u32,
                    end: end as u32
                })
            );
            let id = Uuid::from_u128(ids.len() as u128 + 1);
            cfgs.insert(id, cfg);
            assert!(ids.insert(label.to_owned(), id).is_none());
        }
        let mut procedures: Vec<_> = cfgs
            .iter()
            .map(|(&id, cfg)| EnvironmentProcedure {
                id,
                operands: &cfg.operands,
            })
            .collect();
        procedures.sort_by_key(|procedure| procedure.id);
        let facts = parsed
            .environment_facts(
                language,
                source.as_bytes(),
                module,
                &procedures,
                EnvironmentLimits::default(),
            )
            .unwrap();
        assert!(
            !facts
                .diagnostics
                .iter()
                .any(|diagnostic| matches!(diagnostic, EnvironmentDiagnostic::LimitReached)),
            "fixture coverage was truncated"
        );
        Self {
            source,
            cfgs,
            ids,
            facts,
        }
    }

    fn at(&self, anchor: &str, text: &str) -> OperandSpan {
        let owner = self.source.find(anchor).expect("source anchor");
        let start = owner + self.source[owner..].find(text).expect("source expression");
        OperandSpan {
            start: start as u32,
            end: (start + text.len()) as u32,
        }
    }

    fn span(&self, value: ValueRef) -> Option<OperandSpan> {
        self.cfgs[&value.function]
            .operands
            .expressions
            .get(value.expression.0 as usize)
            .and_then(|expression| expression.span)
    }

    fn link(
        &self,
        from: (&str, OperandSpan),
        to: (&str, OperandSpan),
    ) -> Option<&EnvironmentTransfer> {
        self.facts.transfers.iter().find(|transfer| {
            transfer.from.function == self.ids[from.0]
                && self.span(transfer.from) == Some(from.1)
                && transfer.to.function == self.ids[to.0]
                && self.span(transfer.to) == Some(to.1)
        })
    }

    fn require_link(
        &self,
        from: (&str, OperandSpan),
        to: (&str, OperandSpan),
        binding: (&str, OperandSpan),
    ) {
        let link = self.link(from, to).unwrap_or_else(|| {
            panic!(
                "missing source-qualified transfer {from:?} -> {to:?}: {:?}",
                self.facts
            )
        });
        assert_eq!(
            link.binding.owner, self.ids[binding.0],
            "wrong owning environment cell"
        );
        assert_eq!(
            link.binding.declaration, binding.1,
            "wrong declaration identity"
        );
    }

    fn require_unknown_binding(&self, owner: &str, declaration: OperandSpan) {
        assert!(
            self.facts
                .diagnostics
                .iter()
                .any(|diagnostic| matches!(diagnostic,
            EnvironmentDiagnostic::MissingProducer(binding)
                if binding.owner == self.ids[owner] && binding.declaration == declaration)),
            "unknown native binder must not borrow an outer producer: {:?}",
            self.facts
        );
    }
}

#[test]
fn lua_repeat_binding_reaches_until_and_nested_body_but_not_after_repeat() {
    let env = PreparedEnvironment::new(
        "selected.lua",
        r#"selected = 11
function run()
 repeat
  local selected = 22
  local function nested() return selected end
 until selected == 22
 return selected
end
"#,
        &["run", "nested"],
        &[],
    );
    let module_value = env.at("selected = 11", "11");
    let local_value = env.at("local selected = 22", "22");
    let global_decl = env.at("selected = 11", "selected");
    let local_decl = env.at("local selected = 22", "selected");
    let until = env.at("until selected", "selected");
    let nested = env.at("function nested() return selected", "selected");
    let after = env.at("until selected == 22", "return selected");
    let after = OperandSpan {
        start: after.start + "return ".len() as u32,
        end: after.end,
    };
    env.require_link(("run", local_value), ("run", until), ("run", local_decl));
    env.require_link(
        ("run", local_value),
        ("nested", nested),
        ("run", local_decl),
    );
    env.require_link(
        ("module", module_value),
        ("run", after),
        ("module", global_decl),
    );
    assert!(env.link(("module", module_value), ("run", until)).is_none());
    assert!(
        env.link(("module", module_value), ("nested", nested))
            .is_none()
    );
    assert!(env.link(("run", local_value), ("run", after)).is_none());
}

#[test]
fn lua_local_initializer_reads_outer_cell_then_supplies_its_own_nested_cell() {
    let env = PreparedEnvironment::new(
        "initializer.lua",
        r#"selected = 11
function run()
 local selected = selected
 local function nested() return selected end
 return nested()
end
"#,
        &["run", "nested"],
        &[],
    );
    let outer_value = env.at("selected = 11", "11");
    let outer_decl = env.at("selected = 11", "selected");
    let local_decl = env.at("local selected = selected", "selected");
    let initializer = env.at("local selected = selected", "= selected");
    let initializer = OperandSpan {
        start: initializer.start + 2,
        end: initializer.end,
    };
    let nested = env.at("function nested() return selected", "selected");
    env.require_link(
        ("module", outer_value),
        ("run", initializer),
        ("module", outer_decl),
    );
    env.require_link(
        ("run", initializer),
        ("nested", nested),
        ("run", local_decl),
    );
    assert!(
        env.link(("module", outer_value), ("nested", nested))
            .is_none(),
        "nested body must read the new local cell through its initializer"
    );
}

#[test]
fn javascript_catch_unknown_binding_blocks_module_flow_and_restores_after_catch() {
    let env = PreparedEnvironment::new(
        "catch.js",
        r#"const selected=11;
function run(value) {
 try {throw value;} catch(selected) {
  const inside=()=>selected;
  inside();
 }
 return selected;
}
"#,
        &["run"],
        &[("closure", "()=>selected")],
    );
    let value = env.at("const selected=11", "11");
    let declaration = env.at("const selected=11", "selected");
    let caught = env.at("catch(selected)", "selected");
    let nested = env.at("()=>selected", "selected");
    let after = env.at("\n return selected;", "selected");
    env.require_unknown_binding("run", caught);
    assert!(
        env.link(("module", value), ("closure", nested)).is_none(),
        "catch parameter leaked the module producer into closure"
    );
    env.require_link(("module", value), ("run", after), ("module", declaration));
}

#[test]
fn typescript_destructured_parameter_keeps_unknown_identity_inside_closure() {
    let env = PreparedEnvironment::new(
        "destructure.ts",
        r#"const selected=11;
function run({callback:selected}:{callback:()=>number}) {
 const inside=()=>selected;
 return inside();
}
"#,
        &["run"],
        &[("closure", "()=>selected")],
    );
    let declaration = env.at("callback:selected", "selected");
    let module_value = env.at("const selected=11", "11");
    let read = env.at("()=>selected", "selected");
    env.require_unknown_binding("run", declaration);
    assert!(
        env.link(("module", module_value), ("closure", read))
            .is_none(),
        "destructuring rebound callback to unrelated module value"
    );
}

#[test]
fn javascript_private_self_name_and_outer_storage_reach_the_same_literal_body() {
    let literal = "function inner(n){return n?inner(n-1):0;}";
    let env = PreparedEnvironment::new(
        "private.js",
        r#"function inner(){return 7;}
const outer=function inner(n){return n?inner(n-1):0;};
function run(){return outer(2);}
"#,
        &["inner", "run"],
        &[("literal", literal)],
    );
    let creation = env.at("const outer=", literal);
    let outer_decl = env.at("const outer=", "outer");
    let self_decl = env.at("function inner(n)", "inner");
    let recursive = env.at("return n?inner(n-1)", "inner");
    let external = env.at("function run()", "outer");
    env.require_link(
        ("module", creation),
        ("literal", recursive),
        ("literal", self_decl),
    );
    env.require_link(
        ("module", creation),
        ("run", external),
        ("module", outer_decl),
    );
    let global_creation = env.at("function inner(){return 7;}", "function inner(){return 7;}");
    assert!(
        env.link(("module", global_creation), ("literal", recursive))
            .is_none(),
        "private recursion resolved the same-spelled global declaration"
    );
}

#[test]
fn rust_function_item_barrier_reports_forbidden_capture_as_unresolved() {
    // Intentionally compiler-invalid: a named function item cannot capture this local.
    // Parsing acceptance alone is not a claim that this is a valid Rust program.
    let env = PreparedEnvironment::new(
        "barrier.rs",
        "fn outer(){let selected=22;fn inner()->i32 {selected} inner();}\n",
        &["outer", "inner"],
        &[],
    );
    let outer_value = env.at("let selected=22", "22");
    let read = env.at("fn inner()", "selected");
    assert!(
        env.link(("outer", outer_value), ("inner", read)).is_none(),
        "function item captured an enclosing runtime value"
    );
    assert!(env.facts.diagnostics.iter().any(|diagnostic| matches!(diagnostic,
        EnvironmentDiagnostic::UnresolvedRead { value, name }
            if name == "selected" && value.function == env.ids["inner"] && env.span(*value) == Some(read))), "forbidden capture needs explicit unresolved coverage: {:?}", env.facts);
}

#[test]
fn rust_function_item_can_read_a_module_static() {
    let env = PreparedEnvironment::new(
        "module_cell.rs",
        "static GLOBAL:i32=11;\nfn outer(){fn inner()->i32 {GLOBAL} inner();}\n",
        &["outer", "inner"],
        &[],
    );
    let value = env.at("static GLOBAL:i32=11", "11");
    let declaration = env.at("static GLOBAL:i32=11", "GLOBAL");
    let read = env.at("fn inner()", "GLOBAL");
    env.require_link(("module", value), ("inner", read), ("module", declaration));
}

#[test]
fn rust_closure_still_captures_the_enclosing_function_value() {
    let env = PreparedEnvironment::new(
        "closure.rs",
        r#"fn outer(){let selected=22;let inner=|| selected;inner();}
"#,
        &["outer"],
        &[("closure", "|| selected")],
    );
    let value = env.at("let selected=22", "22");
    let declaration = env.at("let selected=22", "selected");
    let read = env.at("|| selected", "selected");
    env.require_link(("outer", value), ("closure", read), ("outer", declaration));
    assert!(!env.facts.diagnostics.iter().any(|diagnostic| matches!(diagnostic,
        EnvironmentDiagnostic::UnresolvedRead { value, name }
            if name == "selected" && value.function == env.ids["closure"] && env.span(*value) == Some(read))));
}
