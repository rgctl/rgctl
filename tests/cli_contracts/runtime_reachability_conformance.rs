//! Proof-derived inclusion audit; no passing fixture certifies a language.
#[path = "../conformance/cpg-conformance/runner/reachability.rs"]
mod contract;
#[path = "../support/go_reachability_obligations.rs"]
mod go_obligations;
#[path = "../support/reachability_snapshots.rs"]
mod snapshot_tests;

use contract::{Assessment, CandidateGraph};
use rgctl_graph::schema::{EdgeType, Node, NodeType};
use rgctl_graph::{SNAPSHOT_FILE, SnapshotNodeStore, assert_graph_invariants};
use rgctl_pipeline::{PipelineConfig, ProcessingPipeline};
use rgctl_registry::LanguageRegistry;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use tempfile::TempDir;
use uuid::Uuid;

#[derive(Debug, Deserialize, Serialize)]
struct OracleCandidate {
    receiver: String,
    concrete: String,
    interface: String,
    contract: String,
    selection: Selection,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
enum Selection {
    Body(String),
    Delegate(String),
}

#[derive(Debug, Deserialize, Serialize)]
struct OracleBody {
    name: String,
    file: String,
    start: usize,
    #[serde(default)]
    literal: bool,
    #[serde(default)]
    initializer: bool,
}

#[derive(Debug, Deserialize, Serialize)]
struct Declaration {
    file: String,
    offset: usize,
}

#[derive(Debug, Deserialize, Serialize)]
struct OracleReport {
    declarations: BTreeMap<String, Declaration>,
    bodies: Vec<OracleBody>,
    toolchain: String,
    files: Vec<String>,
    candidates: Vec<OracleCandidate>,
}

impl OracleReport {
    // Least fixed point over contract identities. A wrapper may delegate back to
    // its own contract while other conformers supply concrete terminal bodies.
    fn bodies_for(&self, invoked_contract: &str) -> BTreeSet<String> {
        let mut bodies = BTreeSet::new();
        let mut visited = BTreeSet::new();
        let mut pending = vec![invoked_contract];
        while let Some(contract) = pending.pop() {
            if !visited.insert(contract) {
                continue;
            }
            for candidate in self.candidates.iter().filter(|c| c.contract == contract) {
                match &candidate.selection {
                    Selection::Body(body) => {
                        bodies.insert(body.clone());
                    }
                    Selection::Delegate(next) => pending.push(next),
                }
            }
        }
        bodies
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Site {
    caller: String,
    rule: String,
    contract: Option<String>,
    #[serde(default)]
    targets: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildTarget {
    goos: String,
    goarch: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    cross_compile: Option<BuildTarget>,
    directory: Option<String>,
    #[serde(default)]
    build_tags: String,
    cgo: Option<bool>,
    #[serde(default)]
    args: Vec<String>,
    selected_files: Option<BTreeSet<String>>,
    #[serde(default)]
    omitted_files: BTreeSet<String>,
    #[serde(default)]
    outside_witnesses: BTreeSet<String>,
    witnesses: BTreeSet<String>,
    sites: Vec<Site>,
    #[serde(default)]
    contracts: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    conformers: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    receivers: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Serialize)]
struct InclusionCheck {
    obligation: String,
    relation: &'static str,
    from: String,
    to: String,
    invoked_contract: Option<String>,
    represented: bool,
    assessment: &'static str,
}

#[derive(Debug, Serialize)]
struct FixtureReport {
    fixture: String,
    certified: bool,
    boundary: &'static str,
    projection: &'static str,
    snapshot_digest: String,
    oracle: OracleReport,
    observed_targets: BTreeSet<String>,
    witnesses_via_omitted_body: BTreeSet<String>,
    checks: Vec<InclusionCheck>,
}

struct View {
    nodes: HashMap<Uuid, Node>,
    edges: Vec<(Uuid, Uuid, EdgeType)>,
    candidates: CandidateGraph,
    combined: Option<rgctl_analysis::go_reachability::GoReachability>,
}

impl View {
    fn load(path: &Path) -> Self {
        let store = SnapshotNodeStore::open(path).expect("open real fixture snapshot");
        let col = store.mmap().columnar().expect("columnar fixture snapshot");
        assert_graph_invariants(col).expect("structural invariants before semantic audit");
        let mut nodes = HashMap::new();
        let mut candidates = CandidateGraph::default();
        for index in 0..col.node_count() {
            let node = col
                .materialize_node_at(index)
                .expect("materialize fixture node");
            candidates.nodes.insert(node.id.to_string());
            nodes.insert(node.id, node);
        }
        let mut edges = Vec::new();
        for index in 0..col.edge_count() {
            let (from, to, kind) = col.edge_at(index).expect("fixture edge");
            edges.push((from, to, kind));
            match kind {
                EdgeType::Calls => candidates.add_edge(&from.to_string(), &to.to_string()),
                EdgeType::Overrides => candidates.add_edge(&to.to_string(), &from.to_string()),
                _ => {}
            }
        }
        Self {
            nodes,
            edges,
            candidates,
            combined: None,
        }
    }

    // Fixture names are unique; ambiguous or absent identities remain unknown.
    // This only selects endpoints. It never manufactures a graph relationship.
    fn endpoint(&self, logical: &str, callable: bool) -> Option<Uuid> {
        let mut matching = self.nodes.values().filter(|node| {
            if (node.node_type == NodeType::Function) != callable {
                return false;
            }
            let qualified = node.qualified_name.as_deref().unwrap_or(node.name.as_str());
            let qualified = qualified.replace("::", ".").replace('#', ".");
            qualified == logical || qualified.ends_with(&format!(".{logical}"))
        });
        let found = matching.next()?.id;
        matching.next().is_none().then_some(found)
    }

    fn body_id(&self, body: &OracleBody) -> Option<Uuid> {
        let mut matches = self.nodes.values().filter(|node| {
            if !node
                .file_path
                .as_deref()
                .is_some_and(|p| Path::new(p).ends_with(&body.file))
            {
                return false;
            }
            let Some(start) = node.start_byte.map(|n| n as usize) else {
                return false;
            };
            if body.initializer {
                // Accept the variable declaration representing its initialization or
                // a callable anchored at that initializer. A file-wide match is insufficient.
                return (node.node_type == NodeType::Variable
                    && node.name.as_str() == body.name.rsplit('.').next().unwrap()
                    && start <= body.start
                    && node.end_byte.is_some_and(|end| body.start < end as usize))
                    || (node.node_type == NodeType::Function && start == body.start);
            }
            if node.node_type != NodeType::Function || start != body.start {
                return false;
            }
            if body.literal {
                return true;
            }
            let name = body.name.split('#').next().unwrap();
            // File and exact declaration start already identify the receiver and package.
            // A specialized receiver may have a different rendered qualified name.
            Some(node.name.as_str()) == name.rsplit('.').next()
        });
        let id = matches.next()?.id;
        matches.next().is_none().then_some(id)
    }

    fn declaration_id(&self, name: &str, callable: bool, oracle: &OracleReport) -> Option<Uuid> {
        let decl = oracle.declarations.get(name)?;
        let leaf = name.rsplit('.').next()?;
        let mut matches = self.nodes.values().filter(|node| {
            (node.node_type == NodeType::Function) == callable
                && node.name.as_str() == leaf
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p).ends_with(&decl.file))
                && node.start_byte.is_some_and(|s| s as usize <= decl.offset)
                && node.end_byte.is_some_and(|e| decl.offset < e as usize)
        });
        let id = matches.next()?.id;
        matches.next().is_none().then_some(id)
    }

    fn path_check(
        &self,
        from: &str,
        to: &str,
        obligation: &str,
        contract: Option<&str>,
        relation: &'static str,
        pair: Option<(Uuid, Uuid)>,
    ) -> InclusionCheck {
        let (represented, assessment) = match pair {
            Some((from, target)) if self.combined.is_some() => {
                let reachable = self.combined.as_ref().unwrap().assess(&[from], target)
                    == rgctl_analysis::go_reachability::GoReachabilityResult::Candidate;
                (
                    reachable,
                    if reachable {
                        "candidate"
                    } else {
                        "unknown_missing_candidate_path"
                    },
                )
            }
            Some((from, target)) => {
                // Complete S1-S5 is deliberately NOT inferred from these examples.
                match self
                    .candidates
                    .assess(&from.to_string(), &target.to_string(), false)
                {
                    Assessment::Candidate => (true, "candidate"),
                    Assessment::Unknown => (false, "unknown_missing_candidate_path"),
                    Assessment::ExcludedUnderPremises => {
                        panic!("audit must not certify exclusions")
                    }
                }
            }
            None => (false, "unknown_missing_or_ambiguous_endpoint"),
        };
        InclusionCheck {
            obligation: obligation.into(),
            relation,
            from: from.into(),
            to: to.into(),
            invoked_contract: contract.map(str::to_owned),
            represented,
            assessment,
        }
    }

    fn implementation_check(&self, concrete: &str, interface: &str) -> InclusionCheck {
        let pair = self
            .endpoint(concrete, false)
            .zip(self.endpoint(interface, false));
        self.implements_fact(concrete, interface, pair)
    }

    fn implements_fact(
        &self,
        concrete: &str,
        interface: &str,
        pair: Option<(Uuid, Uuid)>,
    ) -> InclusionCheck {
        let represented =
            pair.is_some_and(|(from, to)| self.edges.contains(&(from, to, EdgeType::Implements)));
        InclusionCheck {
            obligation: "GO-I".into(),
            relation: "implements",
            from: concrete.into(),
            to: interface.into(),
            invoked_contract: None,
            represented,
            assessment: if represented {
                "structural_fact"
            } else {
                "unmet_structural_obligation"
            },
        }
    }
}

fn conformance_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/conformance/cpg-conformance")
}

fn fixture_root() -> PathBuf {
    conformance_root().join("corpora/go")
}

fn regression_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runtime_reachability/go")
}

fn command_output(command: &mut Command) -> Output {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("{command:?}: {error}"));
    assert!(
        output.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn go_command() -> Command {
    let mut command = Command::new("go");
    command
        .env("GOFLAGS", "")
        .env("GOTOOLCHAIN", "local")
        .env("GOPROXY", "off")
        .env("GOSUMDB", "off");
    command
}

fn configured_pipeline(threads: usize, cache: bool) -> ProcessingPipeline {
    let mut registry = LanguageRegistry::new();
    rgctl_lang_go::register(&mut registry);
    let registry = Arc::new(registry);
    ProcessingPipeline::with_config(
        registry,
        PipelineConfig {
            show_progress: false,
            thread_count: Some(threads),
            facts_cache: cache,
            ..PipelineConfig::default()
        },
    )
}

fn fixture_expectations() -> BTreeMap<String, Fixture> {
    serde_json::from_str(include_str!(
        "../conformance/cpg-conformance/corpora/go/expectations.json"
    ))
    .expect("Go fixture expectations")
}

fn copy_fixture(directory: &str) -> TempDir {
    let repo = TempDir::new().expect("fixture repository");
    let root = match directory.split('/').next() {
        Some("witnesses" | "review_structural" | "review_procedural" | "review_lifecycle") => {
            regression_root()
        }
        _ => fixture_root(),
    };
    let source = root.join(directory);
    for entry in walkdir::WalkDir::new(&source).min_depth(1) {
        let entry = entry.expect("fixture source entry");
        let to = repo
            .path()
            .join(entry.path().strip_prefix(&source).unwrap());
        if entry.file_type().is_dir() {
            fs::create_dir(to).unwrap();
        } else {
            fs::copy(entry.path(), to).expect("copy fixture");
        }
    }
    repo
}

fn fixture_snapshot(root: &Path, files: &[PathBuf]) -> (View, String) {
    fs::create_dir_all(root.join(".rgctl")).expect("fixture artifacts");
    let snapshot = root.join(".rgctl").join(SNAPSHOT_FILE);
    let (stats, digest) = configured_pipeline(1, false)
        .process_files_to_snapshot(root, files, &snapshot, None)
        .expect("extract real Go fixture snapshot");
    assert_eq!(stats.files_failed, 0, "fixture extraction failures");
    let mut view = View::load(&snapshot);
    let mut archive = rgctl_analysis::CfgPdgArchive {
        graph_digest: Some(digest.clone()),
        ..Default::default()
    };
    for file in files {
        let source = fs::read(file).unwrap();
        let parsed = rgctl_analysis::ParsedSourceFile::parse("go", &source).unwrap();
        for node in view.nodes.values().filter(|n| {
            n.node_type == NodeType::Function
                && n.file_path
                    .as_deref()
                    .is_some_and(|p| file.ends_with(p) || Path::new(p) == file)
        }) {
            let (Some(start), Some(end)) = (node.start_byte, node.end_byte) else {
                continue;
            };
            let Ok(cfg) = parsed.build_cfg_for_byte_range(
                "go",
                &source,
                &node.name,
                start as usize,
                end as usize,
            ) else {
                continue;
            };
            let pdg = rgctl_analysis::pdg::ProgramDependenceGraph::build(&cfg, &source).unwrap();
            archive.insert(rgctl_analysis::CfgPdgRecord {
                function_id: node.id,
                code_hash: node.code_hash.as_deref().unwrap_or_default().to_owned(),
                function_name: node.name.to_string(),
                file_path: node.file_path.as_deref().map(str::to_owned),
                cfg: Arc::new(cfg),
                pdg: Arc::new(pdg),
            });
        }
    }
    let path = rgctl_analysis::CfgPdgArchive::default_path(root);
    archive.write_to_path(&path).unwrap();
    let mmap = rgctl_analysis::CfgPdgArchiveMmap::open(&path).unwrap();
    view.combined = Some(
        rgctl_analysis::go_reachability::GoReachability::from_snapshot(
            &SnapshotNodeStore::open(&snapshot).unwrap(),
            &mmap,
        )
        .unwrap(),
    );
    (view, digest)
}

// These passing interface obligations also run in the Rust suite without Go.
// The compiler-backed audit checks the corresponding file and target inventories.
#[test]
fn go_generic_constraint_and_tagged_builds_keep_their_interface_targets() {
    let cases = fixture_expectations();
    for case in ["generic_constraint", "build_default", "build_alternate"] {
        let f = &cases[case];
        let root = copy_fixture(f.directory.as_deref().unwrap_or(case));
        let files: Vec<_> = f
            .selected_files
            .as_ref()
            .expect("explicit source inventory")
            .iter()
            .map(|name| root.path().join(name))
            .collect();
        let (view, _) = fixture_snapshot(root.path(), &files);
        for (interface, types) in &f.conformers {
            for concrete in types {
                assert!(
                    view.implementation_check(concrete, interface).represented,
                    "{case}: {concrete} implements {interface}"
                );
            }
        }
        for site in &f.sites {
            let contract = site.contract.as_deref().expect("interface site");
            for from in [site.caller.as_str(), contract] {
                for to in &f.contracts[contract] {
                    let ids = view.endpoint(from, true).zip(view.endpoint(to, true));
                    let check = view.path_check(
                        from,
                        to,
                        &site.rule,
                        Some(contract),
                        "candidate_execution_path",
                        ids,
                    );
                    assert!(check.represented, "{case}: {check:?}");
                }
            }
        }
    }
}

#[test]
#[ignore = "requires Go toolchain for independent executable controls"]
fn go_review_structural_and_lifecycle_fixtures_execute_the_expected_body() {
    fn execute(root: &Path, tags: &str, expected: &str) {
        let output = command_output(
            go_command()
                .current_dir(root)
                .env("CGO_ENABLED", "0")
                .env("GOWORK", "off")
                .env(
                    "GO111MODULE",
                    if root.join("go.mod").exists() {
                        "on"
                    } else {
                        "off"
                    },
                )
                .args(["run", "-tags", tags, "."]),
        );
        assert_eq!(
            String::from_utf8(output.stderr).unwrap().trim(),
            expected,
            "{} ({tags})",
            root.display()
        );
    }

    for entry in fs::read_dir(regression_root().join("review_structural")).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        match entry.file_name().to_str().unwrap() {
            "build-nested" => {
                execute(&path, "", "string");
                execute(&path, "alpha", "int");
            }
            "build-diamond" => {
                execute(&path, "", "true");
                execute(&path, "alpha", "true");
            }
            _ => execute(&path, "", "true"),
        }
    }
    let lifecycle = regression_root().join("review_lifecycle");
    execute(&lifecycle.join("cross_module/app"), "", "M\nExported");
    execute(&lifecycle.join("new_import"), "", "entered M");
    let tagged = lifecycle.join("tagged_merge/app");
    execute(&tagged, "", "B.M\nB.N");
    execute(&tagged, "alpha", "A.M\nA.N");
}

fn audit() -> Vec<FixtureReport> {
    let tools = TempDir::new().expect("oracle build directory");
    let oracle = tools.path().join("oracle");
    command_output(
        go_command()
            .arg("build")
            .arg("-o")
            .arg(&oracle)
            .arg(conformance_root().join("toolchains/go/oracle/main.go")),
    );
    let cases = fixture_expectations();
    let directories = |root: PathBuf| -> BTreeSet<String> {
        fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.expect("fixture entry"))
            .filter(|entry| entry.path().is_dir())
            .map(|entry| {
                entry
                    .file_name()
                    .into_string()
                    .expect("fixture directory name")
            })
            .collect()
    };
    assert_eq!(
        directories(fixture_root()),
        cases
            .iter()
            .map(|(name, f)| f.directory.as_ref().unwrap_or(name).clone())
            .collect(),
        "unaudited portable fixture directory"
    );
    assert_eq!(
        directories(regression_root()),
        [
            "witnesses",
            "review_structural",
            "review_procedural",
            "review_lifecycle"
        ]
        .map(str::to_owned)
        .into_iter()
        .collect(),
        "unaudited rgctl regression directory"
    );
    // The call-site witness suite executes these independent programs directly.
    let witness_dirs: BTreeSet<_> = fs::read_dir(regression_root().join("witnesses"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(
        witness_dirs,
        [
            "formal",
            "boundary",
            "deferred",
            "reflection",
            "initial_callback",
            "interface",
            "review",
            "union"
        ]
        .map(str::to_owned)
        .into_iter()
        .collect(),
        "unaudited call-site witness"
    );
    let mut reports = Vec::new();
    for (case, fixture) in cases {
        let directory = fixture.directory.as_ref().unwrap_or(&case);
        let repo = copy_fixture(directory);
        let mut oracle_cmd = Command::new(&oracle);
        let mut go_run = go_command();
        if let Some(target) = &fixture.cross_compile {
            for cmd in [&mut go_run, &mut oracle_cmd] {
                cmd.env("GOOS", &target.goos).env("GOARCH", &target.goarch);
            }
        }
        if let Some(enabled) = fixture.cgo {
            let value = if enabled { "1" } else { "0" };
            oracle_cmd.env("CGO_ENABLED", value);
            go_run.env("CGO_ENABLED", value);
        }
        let output = command_output(oracle_cmd.arg(repo.path()).arg(&fixture.build_tags));
        let expected: OracleReport =
            serde_json::from_slice(&output.stdout).expect("Go oracle JSON");
        if let Some(selected) = &fixture.selected_files {
            assert_eq!(
                &expected.files.iter().cloned().collect::<BTreeSet<_>>(),
                selected,
                "{case}: admitted Go files"
            );
        }
        go_run
            .env("GOWORK", "off")
            .env(
                "GO111MODULE",
                if repo.path().join("go.mod").exists() {
                    "on"
                } else {
                    "off"
                },
            )
            .current_dir(repo.path());
        let observed_targets = if fixture.cross_compile.is_some() {
            assert!(
                fixture.selected_files.is_some()
                    && fixture.witnesses.is_empty()
                    && fixture.args.is_empty(),
                "{case}: cross-build cases must declare files and have no runtime witnesses"
            );
            command_output(
                go_run
                    .arg("build")
                    .arg(format!("-tags={}", fixture.build_tags))
                    .arg("-o")
                    .arg(tools.path().join("cross-build"))
                    .arg("."),
            );
            BTreeSet::new()
        } else {
            let run = command_output(
                go_run
                    .arg("run")
                    .arg(format!("-tags={}", fixture.build_tags))
                    .arg(".")
                    .args(&fixture.args),
            );
            String::from_utf8(run.stdout)
                .expect("witness output UTF-8")
                .lines()
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(
            observed_targets, fixture.witnesses,
            "{case}: runtime witnesses"
        );
        let mut contracts = BTreeMap::new();
        for candidate in &expected.candidates {
            contracts
                .entry(candidate.contract.clone())
                .or_insert_with(|| expected.bodies_for(&candidate.contract));
        }
        assert_eq!(
            contracts, fixture.contracts,
            "{case}: compiler method selections"
        );
        let mut conformers = BTreeMap::<String, BTreeSet<String>>::new();
        for candidate in &expected.candidates {
            conformers
                .entry(candidate.interface.clone())
                .or_default()
                .insert(candidate.concrete.clone());
        }
        assert_eq!(
            conformers, fixture.conformers,
            "{case}: compiler conformance"
        );
        if case == "embedded_interface" {
            assert!(expected.candidates.iter().filter(|c| c.contract == "Service.Run")
                .all(|c| c.concrete == "Wrapper" && matches!(&c.selection, Selection::Delegate(next) if next == "Runner.Run")));
        }
        for (contract, receivers) in &fixture.receivers {
            let actual: BTreeSet<_> = expected
                .candidates
                .iter()
                .filter(|c| &c.contract == contract)
                .map(|c| c.receiver.clone())
                .collect();
            assert_eq!(
                &actual, receivers,
                "{case}: compiler receiver types for {contract}"
            );
        }
        let files: Vec<_> = expected
            .files
            .iter()
            .filter(|name| !fixture.omitted_files.contains(*name))
            .map(|name| repo.path().join(name))
            .collect();
        let (view, digest) = fixture_snapshot(repo.path(), &files);
        let mut checks = Vec::new();
        let mut body_ids = BTreeMap::new();
        for body in &expected.bodies {
            let path = repo.path().join(&body.file);
            if !files.contains(&path) {
                continue;
            }
            let id = view.body_id(body);
            assert!(
                body_ids.insert(body.name.as_str(), id).is_none(),
                "{case}: duplicate fixture body label {}",
                body.name
            );
            let represented = id.is_some();
            checks.push(InclusionCheck {
                obligation: "S1".into(),
                relation: "body_identity",
                from: body.file.clone(),
                to: body.name.clone(),
                invoked_contract: None,
                represented,
                assessment: if represented {
                    "source_body"
                } else {
                    "unmet_body_identity"
                },
            });
        }
        for (interface, types) in conformers {
            for concrete in types {
                let ids = view
                    .declaration_id(&concrete, false, &expected)
                    .zip(view.declaration_id(&interface, false, &expected));
                checks.push(view.implements_fact(&concrete, &interface, ids));
            }
        }
        for (contract, targets) in &contracts {
            for target in targets {
                checks.push(
                    view.path_check(
                        contract,
                        target,
                        "GO-I",
                        Some(contract),
                        "contract_candidate_path",
                        view.declaration_id(contract, true, &expected)
                            .zip(body_ids[target.as_str()]),
                    ),
                );
            }
        }
        let mut site_targets = BTreeSet::new();
        for site in &fixture.sites {
            let targets = if let Some(contract) = &site.contract {
                assert!(
                    site.targets.is_empty(),
                    "{case}: duplicate source of contract targets"
                );
                &contracts[contract]
            } else {
                &site.targets
            };
            assert!(
                !targets.is_empty(),
                "{case}: empty target set for {}",
                site.caller
            );
            for target in targets {
                let pair = body_ids[site.caller.as_str()].zip(body_ids[target.as_str()]);
                checks.push(view.path_check(
                    &site.caller,
                    target,
                    &site.rule,
                    site.contract.as_deref(),
                    "candidate_execution_path",
                    pair,
                ));
                site_targets.insert(target.clone());
            }
        }
        assert!(fixture.outside_witnesses.is_subset(&observed_targets));
        assert!(
            observed_targets
                .difference(&fixture.outside_witnesses)
                .all(|t| site_targets.contains(t)),
            "{case}: independent expectations missed an in-boundary witness"
        );
        if case == "external_callback" {
            assert!(view.endpoint("Target", true).is_some());
            assert!(view.endpoint("DependencyInvoke", true).is_none());
            assert!(view.endpoint("Supply", true).is_none());
        }
        if case == "direct" {
            assert!(
                checks.iter().all(|c| c.represented),
                "direct-call baseline failed: {checks:?}"
            );
            let parallel = configured_pipeline(2, false);
            let parallel_snapshot = repo.path().join(".rgctl/parallel.snapshot.bin");
            let (_, parallel_digest) = parallel
                .process_files_to_snapshot(repo.path(), &files, &parallel_snapshot, None)
                .expect("parallel fixture snapshot");
            let parallel_view = View::load(&parallel_snapshot);
            assert_eq!(
                digest, parallel_digest,
                "S5: serial/parallel snapshot digest"
            );
            assert_eq!(
                view.candidates.edges, parallel_view.candidates.edges,
                "S5: candidate preservation"
            );
        }
        reports.push(FixtureReport {
            fixture: case.clone(),
            certified: false,
            boundary: if case == "external_callback" {
                "dependency.go omitted; Invoke calls ReturnedTarget locally"
            } else {
                "explicit fixture source files; fixture inclusion evidence only"
            },
            projection: "Calls forward + Overrides backward + archived Go invocation operands",
            snapshot_digest: digest,
            oracle: expected,
            observed_targets,
            witnesses_via_omitted_body: fixture.outside_witnesses,
            checks,
        });
    }
    reports
}

#[test]
#[ignore = "requires Go toolchain; emits baseline evidence, not certification"]
fn go_candidate_audit() {
    let reports = audit();
    // Known gaps remain visible in the strict gate. A new missing identity or
    // path must fail this baseline audit too. Improvements need no exemption.
    let known_gaps: BTreeMap<String, BTreeSet<[String; 3]>> = serde_json::from_str(include_str!(
        "../fixtures/runtime_reachability/go/known_gaps.json"
    ))
    .expect("reviewed Go baseline");
    let mut regressions = Vec::new();
    let mut checked = BTreeMap::<String, BTreeSet<[String; 3]>>::new();
    for report in &reports {
        for check in &report.checks {
            let key = [check.relation.into(), check.from.clone(), check.to.clone()];
            if !check.represented
                && !known_gaps
                    .get(&report.fixture)
                    .is_some_and(|gaps| gaps.contains(&key))
            {
                regressions.push(format!("{}: {key:?}", report.fixture));
            }
            assert!(
                checked
                    .entry(report.fixture.clone())
                    .or_default()
                    .insert(key),
                "duplicate graph check"
            );
        }
    }
    for (case, gaps) in known_gaps {
        assert!(
            gaps.is_subset(&checked[&case]),
            "{case}: known obligation disappeared from the audit"
        );
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&reports).expect("audit JSON")
    );
    assert!(
        regressions.is_empty(),
        "New missing Go obligations:\n{}",
        regressions.join("\n")
    );
}

#[test]
#[ignore = "strict candidate inclusion; fails while recorded graph obligations remain unmet"]
fn go_strict_candidate_inclusion() {
    let reports = audit();
    println!(
        "{}",
        serde_json::to_string_pretty(&reports).expect("audit JSON")
    );
    let unmet: Vec<_> = reports
        .iter()
        .flat_map(|report| {
            report
                .checks
                .iter()
                .filter(|check| !check.represented)
                .map(move |check| {
                    format!(
                        "{}: {} {} -> {} ({})",
                        report.fixture, check.obligation, check.from, check.to, check.assessment
                    )
                })
        })
        .collect();
    assert!(
        unmet.is_empty(),
        "Unmet proof obligations:\n{}",
        unmet.join("\n")
    );
}
