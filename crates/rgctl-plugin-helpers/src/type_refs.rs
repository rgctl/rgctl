//! Shared zero-allocation iterative type-annotation `RelationType::References` emitter
//! for Tier-1 language plugins (`#311` parity, `PRACTICES.md` P1/P10 compliant).

use rgctl_plugin_api::{Relation, RelationType, SourceLocation};
use std::borrow::Cow;
use tree_sitter::Node;

const MAX_TYPE_WALK_DEPTH: usize = 32;

/// Emit `RelationType::References` edges from `owner` to every user-defined type
/// referenced inside `root` (skipping primitives, single-letter generic parameters,
/// and common standard-library container/scalar types).
///
/// Reuses `stack` across calls within a file to avoid per-annotation heap allocations.
pub fn emit_type_refs<'a>(
    root: Node<'a>,
    owner: &str,
    language: &'static str,
    source: &[u8],
    file: &str,
    stack: &mut Vec<(Node<'a>, usize)>,
    relations: &mut Vec<Relation>,
) {
    if owner.is_empty() || is_skipped_type_node(root.kind()) {
        return;
    }
    // Fast path for wrapper nodes like TypeScript `type_annotation` (`: string`).
    let root = if root.kind() == "type_annotation" {
        let Some(inner) = root.named_child(0) else {
            return;
        };
        if is_skipped_type_node(inner.kind()) {
            return;
        }
        inner
    } else {
        root
    };
    let start_idx = relations.len();
    stack.clear();
    stack.push((root, 0));
    while let Some((cur, depth)) = stack.pop() {
        if depth > MAX_TYPE_WALK_DEPTH {
            continue;
        }
        let kind = cur.kind();
        if is_skipped_type_node(kind) {
            continue;
        }
        match kind {
            // Simple type identifiers across TS, Java, C#, Kotlin, Go, C++, Python.
            "type_identifier" | "simple_identifier" => {
                if let Ok(raw) = cur.utf8_text(source) {
                    let name = raw.trim();
                    if is_user_type_name(name)
                        && !already_emitted_in_call(&relations[start_idx..], name)
                    {
                        push_type_ref(owner, name, None, language, cur, file, relations);
                    }
                }
            }
            // Python, C#, and Kotlin use plain `identifier` inside type annotations.
            "identifier" if matches!(language, "python" | "csharp" | "kotlin") => {
                if let Ok(raw) = cur.utf8_text(source) {
                    let name = raw.trim();
                    if is_user_type_name(name)
                        && !already_emitted_in_call(&relations[start_idx..], name)
                    {
                        push_type_ref(owner, name, None, language, cur, file, relations);
                    }
                }
            }
            // Qualified / scoped type references (`pkg.Foo`, `ns::Foo`, `A.B`).
            "scoped_type_identifier"
            | "qualified_type"
            | "qualified_name"
            | "nested_type_identifier"
            | "attribute"
            | "member_expression" => {
                if let Ok(full_raw) = cur.utf8_text(source) {
                    let full = full_raw.trim();
                    // Strip trailing generic arguments if any (`pkg.Box<T>` -> leaf inside children).
                    if full.contains('<') || full.contains('[') {
                        push_named_children(cur, depth, stack);
                        continue;
                    }
                    let leaf = full.rsplit(['.', ':', '/']).next().unwrap_or(full).trim();
                    if is_user_type_name(leaf)
                        && !already_emitted_in_call(&relations[start_idx..], leaf)
                    {
                        let hint = (full != leaf
                            && !full.starts_with("std::")
                            && !full.starts_with("java."))
                        .then(|| full.to_string());
                        push_type_ref(owner, leaf, hint, language, cur, file, relations);
                    }
                }
            }
            // C++ / C `struct Foo` / `enum Bar` / `class Baz` specifiers without body.
            "struct_specifier" | "enum_specifier" | "class_specifier" | "union_specifier" => {
                if cur.child_by_field_name("body").is_none()
                    && let Some(name_node) = cur.child_by_field_name("name")
                {
                    stack.push((name_node, depth + 1));
                }
            }
            // Skip parameter/field names inside function types or object types; walk type children.
            "generic_type" | "generic_name" | "template_type" | "subscript" => {
                push_named_children(cur, depth, stack);
            }
            _ => {
                push_named_children(cur, depth, stack);
            }
        }
    }
}

#[inline]
fn already_emitted_in_call(emitted: &[Relation], name: &str) -> bool {
    emitted.iter().any(|r| r.to == name)
}

#[inline]
fn push_named_children<'a>(cur: Node<'a>, depth: usize, stack: &mut Vec<(Node<'a>, usize)>) {
    let mut c = cur.walk();
    for ch in cur.named_children(&mut c) {
        stack.push((ch, depth + 1));
    }
}

#[inline]
fn push_type_ref(
    owner: &str,
    name: &str,
    hint: Option<String>,
    language: &'static str,
    node: Node<'_>,
    file: &str,
    relations: &mut Vec<Relation>,
) {
    let start = node.start_position();
    let end = node.end_position();
    relations.push(Relation {
        from: owner.to_string(),
        to: name.to_string(),
        relation_type: RelationType::References,
        location: SourceLocation {
            file: file.to_string(),
            start_line: start.row + 1,
            end_line: end.row + 1,
            start_column: start.column + 1,
            end_column: end.column + 1,
        },
        language: Some(Cow::Borrowed(language)),
        to_qualified_hint: hint,
        ..Default::default()
    });
}

#[inline]
fn is_skipped_type_node(kind: &str) -> bool {
    matches!(
        kind,
        "primitive_type"
            | "predefined_type"
            | "builtin_type"
            | "sized_type_specifier"
            | "void_type"
            | "integral_type"
            | "floating_point_type"
            | "boolean_type"
            | "literal_type"
            | "string"
            | "number"
            | "integer"
            | "float"
            | "true"
            | "false"
            | "none"
            | "null"
            | "undefined"
            | "comment"
            | "line_comment"
            | "block_comment"
            | "annotation"
            | "marker_annotation"
            | "decorator"
    )
}

/// True when `name` looks like a user-defined type (starts with uppercase ASCII,
/// length >= 2, and not a ubiquitous stdlib/builtin type across Tier-1 ecosystems).
pub fn is_user_type_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_uppercase() {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return false;
    }
    !matches!(
        name,
        // Java / Kotlin / Scala / Groovy stdlib
        "Object"
            | "String"
            | "CharSequence"
            | "StringBuilder"
            | "StringBuffer"
            | "Integer"
            | "Long"
            | "Double"
            | "Float"
            | "Boolean"
            | "Character"
            | "Byte"
            | "Short"
            | "Void"
            | "Number"
            | "Class"
            | "Enum"
            | "Throwable"
            | "Exception"
            | "RuntimeException"
            | "IllegalArgumentException"
            | "IllegalStateException"
            | "NullPointerException"
            | "IOException"
            | "List"
            | "ArrayList"
            | "LinkedList"
            | "Set"
            | "HashSet"
            | "LinkedHashSet"
            | "TreeSet"
            | "Map"
            | "HashMap"
            | "LinkedHashMap"
            | "TreeMap"
            | "ConcurrentHashMap"
            | "Collection"
            | "Collections"
            | "Iterable"
            | "Iterator"
            | "Stream"
            | "Optional"
            | "CompletableFuture"
            | "Future"
            | "Supplier"
            | "Consumer"
            | "Function"
            | "Predicate"
            | "BiFunction"
            | "BiConsumer"
            | "Comparator"
            | "Comparable"
            | "Runnable"
            | "Callable"
            | "Serializable"
            | "Cloneable"
            | "AutoCloseable"
            | "Closeable"
            | "Path"
            | "File"
            | "InputStream"
            | "OutputStream"
            | "Reader"
            | "Writer"
            | "UUID"
            | "Instant"
            | "Duration"
            | "LocalDate"
            | "LocalTime"
            | "LocalDateTime"
            | "ZonedDateTime"
            | "OffsetDateTime"
            | "BigDecimal"
            | "BigInteger"
            | "Any"
            | "Unit"
            | "Nothing"
            | "Int"
            | "Char"
            | "UInt"
            | "ULong"
            | "UByte"
            | "UShort"
            | "Pair"
            | "Triple"
            | "Sequence"
            | "MutableList"
            | "MutableSet"
            | "MutableMap"
            | "MutableCollection"
            | "Array"
            | "IntArray"
            | "ByteArray"
            | "LongArray"
            // TypeScript / JavaScript builtins
            | "Promise"
            | "Record"
            | "Partial"
            | "Required"
            | "Readonly"
            | "ReadonlyArray"
            | "Pick"
            | "Omit"
            | "Exclude"
            | "Extract"
            | "NonNullable"
            | "ReturnType"
            | "Parameters"
            | "InstanceType"
            | "Awaited"
            | "Date"
            | "RegExp"
            | "Error"
            | "TypeError"
            | "RangeError"
            | "Symbol"
            | "WeakMap"
            | "WeakSet"
            | "Uint8Array"
            | "Int32Array"
            | "ArrayBuffer"
            | "Buffer"
            | "HTMLElement"
            | "Element"
            | "Document"
            | "Window"
            | "Event"
            // Python typing / builtins
            | "Dict"
            | "Tuple"
            | "Union"
            | "Mapping"
            | "MutableMapping"
            | "Type"
            | "Final"
            | "ClassVar"
            | "Literal"
            | "Annotated"
            | "Protocol"
            | "TypeVar"
            | "Generic"
            | "Self"
            | "None"
            | "True"
            | "False"
            | "Coroutine"
            | "AsyncIterator"
            | "AsyncIterable"
            | "Awaitable"
            | "Generator"
            // C# / .NET BCL
            | "Task"
            | "ValueTask"
            | "IEnumerable"
            | "IList"
            | "ICollection"
            | "IDictionary"
            | "ISet"
            | "IReadOnlyList"
            | "IReadOnlyCollection"
            | "IReadOnlyDictionary"
            | "IAsyncEnumerable"
            | "Dictionary"
            | "Action"
            | "Func"
            | "CancellationToken"
            | "Guid"
            | "DateTime"
            | "DateTimeOffset"
            | "TimeSpan"
            | "Decimal"
            | "Span"
            | "ReadOnlySpan"
            | "Memory"
            | "ReadOnlyMemory"
            | "IDisposable"
            | "IAsyncDisposable"
            | "IEquatable"
            | "IComparable"
            | "KeyValuePair"
            | "TypeCode"
            // Go / C++ common stdlib
            | "Context"
            | "Closer"
            | "Time"
            | "Mutex"
            | "RWMutex"
            | "WaitGroup"
            | "Stringer"
    )
}

/// True when `name` is a fluent builder / self-returning passthrough method name
/// across Java, Kotlin, C#, TypeScript, Go, and Rust (`with*`, `set*`, `add*`, `build`, `clone`, etc.).
pub fn is_fluent_builder_method(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "build"
            | "clone"
            | "copy"
            | "unwrap"
            | "expect"
            | "asref"
            | "as_ref"
            | "apply"
            | "also"
            | "configure"
            | "reset"
            | "clear"
    ) || lower.starts_with("with")
        || lower.starts_with("set")
        || lower.starts_with("add")
        || lower.starts_with("enable")
        || lower.starts_with("disable")
        || lower.starts_with("use")
        || lower.starts_with("append")
}

/// True when `name` is a static factory / constructor method name (`new*`, `create*`, `builder`, `of`, `from*`, `open*`, `default`).
pub fn is_factory_constructor_method(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "new"
            | "default"
            | "build"
            | "builder"
            | "create"
            | "open"
            | "empty"
            | "load"
            | "init"
            | "of"
            | "from"
            | "instance"
            | "getinstance"
            | "newinstance"
    ) || lower.starts_with("new_")
        || lower.starts_with("from_")
        || lower.starts_with("with_")
        || lower.starts_with("open_")
        || lower.starts_with("create")
        || lower.starts_with("newbuilder")
}
