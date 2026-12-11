//! Golden correctness + unconditional AST coverage exercise for Go.

use rgctl_lang_go::GoPlugin;
use rgctl_plugin_api::{LanguagePlugin, RelationType, SymbolType};
use std::path::Path;

#[test]
fn const_var_and_type_alias() {
    let source = br#"
const Max = 10

var Count int

type ID = string
"#;
    let plugin = GoPlugin::new().expect("plugin");
    let out = plugin
        .extract_all(Path::new("depth.go"), source)
        .expect("extract_all");

    assert!(
        out.symbols.iter().any(|s| {
            s.name == "Max" && s.metadata.get("is_const").and_then(|v| v.as_bool()) == Some(true)
        }),
        "const Max missing: {:?}",
        out.symbols.iter().map(|s| &s.name).collect::<Vec<_>>()
    );
    assert!(
        out.symbols.iter().any(|s| {
            s.name == "Count" && s.metadata.get("kind").and_then(|v| v.as_str()) == Some("var_spec")
        }),
        "var Count missing"
    );
    assert!(
        out.symbols
            .iter()
            .any(|s| s.name == "ID" && s.symbol_type == SymbolType::TypeAlias),
        "type alias ID missing"
    );
}

#[test]
fn ast_coverage_all_declared_handlers_exercised() {
    const MANIFEST: &str = include_str!("../go-ast-coverage.json");
    let lang: tree_sitter::Language = tree_sitter_go::LANGUAGE.into();
    let tracker = rgctl_ast_coverage::AstCoverageTracker::from_manifest_json("go", MANIFEST, &lang)
        .expect("tracker from manifest");
    assert!(
        tracker.expected_len() > 0,
        "manifest should declare active handlers"
    );
    rgctl_ast_coverage::install_hit_callback(tracker);

    // Corpus must exercise every non-Literal active kind in go-ast-coverage.json.
    // A function type (FnTy below) does not exercise func_literal. Keep this
    // separate, valid Go program so the anonymous body has an unambiguous owner.
    let literal_source = br#"package main

func LiteralTarget(value int) int { return value + 1 }

func LiteralFactory(seed int) func(int) int {
    return func(value int) int {
        return LiteralTarget(seed + value)
    }
}
"#;
    let sources: &[(&str, &[u8])] = &[
        (
            "ast_coverage_corpus.go",
            br#"
package main

import (
	"fmt"
	"io"
)

const (
	Max = 10
	IotaVal = iota
)

var (
	Count int
	Ptr   *int
	Arr   [3]int
	Slice []int
	Ch    chan int
	MapV  map[string]int
	FnTy  func(int) int
)

type ID = string

type Pair[T ~int | string] struct {
	X T `json:"x"`
}

type Reader interface {
	Read([]byte) (int, error)
	io.Closer
}

type Neg = ~int

func (p *Pair[T]) Method(a int, rest ...int) T {
	return p.X
}

func Demo[T any](v T, w *Pair[int]) (out int) {
	;
	x := 1
	x = 2
	x++
	x--
	_ = -x + 1
	_ = Arr[0]
	_ = Slice[0:1:2]
	_ = fmt.Println
	_ = w.X
	_ = interface{}(x).(int)
	_ = int(x)
	_ = Pair[int]{}
	go Demo(1, w)
	defer fmt.Println(Max)
	if true {
		return
	}
	for i := 0; i < 1; i++ {
		break
	}
	for range Slice {
		continue
	}
Loop:
	for {
		goto Loop
	}
	switch x {
	case 0:
		fallthrough
	default:
		break
	}
	switch any(x).(type) {
	case int:
		break
	default:
		break
	}
	select {
	case Ch <- 1:
	case v := <-Ch:
		_ = v
	default:
	}
	return Count
}

func Empty() {}
"#,
        ),
        ("function_literal.go", literal_source),
    ];

    let plugin = GoPlugin::new().expect("plugin");
    for (path, src) in sources {
        let out = plugin
            .extract_all(std::path::Path::new(path), src)
            .expect("extract_all");
        if *path == "function_literal.go" {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&lang).expect("Go grammar");
            let tree = parser.parse(src, None).expect("literal tree");
            assert!(!tree.root_node().has_error(), "literal fixture must parse");
            let mut stack = vec![tree.root_node()];
            let mut literals = Vec::new();
            while let Some(node) = stack.pop() {
                if node.kind() == "func_literal" {
                    literals.push(node);
                }
                let mut cursor = node.walk();
                stack.extend(node.children(&mut cursor));
            }
            assert_eq!(literals.len(), 1, "fixture must contain a real literal");
            let literal_node = literals[0];
            let literal_symbols: Vec<_> = out
                .symbols
                .iter()
                .filter(|symbol| {
                    symbol.symbol_type == SymbolType::Function
                        && symbol.location.start_line == literal_node.start_position().row + 1
                        && symbol.location.start_column == literal_node.start_position().column
                })
                .collect();
            assert_eq!(literal_symbols.len(), 1, "anonymous declaration missing");
            let literal = literal_symbols[0];
            assert_eq!(
                literal.location.end_line,
                literal_node.end_position().row + 1
            );
            assert_eq!(
                literal.location.end_column,
                literal_node.end_position().column
            );
            assert_eq!(
                literal.qualified_name.as_deref(),
                Some("main.LiteralFactory.$lambda$0")
            );
            assert_eq!(literal.parameters.len(), 1);
            assert_eq!(literal.parameters[0].name, "value");
            assert_eq!(literal.parameters[0].param_type.as_deref(), Some("int"));
            assert_eq!(literal.return_type.as_deref(), Some("int"));
            let calls: Vec<_> = out
                .relations
                .iter()
                .filter(|relation| relation.relation_type == RelationType::Calls)
                .collect();
            assert_eq!(
                calls.len(),
                1,
                "creating a literal must not invoke its body"
            );
            let call = calls[0];
            assert_eq!(
                Some(call.from.as_str()),
                literal.qualified_name.as_deref(),
                "the inner call belongs to the anonymous body, not LiteralFactory"
            );
            let target = out
                .symbols
                .iter()
                .find(|symbol| symbol.qualified_name.as_deref() == Some("main.LiteralTarget"))
                .expect("named call target declaration");
            assert!(
                call.to == target.name
                    || Some(call.to.as_str()) == target.qualified_name.as_deref(),
                "inner call must name the actual target declaration"
            );
            assert_eq!(call.location.file, *path);
            assert_eq!(
                call.location.start_line,
                literal_node.start_position().row + 2
            );
            assert!(!call.indirect_call, "LiteralTarget is a named function");
        }
    }

    let tracker = rgctl_ast_coverage::AstCoverageTracker::global().expect("tracker installed");
    let summary = tracker
        .assert_all_exercised()
        .expect("every active Go AST kind in go-ast-coverage.json must be exercised");
    eprintln!("{summary}");
    let hotspots = tracker.unhandled_hotspots(10);
    eprintln!("go unhandled hotspots: {hotspots:?}");
}
