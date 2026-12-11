//! Executable GString expressions retain source sites and their true callable owner.
use super::*;

fn extraction<'a>(built: &'a AcceptanceGraph, file: &str) -> &'a rgctl_extraction::FileExtraction {
    let path = Path::new("/repo").join(file);
    let matches: Vec<_> = built
        .extractions
        .iter()
        .filter(|e| e.path == path)
        .collect();
    assert_eq!(matches.len(), 1, "exact fixture file");
    matches[0]
}

fn site(source: &str, marker: &str, invocation: &str) -> (usize, usize) {
    assert_eq!(source.matches(marker).count(), 1, "unique source context");
    let context = source.find(marker).unwrap();
    let tail = &source[context..];
    let line = tail.lines().next().unwrap();
    let start = context
        + line
            .find(invocation)
            .expect("invocation in marked source line");
    (start, start + invocation.len())
}

fn source_site(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    marker: &str,
    invocation: &str,
    owner: &Node,
    expected: &[&Node],
) {
    let span = site(source, marker, invocation);
    let native = extraction(built, file);
    let facts: Vec<_> = native
        .relations
        .iter()
        .filter(|r| {
            r.relation_type == rgctl_plugin_api::RelationType::Calls
                && native_call_span(native, r) == Some(span)
        })
        .collect();
    assert_eq!(
        facts.len(),
        usize::from(!expected.is_empty()),
        "one original executable call, no facts from inert text at {marker}: {facts:#?}"
    );
    for fact in facts {
        assert_eq!(
            fact.from,
            owner.qualified_name.as_deref().unwrap(),
            "actual callable owner"
        );
        assert!(
            !fact.indirect_call,
            "a declared source method is not an unknown callback"
        );
    }
    let exact = Path::new("/repo").join(file);
    let (_, edges) = graph_from_selected_calls(built, |e, r| {
        e.path == exact && native_call_span(e, r) == Some(span)
    });
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Calls && e.from == owner.id)
        .map(|e| e.to)
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(|n| n.id).collect(),
        "exact original-site declaration targets for {invocation}"
    );
}

fn inventory(built: &AcceptanceGraph, classes: &[&str], named_functions: &[&str], closures: usize) {
    let class_names: BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Class)
        .map(|n| n.qualified_name.as_deref().expect("real source class"))
        .collect();
    assert_eq!(
        class_names,
        classes.iter().copied().collect(),
        "no classes from literal/comment text"
    );
    let functions: Vec<_> = built
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Function)
        .collect();
    assert_eq!(
        functions.len(),
        named_functions.len() + closures,
        "exact callable inventory; one source closure is one declaration: {functions:#?}"
    );
    for name in named_functions {
        function(&built.nodes, name);
    }
    assert!(
        built
            .nodes
            .iter()
            .all(|n| n.get_property("is_external_stub") != Some("true")),
        "no placeholder declarations for inert text or available source methods"
    );
}

fn closure<'a>(built: &'a AcceptanceGraph, file: &str, source: &str, text: &str) -> &'a Node {
    assert_eq!(source.matches(text).count(), 1);
    let start = source.find(text).unwrap() as u32;
    let end = start + text.len() as u32;
    let exact = Path::new("/repo").join(file);
    let matches: Vec<_> = built
        .nodes
        .iter()
        .filter(|n| {
            n.node_type == NodeType::Function
                && n.file_path.as_deref() == exact.to_str()
                && n.start_byte == Some(start)
                && n.end_byte == Some(end)
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "one real source-span closure: {:#?}",
        built.nodes
    );
    matches[0]
}

const PERSITE: &str = "class PerSite {\n String hit() { return \"hit\"; }\n String tail() { return \"tail\"; }\n String render() {\n  def active = \"${hit()}\";\n  def inert = '${hit()}';\n  // hit()\n  return active + inert + tail();\n }\n}\n";

const NESTED: &str = "class Nested {\n String inner() { return \"inner\"; }\n String wrap(String input) { return input; }\n String tail() { return \"tail\"; }\n String render() {\n  def text = \"value: ${wrap(inner())}\";\n  return text + tail();\n }\n}\n";

const ESCAPED: &str = "class Escaped {\n String live() { return \"live\"; }\n String phantom() { return \"phantom\"; }\n String render() { return \"🧵 \\${phantom()} ${live()}\"; }\n}\n";

const MULTILINE: &str = "class Multiline {\n String live() { return \"live\"; }\n String render() { return \"\"\"préfix 🧵\n${live()}\nsuffix\"\"\"; }\n}\n";

const LAZY: &str = "class Lazy {\n String later() { return \"later\"; }\n Object render() { return \"value ${ -> later() }\"; }\n}\n";

const CLOSURE: &str = "class Closure {\n String inner() { return \"inner\"; }\n Object render() {\n  def deferred = { -> \"value ${inner()}\" };\n  return deferred;\n }\n}\n";

const INERT: &str = "class Inert {\n String phantom() { return \"phantom\"; }\n String render() {\n  def a = 'phantom(); class Fake { def invented() {} }';\n  def b = \"phantom()\";\n  // phantom()\n  /* class OtherFake { def otherInvented() {} } phantom() */\n  return a + b;\n }\n}\n";

#[test]
fn same_callee_in_live_interpolation_and_inert_text_is_checked_per_source_site() {
    let built = graph_with_facts(&[("PerSite.groovy", PERSITE)]);
    let owner = function(&built.nodes, "PerSite.render");
    let hit = function(&built.nodes, "PerSite.hit");
    let tail = function(&built.nodes, "PerSite.tail");
    source_site(
        &built,
        "PerSite.groovy",
        PERSITE,
        "def active",
        "hit()",
        owner,
        &[hit],
    );
    source_site(
        &built,
        "PerSite.groovy",
        PERSITE,
        "def inert",
        "hit()",
        owner,
        &[],
    );
    source_site(
        &built,
        "PerSite.groovy",
        PERSITE,
        "// hit()",
        "hit()",
        owner,
        &[],
    );
    source_site(
        &built,
        "PerSite.groovy",
        PERSITE,
        "return active",
        "tail()",
        owner,
        &[tail],
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        "PerSite.render",
        &["PerSite.hit", "PerSite.tail"],
    );
    inventory(
        &built,
        &["PerSite"],
        &["PerSite.hit", "PerSite.tail", "PerSite.render"],
        0,
    );
}

#[test]
fn nested_interpolation_expressions_keep_both_calls_and_resume_ordinary_code() {
    let built = graph_with_facts(&[("Nested.groovy", NESTED)]);
    let owner = function(&built.nodes, "Nested.render");
    for (invocation, target) in [
        ("wrap(inner())", "Nested.wrap"),
        ("inner()", "Nested.inner"),
    ] {
        source_site(
            &built,
            "Nested.groovy",
            NESTED,
            "def text",
            invocation,
            owner,
            &[function(&built.nodes, target)],
        );
    }
    source_site(
        &built,
        "Nested.groovy",
        NESTED,
        "return text",
        "tail()",
        owner,
        &[function(&built.nodes, "Nested.tail")],
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        "Nested.render",
        &["Nested.inner", "Nested.wrap", "Nested.tail"],
    );
    inventory(
        &built,
        &["Nested"],
        &[
            "Nested.inner",
            "Nested.wrap",
            "Nested.tail",
            "Nested.render",
        ],
        0,
    );
}

#[test]
fn escaped_interpolation_opener_stays_inert_beside_a_real_expression() {
    let built = graph_with_facts(&[("Escaped.groovy", ESCAPED)]);
    let owner = function(&built.nodes, "Escaped.render");
    source_site(
        &built,
        "Escaped.groovy",
        ESCAPED,
        "String render()",
        "phantom()",
        owner,
        &[],
    );
    source_site(
        &built,
        "Escaped.groovy",
        ESCAPED,
        "String render()",
        "live()",
        owner,
        &[function(&built.nodes, "Escaped.live")],
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        "Escaped.render",
        &["Escaped.live"],
    );
    inventory(
        &built,
        &["Escaped"],
        &["Escaped.live", "Escaped.phantom", "Escaped.render"],
        0,
    );
}

#[test]
fn multiline_gstring_interpolation_retains_original_line_and_byte_location() {
    let built = graph_with_facts(&[("Multiline.groovy", MULTILINE)]);
    let owner = function(&built.nodes, "Multiline.render");
    source_site(
        &built,
        "Multiline.groovy",
        MULTILINE,
        "live()}",
        "live()",
        owner,
        &[function(&built.nodes, "Multiline.live")],
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        "Multiline.render",
        &["Multiline.live"],
    );
    inventory(
        &built,
        &["Multiline"],
        &["Multiline.live", "Multiline.render"],
        0,
    );
}

#[test]
fn strings_and_comments_do_not_manufacture_calls_or_declarations() {
    let built = graph_with_facts(&[("Inert.groovy", INERT)]);
    let owner = function(&built.nodes, "Inert.render");
    for marker in ["def a", "def b", "// phantom()", "/* class OtherFake"] {
        source_site(
            &built,
            "Inert.groovy",
            INERT,
            marker,
            "phantom()",
            owner,
            &[],
        );
    }
    exact_calls(&built.nodes, &built.edges, "Inert.render", &[]);
    inventory(&built, &["Inert"], &["Inert.phantom", "Inert.render"], 0);
}

#[test]
fn interpolation_inside_a_returned_closure_belongs_to_one_closure_declaration() {
    let built = graph_with_facts(&[("Closure.groovy", CLOSURE)]);
    inventory(
        &built,
        &["Closure"],
        &["Closure.inner", "Closure.render"],
        1,
    );
    let body = closure(
        &built,
        "Closure.groovy",
        CLOSURE,
        "{ -> \"value ${inner()}\" }",
    );
    source_site(
        &built,
        "Closure.groovy",
        CLOSURE,
        "def deferred",
        "inner()",
        body,
        &[function(&built.nodes, "Closure.inner")],
    );
    exact_calls(&built.nodes, &built.edges, "Closure.render", &[]);
    exact_calls(
        &built.nodes,
        &built.edges,
        body.qualified_name.as_deref().unwrap(),
        &["Closure.inner"],
    );
}

#[test]
fn lazy_gstring_closure_has_a_body_call_without_eager_host_invocation() {
    // Object return preserves the GString; no String coercion invokes its closure here.
    let built = graph_with_facts(&[("Lazy.groovy", LAZY)]);
    inventory(&built, &["Lazy"], &["Lazy.later", "Lazy.render"], 1);
    let body = closure(&built, "Lazy.groovy", LAZY, "{ -> later() }");
    source_site(
        &built,
        "Lazy.groovy",
        LAZY,
        "Object render()",
        "later()",
        body,
        &[function(&built.nodes, "Lazy.later")],
    );
    exact_calls(&built.nodes, &built.edges, "Lazy.render", &[]);
    exact_calls(
        &built.nodes,
        &built.edges,
        body.qualified_name.as_deref().unwrap(),
        &["Lazy.later"],
    );
}

#[test]
fn same_named_interpolated_methods_in_other_files_keep_source_owners() {
    let left = "class Left { String hit() { return \"left\"; }\n String render() { return \"value: ${hit()}\"; } }";
    let right = "class Right { String hit() { return \"right\"; }\n String render() { return \"value: ${hit()}\"; } }";
    let built = graph_with_facts(&[("left/Same.groovy", left), ("right/Same.groovy", right)]);
    for (file, source, owner, target) in [
        ("left/Same.groovy", left, "Left.render", "Left.hit"),
        ("right/Same.groovy", right, "Right.render", "Right.hit"),
    ] {
        source_site(
            &built,
            file,
            source,
            "String render()",
            "hit()",
            function(&built.nodes, owner),
            &[function(&built.nodes, target)],
        );
        exact_calls(&built.nodes, &built.edges, owner, &[target]);
    }
    inventory(
        &built,
        &["Left", "Right"],
        &["Left.hit", "Left.render", "Right.hit", "Right.render"],
        0,
    );
}

const BRACED: &str = "class Braced {\n String wrap(String input) { return input; }\n String phantom() { return \"phantom\"; }\n String render() { return \"value ${wrap('} phantom() {')}\"; }\n}\n";

#[test]
fn braces_and_call_spelling_inside_an_interpolation_string_argument_stay_literal() {
    let built = graph_with_facts(&[("Braced.groovy", BRACED)]);
    let owner = function(&built.nodes, "Braced.render");
    source_site(
        &built,
        "Braced.groovy",
        BRACED,
        "String render()",
        "wrap('} phantom() {')",
        owner,
        &[function(&built.nodes, "Braced.wrap")],
    );
    source_site(
        &built,
        "Braced.groovy",
        BRACED,
        "String render()",
        "phantom()",
        owner,
        &[],
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        "Braced.render",
        &["Braced.wrap"],
    );
    inventory(
        &built,
        &["Braced"],
        &["Braced.wrap", "Braced.phantom", "Braced.render"],
        0,
    );
}

const BACKSLASHES: &str = "class Backslashes {\n String live() { return \"live\"; }\n String render() { return \"\\\\${live()}\"; }\n}\n";

#[test]
fn an_escaped_backslash_before_the_opener_keeps_interpolation_executable() {
    let built = graph_with_facts(&[("Backslashes.groovy", BACKSLASHES)]);
    let owner = function(&built.nodes, "Backslashes.render");
    source_site(
        &built,
        "Backslashes.groovy",
        BACKSLASHES,
        "String render()",
        "live()",
        owner,
        &[function(&built.nodes, "Backslashes.live")],
    );
    exact_calls(
        &built.nodes,
        &built.edges,
        "Backslashes.render",
        &["Backslashes.live"],
    );
    inventory(
        &built,
        &["Backslashes"],
        &["Backslashes.live", "Backslashes.render"],
        0,
    );
}
