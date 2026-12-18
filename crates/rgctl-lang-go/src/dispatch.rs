//! Go method sets and declared receiver evidence collected once per file.
use rgctl_plugin_api::{
    CallDispatch, CallFileIndex, CallSignature, DispatchKind, GoBindingRole, HeritageKind,
    Relation, RelationType, SourceLocation, Symbol, SymbolType,
};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use smallvec::SmallVec;
use std::{borrow::Cow, collections::VecDeque, path::Path};
use tree_sitter::Node;

// Go compares struct tags by their unquoted byte sequence.
fn tag_bytes(literal: &str) -> Option<Vec<u8>> {
    if let Some(raw) = literal.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
        return Some(raw.bytes().filter(|&b| b != b'\r').collect());
    }
    let mut chars = literal.strip_prefix('"')?.strip_suffix('"')?.chars();
    let mut bytes = Vec::new();
    while let Some(c) = chars.next() {
        if c != '\\' {
            bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            continue;
        }
        let escape = chars.next()?;
        let byte = match escape {
            'a' => 7,
            'b' => 8,
            'f' => 12,
            'n' => 10,
            'r' => 13,
            't' => 9,
            'v' => 11,
            '\\' => b'\\',
            '"' => b'"',
            'x' | 'u' | 'U' | '0'..='7' => {
                let (base, digits, mut value) = match escape {
                    'x' => (16, 2, 0u32),
                    'u' => (16, 4, 0),
                    'U' => (16, 8, 0),
                    _ => (8, 2, escape.to_digit(8)?),
                };
                for _ in 0..digits {
                    value = value
                        .checked_mul(base)?
                        .checked_add(chars.next()?.to_digit(base)?)?;
                }
                if matches!(escape, 'u' | 'U') {
                    bytes.extend_from_slice(
                        char::from_u32(value)?.encode_utf8(&mut [0; 4]).as_bytes(),
                    );
                    continue;
                }
                u8::try_from(value).ok()?
            }
            _ => return None,
        };
        bytes.push(byte);
    }
    Some(bytes)
}

// Emit nested function types iteratively into `out`. Go function type identity ignores
// parameter/result names and treats one result with or without parentheses alike.
pub(crate) fn type_text(root: Node<'_>, source: &[u8]) -> String {
    let mut out = String::with_capacity(32);
    type_text_into(root, source, &mut out);
    out
}

fn type_text_into(root: Node<'_>, source: &[u8], out: &mut String) {
    if root.child_count() == 0 {
        out.push_str(root.utf8_text(source).unwrap_or_default());
        return;
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    enum Part<'a> {
        Node(Node<'a>),
        Text(&'a str),
        Tag(Node<'a>),
        StartList,
        EndParameter(usize),
        EndList,
        EndMembers,
    }
    let start_len = out.len();
    let mut work: SmallVec<[Part<'_>; 16]> = smallvec::smallvec![Part::Node(root)];
    // Render each parameter type once, even in func(a,b func(c,d ...)).
    let mut lists: Vec<(usize, Vec<(String, usize)>)> = Vec::new();
    let budget = root
        .end_byte()
        .saturating_sub(root.start_byte())
        .saturating_mul(8)
        .max(65536);
    let mut steps = 0usize;
    while let Some(part) = work.pop() {
        steps += 1;
        if steps > budget || out.len() - start_len > budget {
            out.truncate(start_len);
            out.push_str("0goUnknownType");
            return;
        }
        let node = match part {
            Part::Tag(tag) => {
                if let Some(bytes) = tag.utf8_text(source).ok().and_then(tag_bytes) {
                    if !bytes.is_empty() {
                        out.push('"');
                        out.reserve(bytes.len() * 2 + 1);
                        for byte in bytes {
                            out.push(HEX[(byte >> 4) as usize] as char);
                            out.push(HEX[(byte & 0x0f) as usize] as char);
                        }
                        out.push('"');
                    }
                } else {
                    out.truncate(start_len);
                    out.push_str("0goUnknownType");
                    return;
                }
                continue;
            }
            Part::Text(s) => {
                out.push_str(s);
                continue;
            }
            Part::StartList => {
                lists.push((out.len(), Vec::new()));
                continue;
            }
            Part::EndParameter(count) => {
                if let Some((start, runs)) = lists.last_mut() {
                    let ty = out.split_off(*start);
                    if let Some((previous, n)) = runs.last_mut()
                        && previous == &ty
                    {
                        *n += count;
                    } else {
                        runs.push((ty, count));
                    }
                }
                continue;
            }
            Part::EndMembers => {
                if let Some((_, mut members)) = lists.pop() {
                    members.sort_unstable();
                    for (member, _) in members {
                        out.push_str(&member);
                        out.push(';');
                    }
                }
                continue;
            }
            Part::EndList => {
                if let Some((_, runs)) = lists.pop() {
                    use std::fmt::Write as _;
                    for (i, (ty, n)) in runs.into_iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        if n > 1 {
                            let _ = write!(out, "#{n}:");
                        }
                        out.push_str(&ty);
                    }
                }
                continue;
            }
            Part::Node(n) => n,
        };
        match node.kind() {
            "channel_type" => {
                let mut cursor = node.walk();
                let mut tokens = node.children(&mut cursor).filter(|n| !n.is_extra());
                let first = tokens.next();
                let second = tokens.next();
                let direction = if first.is_some_and(|n| n.kind() == "<-") {
                    "<-chan("
                } else if second.is_some_and(|n| n.kind() == "<-") {
                    "chan<-("
                } else {
                    "chan("
                };
                out.push_str(direction);
                work.push(Part::Text(")"));
                if let Some(ty) = node.child_by_field_name("value") {
                    work.push(Part::Node(ty));
                }
            }
            "struct_type" => {
                out.push_str("struct{");
                let at = work.len();
                if let Some(list) = node
                    .named_children(&mut node.walk())
                    .find(|n| n.kind() == "field_declaration_list")
                {
                    for field in list.named_children(&mut list.walk()) {
                        let Some(ty) = field.child_by_field_name("type") else {
                            continue;
                        };
                        let names: SmallVec<[Node<'_>; 2]> = field
                            .children_by_field_name("name", &mut field.walk())
                            .collect();
                        let pointer = field
                            .children(&mut field.walk())
                            .find(|c| !c.is_extra())
                            .is_some_and(|c| c.kind() == "*");
                        for name in names
                            .iter()
                            .copied()
                            .map(Some)
                            .chain(names.is_empty().then_some(None))
                        {
                            if let Some(name) = name {
                                // A quoted field name is not a reference to a package type.
                                work.push(Part::Text("'"));
                                work.push(Part::Node(name));
                                work.push(Part::Text("':"));
                            } else if pointer {
                                work.push(Part::Text("*"));
                            }
                            work.push(Part::Node(ty));
                            if let Some(tag) = field.child_by_field_name("tag") {
                                work.push(Part::Tag(tag));
                            }
                            work.push(Part::Text(";"));
                        }
                    }
                }
                work.push(Part::Text("}"));
                work[at..].reverse();
            }
            "parenthesized_type" => {
                if let Some(inner) = node
                    .named_children(&mut node.walk())
                    .find(|n| n.kind() != "comment")
                {
                    work.push(Part::Node(inner));
                }
            }
            "array_type" => {
                if let Some(element) = node.child_by_field_name("element") {
                    work.push(Part::Node(element));
                }
                out.push('[');
                if let Some(length) = node.child_by_field_name("length") {
                    let literal = length.utf8_text(source).unwrap_or_default();
                    if length.kind() == "int_literal"
                        && literal.bytes().all(|b| b.is_ascii_digit())
                        && (literal == "0" || !literal.starts_with('0'))
                    {
                        out.push_str(literal);
                    } else {
                        // Constant expressions can depend on imported declarations or
                        // target word size. Keep the dimension open for matching.
                        out.push_str("0goArrayLen");
                    }
                }
                out.push(']');
            }
            "interface_type" => {
                if node
                    .named_children(&mut node.walk())
                    .any(|m| !matches!(m.kind(), "method_elem" | "method_spec" | "comment"))
                {
                    // The embedded method set can come from a different file or module.
                    out.push_str("0goEmbeddedInterface");
                    continue;
                }
                out.push_str("interface{");
                let at = work.len();
                work.push(Part::StartList);
                for member in node
                    .named_children(&mut node.walk())
                    .filter(|n| n.kind() != "comment")
                {
                    work.push(Part::Node(member));
                    work.push(Part::EndParameter(1));
                }
                work.push(Part::EndMembers);
                work.push(Part::Text("}"));
                work[at..].reverse();
            }
            "method_elem" => {
                work.push(Part::Text(")"));
                if let Some(result) = node.child_by_field_name("result") {
                    work.push(Part::Node(result));
                }
                work.push(Part::Text(")("));
                if let Some(params) = node.child_by_field_name("parameters") {
                    work.push(Part::Node(params));
                }
                work.push(Part::Text("("));
                if let Some(name) = node.child_by_field_name("name") {
                    work.push(Part::Node(name));
                }
            }
            "function_type" => {
                work.push(Part::Text(")"));
                if let Some(result) = node.child_by_field_name("result") {
                    work.push(Part::Node(result));
                }
                work.push(Part::Text(")("));
                if let Some(params) = node.child_by_field_name("parameters") {
                    work.push(Part::Node(params));
                }
                work.push(Part::Text("func("));
            }
            "parameter_list" => {
                let at = work.len();
                work.push(Part::StartList);
                for p in node.named_children(&mut node.walk()) {
                    let Some(t) = p.child_by_field_name("type") else {
                        continue;
                    };
                    let count = p
                        .children_by_field_name("name", &mut p.walk())
                        .count()
                        .max(1);
                    if p.kind() == "variadic_parameter_declaration" {
                        work.push(Part::Text("..."));
                    }
                    work.push(Part::Node(t));
                    work.push(Part::EndParameter(count));
                }
                work.push(Part::EndList);
                work[at..].reverse();
            }
            "comment" => {}
            _ if node.child_count() == 0
                || matches!(
                    node.kind(),
                    "raw_string_literal" | "interpreted_string_literal"
                ) =>
            {
                out.push_str(node.utf8_text(source).unwrap_or_default())
            }
            _ => {
                let at = work.len();
                work.extend(node.children(&mut node.walk()).map(Part::Node));
                work[at..].reverse();
            }
        }
    }
}

/// Parameter names do not participate in Go method contracts; results and
/// variadic markers do. This evidence never changes a declaration's node ID.
pub(crate) fn contract(node: Node<'_>, source: &[u8]) -> String {
    fn write_list(node: Node<'_>, source: &[u8], variadic: bool, out: &mut String) {
        let mut first = true;
        for parameter in node.named_children(&mut node.walk()) {
            if !matches!(
                parameter.kind(),
                "parameter_declaration" | "variadic_parameter_declaration"
            ) {
                continue;
            }
            let Some(ty) = parameter.child_by_field_name("type") else {
                continue;
            };
            let count = parameter
                .children_by_field_name("name", &mut parameter.walk())
                .count()
                .max(1);
            if !first {
                out.push(',');
            }
            first = false;
            let start = out.len();
            if variadic && parameter.kind() == "variadic_parameter_declaration" {
                out.push_str("...");
            }
            type_text_into(ty, source, out);
            let end = out.len();
            if count > 1 {
                let len = end - start;
                out.reserve((len + 1) * (count - 1));
                for _ in 1..count {
                    out.push(',');
                    out.extend_from_within(start..end);
                }
            }
        }
    }
    let mut out = String::with_capacity(48);
    out.push('(');
    if let Some(params) = node.child_by_field_name("parameters") {
        write_list(params, source, true, &mut out);
    }
    out.push_str(")->(");
    if let Some(res) = node.child_by_field_name("result") {
        if res.kind() == "parameter_list" {
            write_list(res, source, false, &mut out);
        } else {
            type_text_into(res, source, &mut out);
        }
    }
    out.push(')');
    out
}

#[derive(Clone, Copy)]
struct TypeRef<'a> {
    name: &'a str,
    pointer: bool,
}
fn type_ref(raw: &str) -> Option<TypeRef<'_>> {
    let mut raw = raw.trim();
    let pointer = raw.starts_with('*');
    raw = raw.trim_start_matches('*').trim();
    raw = raw.split('[').next()?.trim();
    (!raw.is_empty()).then_some(TypeRef { name: raw, pointer })
}
struct Method<'a> {
    pointer: bool,
    contract: &'a str,
}
struct TypeFacts<'a> {
    qualified: Box<str>,
    origin: usize,
    interface: bool,
    fields: HashMap<&'a str, TypeRef<'a>>,
    embeds: Vec<TypeRef<'a>>,
    methods: HashMap<&'a str, Method<'a>>,
}
struct Receiver<'a> {
    ty: TypeRef<'a>,
    expression: bool,
    addressable: bool,
}

#[derive(Clone, Copy)]
enum MethodLookup<'a> {
    None,
    One(&'a Method<'a>),
    Ambiguous,
}

impl<'a> MethodLookup<'a> {
    const fn is_empty(self) -> bool {
        matches!(self, Self::None)
    }
    const fn unique(self) -> Option<&'a Method<'a>> {
        match self {
            Self::One(m) => Some(m),
            Self::None | Self::Ambiguous => None,
        }
    }
}

pub(crate) struct Dispatch<'a> {
    module: &'a str,
    types: HashMap<&'a str, TypeFacts<'a>>,
    order: Vec<&'a str>,
    bindings: HashMap<(usize, &'a str), TypeRef<'a>>,
    generic_types: HashMap<(usize, &'a str), Option<TypeRef<'a>>>,
    unknown_bindings: HashSet<(usize, &'a str)>,
    ambiguous_types: HashSet<&'a str>,
}
impl<'a> Dispatch<'a> {
    pub(crate) fn from_collected(
        root_start_byte: usize,
        collected: &[(Node<'_>, Option<usize>)],
        source: &'a [u8],
        symbols: &'a [Symbol],
        module: &'a str,
    ) -> Self {
        let mut this = Self {
            module,
            types: HashMap::default(),
            order: Vec::new(),
            bindings: HashMap::default(),
            generic_types: HashMap::default(),
            unknown_bindings: HashSet::default(),
            ambiguous_types: HashSet::default(),
        };
        for symbol in symbols
            .iter()
            .filter(|s| matches!(s.symbol_type, SymbolType::Struct | SymbolType::Interface))
        {
            let name = symbol.name.as_str();
            let mut fields = HashMap::default();
            let mut embeds = Vec::new();
            for field in &symbol.fields {
                if let Some(ty) = field.field_type.as_deref().and_then(type_ref) {
                    fields.insert(field.name.as_str(), ty);
                    if field.visibility.as_deref() == Some("embedded") {
                        embeds.push(ty);
                    }
                }
            }
            if this.types.contains_key(name) {
                this.ambiguous_types.insert(name);
            } else {
                this.order.push(name);
            }
            this.types.insert(
                name,
                TypeFacts {
                    qualified: symbol
                        .qualified_name
                        .as_deref()
                        .map(Box::<str>::from)
                        .unwrap_or_else(|| {
                            if module.is_empty() {
                                name.into()
                            } else {
                                format!("{module}.{name}").into()
                            }
                        }),
                    origin: root_start_byte,
                    interface: symbol.symbol_type == SymbolType::Interface,
                    fields,
                    embeds,
                    methods: HashMap::default(),
                },
            );
        }
        let returns: HashMap<_, _> = symbols
            .iter()
            .filter(|s| s.symbol_type == SymbolType::Function)
            .filter_map(|s| {
                s.return_type
                    .as_deref()
                    .and_then(type_ref)
                    .map(|ty| (s.name.as_str(), ty))
            })
            .collect();
        let mut pointer_methods = HashMap::default();
        for &(node, body) in collected {
            match node.kind() {
                "function_declaration" | "method_declaration" | "func_literal" => {
                    let mut generic: HashMap<&'a str, Option<TypeRef<'a>>> = HashMap::default();
                    if let Some(parameters) = node.child_by_field_name("type_parameters") {
                        for parameter in parameters.named_children(&mut parameters.walk()) {
                            let bound = parameter
                                .child_by_field_name("type")
                                .and_then(|ty| ty.utf8_text(source).ok())
                                .and_then(type_ref)
                                .filter(|ty| {
                                    this.types.get(ty.name).is_some_and(|facts| facts.interface)
                                });
                            for name in
                                parameter.children_by_field_name("name", &mut parameter.walk())
                            {
                                if let Ok(name) = name.utf8_text(source) {
                                    generic.insert(name, bound);
                                    this.generic_types.insert((node.start_byte(), name), bound);
                                }
                            }
                        }
                    }

                    if let Some(body) = body {
                        for field in ["receiver", "parameters"] {
                            if let Some(list) = node.child_by_field_name(field) {
                                for parameter in list.named_children(&mut list.walk()) {
                                    let Some(ty) = parameter
                                        .child_by_field_name("type")
                                        .and_then(|n| n.utf8_text(source).ok())
                                        .and_then(type_ref)
                                    else {
                                        continue;
                                    };
                                    for name in parameter
                                        .children_by_field_name("name", &mut parameter.walk())
                                    {
                                        if let Ok(name) = name.utf8_text(source) {
                                            if !generic.is_empty() {
                                                match generic.get(ty.name) {
                                                    Some(Some(bound)) => {
                                                        this.bindings.insert((body, name), *bound);
                                                    }
                                                    Some(None) => {
                                                        this.unknown_bindings.insert((body, name));
                                                    }
                                                    None => {
                                                        this.bindings.insert((body, name), ty);
                                                    }
                                                }
                                            } else {
                                                this.bindings.insert((body, name), ty);
                                            }
                                        }
                                    }
                                    if field == "receiver" {
                                        pointer_methods.insert(node.start_byte(), ty.pointer);
                                    }
                                }
                            }
                        }
                    }
                }
                "type_spec" => {
                    if let (Some(name), Some(ty)) = (
                        node.child_by_field_name("name")
                            .and_then(|n| n.utf8_text(source).ok()),
                        node.child_by_field_name("type"),
                    ) {
                        if let Some(facts) = this.types.get_mut(name) {
                            facts.origin = if body.is_none() {
                                root_start_byte
                            } else {
                                node.start_byte()
                            };
                        }
                        if ty.kind() == "interface_type" {
                            if let Some(facts) = this.types.get_mut(name) {
                                for element in ty.named_children(&mut ty.walk()).filter(|n| {
                                    n.kind() != "method_elem" && n.kind() != "method_spec"
                                }) {
                                    let raw = element.utf8_text(source).unwrap_or("").trim();
                                    // Type unions and constraints are not named embedded interfaces.
                                    if !raw.contains(['|', '~', '{'])
                                        && let Some(embed) = type_ref(raw)
                                    {
                                        facts.embeds.push(embed);
                                    }
                                }
                            }
                        }
                    }
                }
                "var_spec" | "short_var_declaration" => {
                    let explicit = node
                        .child_by_field_name("type")
                        .and_then(|n| n.utf8_text(source).ok())
                        .and_then(type_ref);
                    let value = node
                        .child_by_field_name("value")
                        .or_else(|| node.child_by_field_name("right"))
                        .and_then(|n| n.named_child(0));
                    let inferred = explicit.or_else(|| {
                        value.and_then(|n| Self::initializer_type(n, source, &returns))
                    });
                    if let Some(ty) = inferred {
                        let origin = if body.is_none() {
                            root_start_byte
                        } else {
                            node.end_byte()
                        };
                        if node.kind() == "var_spec" {
                            for name in node.children_by_field_name("name", &mut node.walk()) {
                                if let Ok(name) = name.utf8_text(source) {
                                    this.bindings.insert((origin, name), ty);
                                }
                            }
                        } else if let Some(left) = node.child_by_field_name("left") {
                            for name in left
                                .named_children(&mut left.walk())
                                .filter(|n| n.kind() == "identifier")
                            {
                                if let Ok(name) = name.utf8_text(source) {
                                    this.bindings.insert((origin, name), ty);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for symbol in symbols
            .iter()
            .filter(|s| s.symbol_type == SymbolType::Function)
        {
            let Some(owner) = symbol.dispatch_owner.as_deref().or_else(|| {
                symbol
                    .metadata
                    .get("receiver_type")
                    .and_then(|v| v.as_str())
            }) else {
                continue;
            };
            let Some(facts) = this.types.get_mut(owner) else {
                continue;
            };
            let Some(contract) = symbol.override_identity_str() else {
                continue;
            };
            let pointer = symbol
                .start_byte
                .and_then(|start| pointer_methods.get(&(start as usize)))
                .copied()
                .unwrap_or(false);
            facts
                .methods
                .insert(&symbol.name, Method { pointer, contract });
        }
        this
    }
    fn initializer_type(
        node: Node<'_>,
        source: &'a [u8],
        returns: &HashMap<&'a str, TypeRef<'a>>,
    ) -> Option<TypeRef<'a>> {
        let mut node = node;
        let mut pointer = false;
        for _ in 0..2048 {
            match node.kind() {
                "parenthesized_expression" => node = node.named_child(0)?,
                "unary_expression"
                    if node
                        .child_by_field_name("operator")?
                        .utf8_text(source)
                        .ok()?
                        == "&" =>
                {
                    pointer = true;
                    node = node.child_by_field_name("operand")?;
                }
                "composite_literal" => {
                    let mut ty =
                        type_ref(node.child_by_field_name("type")?.utf8_text(source).ok()?)?;
                    ty.pointer |= pointer;
                    return Some(ty);
                }
                "call_expression" => {
                    return returns
                        .get(
                            node.child_by_field_name("function")?
                                .utf8_text(source)
                                .ok()?,
                        )
                        .copied();
                }
                _ => return None,
            }
        }
        None
    }
    fn receiver(
        &self,
        mut node: Node<'_>,
        source: &'a [u8],
        bindings: &CallFileIndex<'_>,
    ) -> Option<Receiver<'a>> {
        let mut fields: SmallVec<[&'a str; 4]> = SmallVec::new();
        let mut pointer = false;
        for _ in 0..2048 {
            match node.kind() {
                "parenthesized_expression" => node = node.named_child(0)?,
                "unary_expression"
                    if node
                        .child_by_field_name("operator")?
                        .utf8_text(source)
                        .ok()?
                        == "*" =>
                {
                    pointer = true;
                    node = node.child_by_field_name("operand")?;
                }
                "unary_expression"
                    if node
                        .child_by_field_name("operator")?
                        .utf8_text(source)
                        .ok()?
                        == "&" =>
                {
                    pointer = true;
                    node = node.child_by_field_name("operand")?;
                }
                "composite_literal" => {
                    let mut ty_node = node.child_by_field_name("type")?;
                    if ty_node.kind() == "pointer_type" {
                        pointer = true;
                        ty_node = ty_node.named_child(0)?;
                    }
                    if ty_node.kind() != "type_identifier" {
                        return None;
                    }
                    let name = ty_node.utf8_text(source).ok()?.trim();
                    if !self.types.contains_key(name) || self.ambiguous_types.contains(name) {
                        return None;
                    }
                    let mut ty = TypeRef { name, pointer };
                    for field in fields.iter().rev() {
                        ty = *self.types.get(ty.name)?.fields.get(field)?;
                    }
                    return Some(Receiver {
                        ty,
                        expression: false,
                        addressable: pointer,
                    });
                }
                "call_expression" => {
                    let func = node.child_by_field_name("function")?;
                    if func.kind() == "identifier" {
                        let fn_name = func.utf8_text(source).ok()?.trim();
                        if let Some(rest) = fn_name.strip_prefix("New")
                            && self.types.contains_key(rest)
                            && !self.ambiguous_types.contains(rest)
                        {
                            let mut ty = TypeRef {
                                name: rest,
                                pointer: true,
                            };
                            for field in fields.iter().rev() {
                                ty = *self.types.get(ty.name)?.fields.get(field)?;
                            }
                            return Some(Receiver {
                                ty,
                                expression: false,
                                addressable: true,
                            });
                        }
                        return None;
                    }
                    if func.kind() == "selector_expression" {
                        let method = func
                            .child_by_field_name("field")?
                            .utf8_text(source)
                            .ok()?
                            .trim();
                        if rgctl_plugin_helpers::is_fluent_builder_method(method) {
                            node = func.child_by_field_name("operand")?;
                            continue;
                        }
                    }
                    return None;
                }
                "selector_expression" => {
                    fields.push(node.child_by_field_name("field")?.utf8_text(source).ok()?);
                    node = node.child_by_field_name("operand")?;
                }
                "identifier" | "type_identifier" => {
                    let name = node.utf8_text(source).ok()?;
                    let expression = bindings.go_binding_role(name, node.start_byte())
                        == Some(GoBindingRole::Type);
                    let origin = bindings.go_binding_origin(name, node.start_byte())?;
                    let mut ty = if expression {
                        if let Some(bound) = self.generic_types.get(&(origin, name)) {
                            (*bound)?
                        } else {
                            let facts = self.types.get(name)?;
                            if facts.origin != origin || self.ambiguous_types.contains(name) {
                                return None;
                            }
                            TypeRef { name, pointer }
                        }
                    } else {
                        *self.bindings.get(&(origin, name))?
                    };
                    if expression && !self.types.contains_key(ty.name) {
                        return None;
                    }
                    for field in fields.iter().rev() {
                        ty = *self.types.get(ty.name)?.fields.get(field)?;
                    }
                    return Some(Receiver {
                        ty,
                        expression,
                        addressable: !expression,
                    });
                }
                _ => return None,
            }
        }
        None
    }
    // Return nearest match state. A duplicate promoted path remains ambiguous,
    // even when both paths reach the same source method.
    fn method_set(&self, root: TypeRef<'a>, name: &str, addressable: bool) -> MethodLookup<'_> {
        let initial_ptr = root.pointer || addressable;
        let Some(root_facts) = self.types.get(root.name) else {
            return MethodLookup::None;
        };
        if let Some(method) = root_facts.methods.get(name) {
            return if !method.pointer || initial_ptr {
                MethodLookup::One(method)
            } else {
                MethodLookup::None
            };
        }
        if root_facts.embeds.is_empty() {
            return MethodLookup::None;
        }
        let mut layer: SmallVec<[(&'a str, bool); 4]> = root_facts
            .embeds
            .iter()
            .map(|e| (e.name, initial_ptr || e.pointer))
            .collect();
        let mut visited: HashSet<(&'a str, bool)> = HashSet::default();
        visited.insert((root.name, initial_ptr));
        let mut next: SmallVec<[(&'a str, bool); 4]> = SmallVec::new();
        for _ in 0..2048 {
            if layer.is_empty() {
                return MethodLookup::None;
            }
            let mut found = MethodLookup::None;
            next.clear();
            for &(owner, pointer) in &layer {
                let Some(facts) = self.types.get(owner) else {
                    continue;
                };
                if let Some(method) = facts.methods.get(name) {
                    if !method.pointer || pointer {
                        found = match found {
                            MethodLookup::None => MethodLookup::One(method),
                            MethodLookup::One(_) | MethodLookup::Ambiguous => {
                                MethodLookup::Ambiguous
                            }
                        };
                    } else {
                        return MethodLookup::None;
                    }
                }
                if visited.insert((owner, pointer)) {
                    for embedded in &facts.embeds {
                        next.push((embedded.name, pointer || embedded.pointer));
                    }
                }
            }
            if !found.is_empty() {
                return found;
            }
            std::mem::swap(&mut layer, &mut next);
        }
        MethodLookup::None
    }
    /// Checks direct fields and fields promoted through embedded structs/types.
    fn has_field(&self, root: &'a str, name: &str) -> bool {
        let Some(root_facts) = self.types.get(root) else {
            return false;
        };
        if root_facts.fields.contains_key(name) {
            return true;
        }
        if root_facts.embeds.is_empty() {
            return false;
        }
        let mut queue: VecDeque<&'a str> = root_facts.embeds.iter().map(|e| e.name).collect();
        let mut visited: HashSet<&'a str> = HashSet::default();
        visited.insert(root);
        for _ in 0..2048 {
            let Some(owner) = queue.pop_front() else {
                return false;
            };
            if !visited.insert(owner) {
                continue;
            }
            let Some(facts) = self.types.get(owner) else {
                continue;
            };
            if facts.fields.contains_key(name) {
                return true;
            }
            for embedded in &facts.embeds {
                queue.push_back(embedded.name);
            }
        }
        false
    }
    pub(crate) fn annotate(
        &self,
        call: Node<'_>,
        source: &'a [u8],
        bindings: &CallFileIndex<'_>,
        signature: &mut CallSignature,
        relations: &mut [Relation],
    ) {
        let Some(function) = call.child_by_field_name("function") else {
            return;
        };
        if function.kind() != "selector_expression" {
            return;
        }
        let Some(operand) = function.child_by_field_name("operand") else {
            return;
        };
        let Some(receiver) = self.receiver(operand, source, bindings) else {
            // A known lexical type/value without receiver evidence must not
            // fall through to a globally same-spelled nominal declaration.
            let mut base = operand;
            for _ in 0..2048 {
                if matches!(base.kind(), "parenthesized_expression" | "unary_expression") {
                    if let Some(inner) = base
                        .child_by_field_name("operand")
                        .or_else(|| base.named_child(0))
                    {
                        base = inner;
                        continue;
                    }
                }
                break;
            }
            if let Ok(name) = base.utf8_text(source) {
                let origin = bindings.go_binding_origin(name, base.start_byte());
                let unknown = origin.is_some_and(|origin| {
                    self.unknown_bindings.contains(&(origin, name))
                        || self
                            .generic_types
                            .get(&(origin, name))
                            .is_some_and(Option::is_none)
                }) || self.ambiguous_types.contains(name);
                if unknown {
                    for relation in relations {
                        relation.indirect_call = true;
                        relation.dispatch = None;
                    }
                }
            }
            return;
        };
        let Some(name) = function
            .child_by_field_name("field")
            .and_then(|n| n.utf8_text(source).ok())
        else {
            return;
        };
        let available = self.method_set(receiver.ty, name, receiver.addressable);
        if available.is_empty() && self.has_field(receiver.ty.name, name) {
            for relation in relations {
                relation.indirect_call = true;
                relation.dispatch = None;
            }
            return;
        }
        let qualified = self.qualified(receiver.ty.name);
        if receiver.expression && !signature.arguments.is_empty() {
            signature.arguments.remove(0);
        }
        for relation in relations {
            if relation.relation_type != RelationType::Calls {
                continue;
            }
            let target = format!("{}.{name}", receiver.ty.name);
            relation.to_qualified_hint = Some(target.clone());
            relation.to = target;
            relation.to_type_hint = Some(receiver.ty.name.to_owned());
            relation.dispatch = Some(Box::new(CallDispatch {
                kind: DispatchKind::Receiver,
                owner: qualified.as_ref().into(),
                selector: None,
            }));
            relation.indirect_call = receiver.expression && available.is_empty();
        }
    }
    pub(crate) fn emit_hierarchy(&self, path: &Path, relations: &mut Vec<Relation>) {
        let location = SourceLocation {
            file: path.to_string_lossy().into_owned(),
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 0,
        };
        let mut interface_contracts: Vec<(&str, Vec<(&str, &str)>)> = Vec::new();
        for &required_name in &self.order {
            if !self
                .types
                .get(required_name)
                .is_some_and(|facts| facts.interface)
            {
                continue;
            }
            let mut names = HashSet::default();
            let mut pending = vec![required_name];
            let mut seen = HashSet::default();
            let mut steps = 0usize;
            while let Some(owner) = pending.pop() {
                if steps >= 2048 {
                    break;
                }
                steps += 1;
                if !seen.insert(owner) {
                    continue;
                }
                if let Some(facts) = self.types.get(owner) {
                    names.extend(facts.methods.keys().copied());
                    pending.extend(facts.embeds.iter().map(|t| t.name));
                }
            }
            if names.is_empty() {
                continue;
            }
            let mut contracts = Vec::with_capacity(names.len());
            let mut valid = true;
            for method in names {
                let Some(expected) = self
                    .method_set(
                        TypeRef {
                            name: required_name,
                            pointer: false,
                        },
                        method,
                        false,
                    )
                    .unique()
                else {
                    valid = false;
                    break;
                };
                contracts.push((method, expected.contract));
            }
            if valid {
                interface_contracts.push((required_name, contracts));
            }
        }
        for name in &self.order {
            let Some(facts) = self.types.get(name) else {
                continue;
            };
            for embed in &facts.embeds {
                relations.push(Relation {
                    from: (*name).into(),
                    to: embed.name.into(),
                    relation_type: RelationType::Extends,
                    location: location.clone(),
                    heritage_kind: Some(if facts.interface {
                        HeritageKind::Interface
                    } else {
                        HeritageKind::Embedding
                    }),
                    to_qualified_hint: Some(self.qualified(embed.name).into_owned()),
                    language: Some("go".into()),
                    ..Default::default()
                });
            }
            if facts.interface {
                continue;
            }
            for (required_name, required_contracts) in &interface_contracts {
                // Implements links nominal declarations: either T or *T can
                // supply the contract. Call eligibility is checked separately.
                let satisfied = required_contracts
                    .iter()
                    .all(|(method, expected_contract)| {
                        self.method_set(
                            TypeRef {
                                name,
                                pointer: true,
                            },
                            method,
                            false,
                        )
                        .unique()
                        .is_some_and(|actual| actual.contract == *expected_contract)
                    });
                if satisfied {
                    relations.push(Relation {
                        from: (*name).into(),
                        to: (*required_name).into(),
                        relation_type: RelationType::Implements,
                        location: location.clone(),
                        heritage_kind: Some(HeritageKind::Interface),
                        to_qualified_hint: Some(self.qualified(required_name).into_owned()),
                        language: Some("go".into()),
                        ..Default::default()
                    });
                }
            }
        }
    }
    fn qualified<'b>(&'b self, name: &'b str) -> Cow<'b, str> {
        if let Some(known) = self.types.get(name) {
            Cow::Borrowed(known.qualified.as_ref())
        } else if self.module.is_empty() {
            Cow::Borrowed(name)
        } else {
            Cow::Owned(format!("{}.{}", self.module, name))
        }
    }
}

// Go's internal/syslist also recognizes retired ports for filename selection.
fn go_build_constraint(path: &Path, header: &[u8], imports_c: bool) -> Option<Box<str>> {
    const OS: &[&str] = &[
        "aix",
        "android",
        "darwin",
        "dragonfly",
        "freebsd",
        "hurd",
        "illumos",
        "ios",
        "js",
        "linux",
        "nacl",
        "netbsd",
        "openbsd",
        "plan9",
        "solaris",
        "wasip1",
        "windows",
        "zos",
    ];
    const ARCH: &[&str] = &[
        "386",
        "amd64",
        "amd64p32",
        "arm",
        "armbe",
        "arm64",
        "arm64be",
        "loong64",
        "mips",
        "mipsle",
        "mips64",
        "mips64le",
        "mips64p32",
        "mips64p32le",
        "ppc",
        "ppc64",
        "ppc64le",
        "riscv",
        "riscv64",
        "s390",
        "s390x",
        "sparc",
        "sparc64",
        "wasm",
    ];
    let mut conditions: SmallVec<[&str; 4]> = SmallVec::new();
    if imports_c {
        conditions.push("cgo");
    }
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        let stem = if let Some(stem) = stem.strip_suffix("_test") {
            conditions.push("_test");
            stem
        } else {
            stem
        };
        if let Some((head, last)) = stem.rsplit_once('_') {
            if ARCH.contains(&last) {
                conditions.push(last);
                if let Some((_, os)) = head.rsplit_once('_')
                    && OS.contains(&os)
                {
                    conditions.push(os);
                }
            } else if OS.contains(&last) {
                conditions.push(last);
            }
        }
    }
    if let Ok(header) = std::str::from_utf8(header) {
        let mut go_build: SmallVec<[&str; 2]> = SmallVec::new();
        let mut plus_build: SmallVec<[&str; 2]> = SmallVec::new();
        let mut pending_plus_build: SmallVec<[&str; 2]> = SmallVec::new();
        let mut in_block_comment = false;
        for raw_line in header.lines() {
            let line = raw_line.trim();
            if in_block_comment {
                if let Some((_, rest)) = line.split_once("*/") {
                    in_block_comment = false;
                    if rest.trim().is_empty() {
                        plus_build.extend(pending_plus_build.drain(..));
                    }
                }
                continue;
            }
            if line.is_empty() {
                plus_build.extend(pending_plus_build.drain(..));
                continue;
            }
            if line.starts_with("/*") {
                if !line.contains("*/") {
                    in_block_comment = true;
                }
                continue;
            }
            if line.starts_with("//go:build ") || line.starts_with("//go:build\t") {
                go_build.push(line);
            } else if line.starts_with("// +build ") || line.starts_with("// +build\t") {
                pending_plus_build.push(line);
            } else if !line.starts_with("//") {
                pending_plus_build.clear();
            }
        }
        // Per Go 1.17+ `go/build`: `//go:build` supersedes legacy `// +build` lines.
        if !go_build.is_empty() {
            conditions.extend(go_build);
        } else {
            conditions.extend(plus_build);
        }
    }
    (!conditions.is_empty()).then(|| conditions.join("\n").into_boxed_str())
}

/// Set owner facts after the existing naming pass without rewriting stable QNames.
pub(crate) fn finalize_symbols(symbols: &mut [Symbol], path: &Path, source: &[u8], root: Node<'_>) {
    let header_end = root
        .named_children(&mut root.walk())
        .find(|n| n.kind() == "package_clause")
        .map_or(0, |n| n.start_byte());
    let imports_c = symbols.iter().any(|s| {
        s.symbol_type == SymbolType::Import
            && matches!(s.qualified_name.as_deref(), Some("C" | "`C`"))
    });
    let constraint = go_build_constraint(path, &source[..header_end], imports_c);
    let mut blank_initializers = Vec::new();
    let mut init_functions = Vec::new();
    for symbol in symbols {
        if symbol.symbol_type == SymbolType::Function
            && symbol.dispatch_owner.is_some()
            && let Some(owner) = symbol
                .qualified_name
                .as_deref()
                .and_then(|qn| qn.rsplit_once('.').map(|(owner, _)| owner))
        {
            symbol.dispatch_owner = Some(owner.into());
            symbol.go_build_constraint.clone_from(&constraint);
        }
        if symbol.package_initializer && symbol.name == "_" {
            blank_initializers.push(symbol);
        } else if symbol.symbol_type == SymbolType::Function
            && symbol.dispatch_owner.is_none()
            && symbol.name == "init"
        {
            init_functions.push(symbol);
        }
    }
    // Package initialization enters each declaration, even when its name and
    // body repeat. Use declaration order so unrelated line edits preserve IDs.
    blank_initializers.sort_unstable_by_key(|symbol| symbol.start_byte);
    for (index, symbol) in blank_initializers.into_iter().enumerate() {
        symbol.identity_discriminator = Some(format!("blank-init-{index}").into());
    }
    init_functions.sort_unstable_by_key(|symbol| symbol.start_byte);
    for (index, symbol) in init_functions.into_iter().enumerate().skip(1) {
        symbol.identity_discriminator = Some(format!("init-{index}").into());
    }
}
