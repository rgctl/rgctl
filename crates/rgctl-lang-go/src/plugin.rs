//! Go language plugin
//!
//! Extracts symbols, relationships, and complexity metrics from Go source code
//! using TreeSitter.

use crate::single_pass::{
    extract_all_single_pass, extract_all_single_pass_in_repo, go_ast_handlers,
};
use rgctl_plugin_api::*;
use rgctl_plugin_api::{Error, Result};
use std::path::Path;
use tree_sitter::Node;

pub(crate) fn package_name<'s>(root: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    root.named_children(&mut root.walk())
        .find(|n| n.kind() == "package_clause")
        .and_then(|n| n.named_child(0))
        .and_then(|n| n.utf8_text(source).ok())
}

/// Go language plugin
pub struct GoPlugin;

impl GoPlugin {
    /// Create a new Go plugin
    pub fn new() -> Result<Self> {
        Ok(Self)
    }

    pub(crate) fn extract_function(
        &self,
        node: Node,
        source: &[u8],
        file_path: &str,
        literal_name: Option<&str>,
    ) -> Result<Symbol> {
        let mut name = literal_name.map(str::to_owned);
        let mut parameters = Vec::new();
        let mut return_type = None;
        let mut receiver_name: Option<String> = None;
        let mut receiver_type: Option<String> = None;

        if let Some(name_node) = node.child_by_field_name("name") {
            name = Some(name_node.utf8_text(source)?.to_string());
        }

        if let Some(recv) = node.child_by_field_name("receiver") {
            let (rn, rt) = self.extract_receiver(recv, source)?;
            receiver_name = rn;
            receiver_type = rt;
        }

        if let Some(params) = node.child_by_field_name("parameters") {
            parameters = self.extract_parameters(params, source)?;
        }

        if let Some(result) = node.child_by_field_name("result") {
            return_type = Some(result.utf8_text(source)?.to_string());
        } else {
            // Fallback walk for older paths / free functions without field names
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "identifier" | "field_identifier" if name.is_none() => {
                        name = Some(child.utf8_text(source)?.to_string());
                    }
                    "parameter_list"
                        if parameters.is_empty() && node.kind() == "function_declaration" =>
                    {
                        parameters = self.extract_parameters(child, source)?;
                    }
                    "type_identifier" | "pointer_type" | "slice_type" | "qualified_type"
                        if return_type.is_none() =>
                    {
                        return_type = Some(child.utf8_text(source)?.to_string());
                    }
                    _ => {}
                }
            }
        }

        let name = name.ok_or_else(|| Error::ParseError {
            file: file_path.into(),
            line: node.start_position().row + 1,
            message: "Function missing name".to_string(),
        })?;

        let (qualified_name, metadata) =
            if let Some(type_name) = self.constructor_type_name(&name, return_type.as_deref()) {
                (
                    Some(format!("{type_name}.<init>")),
                    serde_json::json!({
                        "language": "go",
                        "is_constructor": true
                    }),
                )
            } else if let Some(rt) = receiver_type.as_ref() {
                let bare = rt
                    .trim_start_matches('*')
                    .split('[')
                    .next()
                    .unwrap_or(rt)
                    .trim()
                    .to_string();
                let mut meta = serde_json::json!({
                    "language": "go",
                    "receiver_type": bare,
                });
                if let Some(rn) = &receiver_name {
                    meta["receiver_name"] = serde_json::Value::String(rn.clone());
                }
                (Some(format!("{bare}.{name}")), meta)
            } else {
                (None, serde_json::json!({ "language": "go" }))
            };

        let mut symbol = Symbol {
            callable_member_kind: Some(if receiver_type.is_some() {
                rgctl_plugin_api::CallableMemberKind::Receiver
            } else {
                rgctl_plugin_api::CallableMemberKind::Free
            }),
            name: name.clone(),
            symbol_type: SymbolType::Function,
            qualified_name,
            location: SourceLocation {
                file: file_path.to_string(),
                start_line: node.start_position().row + 1,
                end_line: node.end_position().row + 1,
                start_column: node.start_position().column,
                end_column: node.end_position().column,
            },
            signature: Some(
                node.utf8_text(source)?
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string(),
            ),
            return_type,
            parameters,
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata,
            ..Default::default()
        };
        rgctl_plugin_helpers::record_symbol_spans(
            &mut symbol,
            node,
            node.child_by_field_name("name"),
        );
        symbol = rgctl_plugin_helpers::callable_identity::symbol(
            symbol,
            node,
            source,
            rgctl_plugin_helpers::callable_identity::Policy::Go,
        );
        symbol.callable_signature = Some(Box::new(crate::semantics::callable_signature(
            node, source, &symbol,
        )));
        if let Some(receiver) = receiver_type.as_deref() {
            symbol.dispatch_owner = Some(
                receiver
                    .trim_start_matches('*')
                    .split('[')
                    .next()
                    .unwrap_or(receiver)
                    .trim()
                    .into(),
            );
            symbol.override_identity = Some(crate::dispatch::contract(node, source).into());
        }

        Ok(symbol)
    }

    fn extract_receiver(
        &self,
        recv_list: Node,
        source: &[u8],
    ) -> Result<(Option<String>, Option<String>)> {
        let mut cursor = recv_list.walk();
        for child in recv_list.children(&mut cursor) {
            if child.kind() != "parameter_declaration" {
                continue;
            }
            let mut name = None;
            let mut ty = None;
            let mut c2 = child.walk();
            for part in child.children(&mut c2) {
                match part.kind() {
                    "identifier" => name = Some(part.utf8_text(source)?.to_string()),
                    "type_identifier" | "pointer_type" | "qualified_type" => {
                        ty = Some(part.utf8_text(source)?.to_string());
                    }
                    _ => {}
                }
            }
            if let Some(t) = child.child_by_field_name("type") {
                ty = Some(t.utf8_text(source)?.to_string());
            }
            if let Some(n) = child.child_by_field_name("name") {
                name = Some(n.utf8_text(source)?.to_string());
            }
            return Ok((name, ty));
        }
        Ok((None, None))
    }

    /// `NewXxx` returning `Xxx` or `*Xxx` → treat as constructor for `Xxx`.
    fn constructor_type_name(&self, name: &str, return_type: Option<&str>) -> Option<String> {
        let type_name = name.strip_prefix("New").filter(|s| !s.is_empty())?;
        let rt = return_type?.trim();
        let bare = rt.trim_start_matches('*').trim();
        if bare == type_name {
            Some(type_name.to_string())
        } else {
            None
        }
    }

    fn extract_parameters(&self, params_node: Node, source: &[u8]) -> Result<Vec<Parameter>> {
        let mut parameters = Vec::new();
        let mut cursor = params_node.walk();

        for child in params_node.children(&mut cursor) {
            if child.kind() == "parameter_declaration" {
                let mut names = Vec::new();
                let mut param_type = child
                    .child_by_field_name("type")
                    .and_then(|n| n.utf8_text(source).ok())
                    .map(str::to_string);
                let mut param_cursor = child.walk();

                for param_child in child.children(&mut param_cursor) {
                    match param_child.kind() {
                        "identifier" => {
                            names.push(param_child.utf8_text(source)?.to_string());
                        }
                        "type_identifier" | "pointer_type" | "slice_type" | "qualified_type"
                        | "map_type" | "channel_type" | "function_type" | "array_type"
                            if param_type.is_none() =>
                        {
                            param_type = Some(param_child.utf8_text(source)?.to_string());
                        }
                        _ => {}
                    }
                }

                // Go allows `func Foo(a, b int)` — one type shared by multiple names
                if names.is_empty() {
                    // unnamed parameter (rare in decls) — skip
                    continue;
                }
                for name in names {
                    parameters.push(Parameter {
                        name,
                        param_type: param_type.clone(),
                        default_value: None,
                    });
                }
            }
        }

        Ok(parameters)
    }

    pub(crate) fn extract_struct(
        &self,
        node: Node,
        source: &[u8],
        file_path: &str,
    ) -> Result<Symbol> {
        let mut cursor = node.walk();
        let mut name = None;
        let mut name_node = node.child_by_field_name("name");
        let mut fields = Vec::new();

        for child in node.children(&mut cursor) {
            match child.kind() {
                "type_identifier" => {
                    name = Some(child.utf8_text(source)?.to_string());
                    if name_node.is_none() {
                        name_node = Some(child);
                    }
                }
                "struct_type" => {
                    fields = self.extract_struct_fields(child, source)?;
                }
                _ => {}
            }
        }

        let name = name.ok_or_else(|| Error::ParseError {
            file: file_path.into(),
            line: node.start_position().row + 1,
            message: "Struct missing name".to_string(),
        })?;

        let mut symbol = Symbol {
            name: name.clone(),
            symbol_type: SymbolType::Struct,
            language: Some("go".into()),
            qualified_name: None,
            location: SourceLocation {
                file: file_path.to_string(),
                start_line: node.start_position().row + 1,
                end_line: node.end_position().row + 1,
                start_column: node.start_position().column,
                end_column: node.end_position().column,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields,
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({}),
            ..Default::default()
        };
        rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, name_node);
        Ok(symbol)
    }

    fn extract_struct_fields(&self, struct_type_node: Node, source: &[u8]) -> Result<Vec<Field>> {
        let mut fields = Vec::new();
        let mut cursor = struct_type_node.walk();

        for child in struct_type_node.children(&mut cursor) {
            if child.kind() == "field_declaration_list" {
                let mut field_cursor = child.walk();
                for field_child in child.children(&mut field_cursor) {
                    if field_child.kind() == "field_declaration" {
                        let mut names = Vec::new();
                        let mut field_type = None;
                        let mut embedded = false;

                        let mut decl_cursor = field_child.walk();
                        for decl_child in field_child.children(&mut decl_cursor) {
                            match decl_child.kind() {
                                "field_identifier" => {
                                    names.push(decl_child.utf8_text(source)?.to_string());
                                }
                                "type_identifier" | "pointer_type" | "slice_type"
                                | "qualified_type" | "generic_type" => {
                                    field_type = Some(decl_child.utf8_text(source)?.to_string());
                                }
                                _ => {}
                            }
                        }
                        if let Some(t) = field_child.child_by_field_name("type") {
                            field_type = Some(t.utf8_text(source)?.to_string());
                        }

                        // The Go grammar exposes '*' on an anonymous field as
                        // a sibling token, outside its named type field.
                        if names.is_empty()
                            && field_child
                                .children(&mut field_child.walk())
                                .any(|part| part.kind() == "*")
                            && let Some(ty) = field_type.as_mut()
                            && !ty.starts_with('*')
                        {
                            ty.insert(0, '*');
                        }

                        // Embedded field: no explicit name (LF-06).
                        if names.is_empty() {
                            if let Some(ty) = &field_type {
                                names.push(ty.trim_start_matches('*').to_string());
                                embedded = true;
                            }
                        }

                        for name in names {
                            fields.push(Field {
                                source_span: rgctl_plugin_helpers::field_source_span(
                                    field_child,
                                    source,
                                    &name,
                                ),
                                name,
                                field_type: field_type.clone(),
                                visibility: if embedded {
                                    Some("embedded".into())
                                } else {
                                    None
                                },
                            });
                        }
                    }
                }
            }
        }

        Ok(fields)
    }

    pub(crate) fn extract_interface(
        &self,
        node: Node,
        source: &[u8],
        file_path: &str,
    ) -> Result<Symbol> {
        let mut cursor = node.walk();
        let mut name = None;
        let mut name_node = node.child_by_field_name("name");

        for child in node.children(&mut cursor) {
            if child.kind() == "type_identifier" {
                name = Some(child.utf8_text(source)?.to_string());
                if name_node.is_none() {
                    name_node = Some(child);
                }
                break;
            }
        }

        // type_spec wraps name + interface_type — walk parent if needed via caller
        let name = name.ok_or_else(|| Error::ParseError {
            file: file_path.into(),
            line: node.start_position().row + 1,
            message: "Interface missing name".to_string(),
        })?;

        // Only an empty basic interface is universal. Constraint terms and unresolved
        // embeddings must not turn into conformance facts for every concrete type.
        let empty_contract = node.child_by_field_name("type").and_then(|body| {
            let mut count = 0;
            for elem in body
                .named_children(&mut body.walk())
                .filter(|e| e.kind() != "comment")
            {
                let text = elem.utf8_text(source).ok()?.trim();
                if text == "any" {
                    continue;
                }
                if !matches!(elem.kind(), "type_elem" | "type_identifier")
                    || !text
                        .chars()
                        .all(|c| c == '_' || c == '.' || c.is_alphanumeric())
                {
                    return None;
                }
                count += 1;
            }
            Some(count)
        });
        let mut symbol = Symbol {
            name: name.clone(),
            symbol_type: SymbolType::Interface,
            override_identity: empty_contract
                .map(|count| format!("0goBasicEmbeds_{count}").into_boxed_str()),
            structural_contract_parents: empty_contract,
            qualified_name: Some(name),
            location: SourceLocation {
                file: file_path.to_string(),
                start_line: node.start_position().row + 1,
                end_line: node.end_position().row + 1,
                start_column: node.start_position().column,
                end_column: node.end_position().column,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "go" }),
            ..Default::default()
        };
        rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, name_node);
        Ok(symbol)
    }

    /// Interface method elements → Function symbols with `Iface.Method` FQN.
    /// Also promotes methods from embedded interfaces (LF-04 / CRI RuntimeService pattern).
    pub(crate) fn extract_interface_methods(
        &self,
        interface_type: Node,
        iface_name: &str,
        source: &[u8],
        file_path: &str,
        _prior_symbols: &[Symbol],
    ) -> Result<Vec<Symbol>> {
        let mut methods = Vec::new();
        let mut cursor = interface_type.walk();
        for child in interface_type.children(&mut cursor) {
            match child.kind() {
                "method_elem" | "method_spec" => {
                    let mut name = None;
                    let mut parameters = Vec::new();
                    let mut return_type = None;
                    if let Some(n) = child.child_by_field_name("name") {
                        name = Some(n.utf8_text(source)?.to_string());
                    }
                    if let Some(p) = child.child_by_field_name("parameters") {
                        parameters = self.extract_parameters(p, source)?;
                    }
                    if let Some(r) = child.child_by_field_name("result") {
                        return_type = Some(r.utf8_text(source)?.to_string());
                    }
                    let mut c2 = child.walk();
                    for part in child.children(&mut c2) {
                        if name.is_none() && part.kind() == "field_identifier" {
                            name = Some(part.utf8_text(source)?.to_string());
                        }
                        if part.kind() == "parameter_list" && parameters.is_empty() {
                            parameters = self.extract_parameters(part, source)?;
                        }
                    }
                    let Some(method_name) = name else {
                        continue;
                    };
                    let mut symbol = Symbol {
                        callable_member_kind: Some(rgctl_plugin_api::CallableMemberKind::Contract),
                        name: method_name.clone(),
                        symbol_type: SymbolType::Function,
                        qualified_name: Some(format!("{iface_name}.{method_name}")),
                        location: SourceLocation {
                            file: file_path.to_string(),
                            start_line: child.start_position().row + 1,
                            end_line: child.end_position().row + 1,
                            start_column: child.start_position().column,
                            end_column: child.end_position().column,
                        },
                        signature: Some(child.utf8_text(source)?.trim().to_string()),
                        return_type,
                        parameters,
                        fields: vec![],
                        modifiers: vec![],
                        documentation: None,
                        metadata: serde_json::json!({
                            "language": "go",
                            "interface_method": true,
                            "receiver_type": iface_name,
                        }),
                        ..Default::default()
                    };
                    rgctl_plugin_helpers::record_symbol_spans(
                        &mut symbol,
                        child,
                        child.child_by_field_name("name"),
                    );
                    symbol = rgctl_plugin_helpers::callable_identity::symbol(
                        symbol,
                        child,
                        source,
                        rgctl_plugin_helpers::callable_identity::Policy::Go,
                    );
                    symbol.callable_signature = Some(Box::new(
                        crate::semantics::callable_signature(child, source, &symbol),
                    ));
                    symbol.override_identity =
                        Some(crate::dispatch::contract(child, source).into());
                    symbol.dispatch_owner = Some(iface_name.into());
                    methods.push(symbol);
                }
                _ => {}
            }
        }

        Ok(methods)
    }

    fn calculate_cyclomatic(&self, node: Node) -> usize {
        let mut complexity = 1;

        fn traverse(node: Node, complexity: &mut usize) {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "if_statement"
                    | "for_statement"
                    | "expression_switch_statement"
                    | "type_switch_statement"
                    | "select_statement"
                    | "expression_case"
                    | "type_case"
                    | "default_case"
                    | "communication_case" => {
                        *complexity += 1;
                    }
                    _ => {}
                }
                traverse(child, complexity);
            }
        }

        traverse(node, &mut complexity);
        complexity
    }

    fn calculate_cognitive(&self, node: Node) -> usize {
        let mut cognitive = 0;

        fn traverse(node: Node, cognitive: &mut usize, nesting: usize) {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "if_statement" | "for_statement" => {
                        *cognitive += 1 + nesting;
                        traverse(child, cognitive, nesting + 1);
                    }
                    "expression_switch_statement"
                    | "type_switch_statement"
                    | "select_statement" => {
                        *cognitive += 1 + nesting;
                        traverse(child, cognitive, nesting);
                    }
                    _ => {
                        traverse(child, cognitive, nesting);
                    }
                }
            }
        }

        traverse(node, &mut cognitive, 0);
        cognitive
    }

    fn count_loc(&self, node: Node) -> usize {
        (node.end_position().row - node.start_position().row + 1).max(1)
    }

    fn count_nesting_depth(&self, node: Node) -> usize {
        let mut max_depth = 0;

        fn traverse(node: Node, max_depth: &mut usize, current_depth: usize) {
            *max_depth = (*max_depth).max(current_depth);
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if matches!(child.kind(), "if_statement" | "for_statement" | "block") {
                    traverse(child, max_depth, current_depth + 1);
                } else {
                    traverse(child, max_depth, current_depth);
                }
            }
        }

        traverse(node, &mut max_depth, 0);
        max_depth
    }

    fn count_returns(&self, node: Node) -> usize {
        let mut count = 0;

        fn traverse(node: Node, count: &mut usize) {
            if node.kind() == "return_statement" {
                *count += 1;
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                traverse(child, count);
            }
        }

        traverse(node, &mut count);
        count
    }

    pub(crate) fn type_params_of(&self, node: Node, source: &[u8]) -> Option<String> {
        let tp = node.child_by_field_name("type_parameters")?;
        tp.utf8_text(source).ok().map(|s| s.to_string())
    }

    pub(crate) fn extract_type_alias(
        &self,
        type_spec: Node,
        source: &[u8],
        file_path: &str,
    ) -> Result<Option<Symbol>> {
        let name = type_spec
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(source).ok())
            .map(str::to_string);
        let Some(name) = name else {
            return Ok(None);
        };
        let underlying = type_spec
            .child_by_field_name("type")
            .and_then(|n| n.utf8_text(source).ok())
            .map(str::to_string);
        let mut symbol = Symbol {
            name: name.clone(),
            override_identity: (type_spec.kind() == "type_alias").then(|| {
                if let Some(parameters) = type_spec.child_by_field_name("type_parameters") {
                    let mut names = Vec::new();
                    for declaration in parameters.named_children(&mut parameters.walk()) {
                        for name in
                            declaration.children_by_field_name("name", &mut declaration.walk())
                        {
                            if let Ok(name) = name.utf8_text(source) {
                                names.push(name);
                            }
                        }
                    }
                    let ty = type_spec
                        .child_by_field_name("type")
                        .map(|n| crate::dispatch::type_text(n, source))
                        .unwrap_or_default();
                    format!("0goGenericAlias({}){ty}", names.join(",")).into()
                } else {
                    type_spec
                        .child_by_field_name("type")
                        .map(|n| crate::dispatch::type_text(n, source).into())
                        .unwrap_or_default()
                }
            }),
            symbol_type: SymbolType::TypeAlias,
            language: Some("go".into()),
            // A type definition has its own method set. Only an alias inherits
            // the identity and methods of its right-hand side.
            dispatch_kind: (type_spec.kind() == "type_spec").then_some(DispatchTypeKind::Class),
            qualified_name: Some(name),
            location: SourceLocation {
                file: file_path.to_string(),
                start_line: type_spec.start_position().row + 1,
                end_line: type_spec.end_position().row + 1,
                start_column: type_spec.start_position().column,
                end_column: type_spec.end_position().column,
            },
            signature: underlying.clone(),
            return_type: underlying,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({ "language": "go" }),
            ..Default::default()
        };
        rgctl_plugin_helpers::record_symbol_spans(
            &mut symbol,
            type_spec,
            type_spec.child_by_field_name("name"),
        );
        Ok(Some(symbol))
    }

    pub(crate) fn extract_imports(
        &self,
        import_decl: Node,
        source: &[u8],
        file_path: &str,
    ) -> Result<Vec<Symbol>> {
        let mut out = Vec::new();
        let mut stack = vec![import_decl];
        while let Some(node) = stack.pop() {
            if node.kind() == "import_spec" {
                let path = node
                    .child_by_field_name("path")
                    .and_then(|n| {
                        n.utf8_text(source)
                            .ok()
                            .map(|s| s.trim_matches('"').to_string())
                    })
                    .or_else(|| {
                        let mut c = node.walk();
                        let mut found = None;
                        for ch in node.children(&mut c) {
                            if ch.kind() == "interpreted_string_literal" {
                                found = ch
                                    .utf8_text(source)
                                    .ok()
                                    .map(|s| s.trim_matches('"').to_string());
                                break;
                            }
                        }
                        found
                    });
                let alias = node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                    .map(str::to_string);
                if let Some(path) = path {
                    let name = alias
                        .clone()
                        .unwrap_or_else(|| path.rsplit('/').next().unwrap_or(&path).to_string());
                    let mut symbol = Symbol {
                        name: name.clone(),
                        symbol_type: SymbolType::Import,
                        qualified_name: Some(path.clone()),
                        import_binding: (name != "_").then(|| {
                            Box::new(ImportBinding {
                                local: name.clone().into_boxed_str(),
                                target: path.clone().into_boxed_str(),
                                module: Some(path.clone().into_boxed_str()),
                                explicit_alias: alias.is_some(),
                                ..Default::default()
                            })
                        }),
                        location: SourceLocation {
                            file: file_path.to_string(),
                            start_line: node.start_position().row + 1,
                            end_line: node.end_position().row + 1,
                            start_column: node.start_position().column,
                            end_column: node.end_position().column,
                        },
                        signature: Some(path),
                        return_type: None,
                        parameters: vec![],
                        fields: vec![],
                        modifiers: vec![],
                        documentation: None,
                        language: Some("go".into()),
                        ..Default::default()
                    };
                    rgctl_plugin_helpers::record_symbol_spans(
                        &mut symbol,
                        node,
                        node.child_by_field_name("name"),
                    );
                    out.push(symbol);
                }
            }
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                stack.push(ch);
            }
        }
        Ok(out)
    }

    pub(crate) fn extract_consts(
        &self,
        const_decl: Node,
        source: &[u8],
        file_path: &str,
    ) -> Result<Vec<Symbol>> {
        let mut out = Vec::new();
        let mut stack = vec![const_decl];
        while let Some(node) = stack.pop() {
            if node.kind() == "const_spec" {
                let mut names = Vec::new();
                if let Some(n) = node.child_by_field_name("name") {
                    if let Ok(s) = n.utf8_text(source) {
                        names.push(s.to_string());
                    }
                }
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    if ch.kind() == "identifier" {
                        if let Ok(s) = ch.utf8_text(source) {
                            if !names.iter().any(|n| n == s) {
                                names.push(s.to_string());
                            }
                        }
                    }
                }
                let ty = node
                    .child_by_field_name("type")
                    .and_then(|n| n.utf8_text(source).ok())
                    .map(str::to_string);
                for name in names {
                    let name_node = node
                        .child_by_field_name("name")
                        .filter(|n| n.utf8_text(source).ok() == Some(name.as_str()))
                        .or_else(|| {
                            let mut c = node.walk();
                            node.children(&mut c).find(|ch| {
                                ch.kind() == "identifier"
                                    && ch.utf8_text(source).ok() == Some(name.as_str())
                            })
                        });
                    let mut symbol = Symbol {
                        name: name.clone(),
                        symbol_type: SymbolType::Variable,
                        qualified_name: Some(name),
                        location: SourceLocation {
                            file: file_path.to_string(),
                            start_line: node.start_position().row + 1,
                            end_line: node.end_position().row + 1,
                            start_column: node.start_position().column,
                            end_column: node.end_position().column,
                        },
                        signature: ty.clone(),
                        return_type: ty.clone(),
                        parameters: vec![],
                        fields: vec![],
                        modifiers: vec!["const".into()],
                        documentation: None,
                        metadata: serde_json::json!({
                            "language": "go",
                            "is_const": true,
                        }),
                        ..Default::default()
                    };
                    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, name_node);
                    out.push(symbol);
                }
            }
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                stack.push(ch);
            }
        }
        Ok(out)
    }

    pub(crate) fn extract_vars(
        &self,
        var_decl: Node,
        source: &[u8],
        file_path: &str,
    ) -> Result<Vec<Symbol>> {
        let mut out = Vec::new();
        let mut stack = vec![var_decl];
        while let Some(node) = stack.pop() {
            if node.kind() == "var_spec" {
                let mut names = Vec::new();
                if let Some(n) = node.child_by_field_name("name") {
                    if let Ok(s) = n.utf8_text(source) {
                        names.push(s.to_string());
                    }
                }
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    if ch.kind() == "identifier" {
                        if let Ok(s) = ch.utf8_text(source) {
                            if !names.iter().any(|n| n == s) {
                                names.push(s.to_string());
                            }
                        }
                    }
                }
                let ty = node
                    .child_by_field_name("type")
                    .and_then(|n| n.utf8_text(source).ok())
                    .map(str::to_string);
                for name in names {
                    let name_node = node
                        .child_by_field_name("name")
                        .filter(|n| n.utf8_text(source).ok() == Some(name.as_str()))
                        .or_else(|| {
                            let mut c = node.walk();
                            node.children(&mut c).find(|ch| {
                                ch.kind() == "identifier"
                                    && ch.utf8_text(source).ok() == Some(name.as_str())
                            })
                        });
                    let mut symbol = Symbol {
                        name: name.clone(),
                        symbol_type: SymbolType::Variable,
                        package_initializer: var_decl
                            .parent()
                            .is_some_and(|p| p.kind() == "source_file")
                            && node.child_by_field_name("value").is_some(),
                        qualified_name: Some(name),
                        location: SourceLocation {
                            file: file_path.to_string(),
                            start_line: node.start_position().row + 1,
                            end_line: node.end_position().row + 1,
                            start_column: node.start_position().column,
                            end_column: node.end_position().column,
                        },
                        signature: ty.clone(),
                        return_type: ty.clone(),
                        parameters: vec![],
                        fields: vec![],
                        modifiers: vec![],
                        documentation: None,
                        metadata: serde_json::json!({
                            "language": "go",
                            "kind": "var_spec",
                        }),
                        ..Default::default()
                    };
                    rgctl_plugin_helpers::record_symbol_spans(&mut symbol, node, name_node);
                    out.push(symbol);
                }
            }
            if matches!(node.kind(), "var_declaration" | "var_spec_list") {
                let mut cursor = node.walk();
                stack.extend(
                    node.named_children(&mut cursor)
                        .filter(|child| matches!(child.kind(), "var_spec" | "var_spec_list")),
                );
            }
        }
        Ok(out)
    }

    fn parse(&self, file_path: &Path, source: &[u8]) -> Result<tree_sitter::Tree> {
        parse_with_pool("go", tree_sitter_go::LANGUAGE.into(), source).map_err(|e| {
            Error::ParseError {
                file: file_path.to_path_buf(),
                line: 0,
                message: e,
            }
        })
    }

    fn symbols_from_tree(
        &self,
        root: Node,
        source: &[u8],
        file_path: &Path,
    ) -> Result<Vec<Symbol>> {
        let mut symbols = Vec::new();
        let file_path_str = file_path.to_string_lossy();
        let literal_names = rgctl_plugin_helpers::go::literal_names(root);
        go_traverse_for_symbols(
            root,
            source,
            &file_path_str,
            &mut symbols,
            self,
            &literal_names,
        )?;
        Ok(symbols)
    }
}

fn go_traverse_for_symbols(
    node: Node,
    source: &[u8],
    file_path: &str,
    symbols: &mut Vec<Symbol>,
    plugin: &GoPlugin,
    literal_names: &std::collections::HashMap<usize, String>,
) -> Result<()> {
    match node.kind() {
        "type_declaration" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "type_alias" => {
                        if let Some(alias) = plugin.extract_type_alias(child, source, file_path)? {
                            symbols.push(alias);
                        }
                    }
                    "type_spec" => {
                        let mut handled = false;
                        let mut spec_cursor = child.walk();
                        for spec_child in child.children(&mut spec_cursor) {
                            match spec_child.kind() {
                                "struct_type" => {
                                    let mut st = plugin.extract_struct(child, source, file_path)?;
                                    if let Some(tp) = plugin.type_params_of(child, source) {
                                        st.metadata["type_params"] = serde_json::Value::String(tp);
                                    }
                                    symbols.push(st);
                                    handled = true;
                                    break;
                                }
                                "interface_type" => {
                                    let iface =
                                        plugin.extract_interface(child, source, file_path)?;
                                    let iface_name = iface.name.clone();
                                    symbols.push(iface);
                                    let methods = plugin.extract_interface_methods(
                                        spec_child,
                                        &iface_name,
                                        source,
                                        file_path,
                                        symbols,
                                    )?;
                                    symbols.extend(methods);
                                    handled = true;
                                    break;
                                }
                                _ => {}
                            }
                        }
                        if !handled {
                            // Defined type (LF-10): `type UserID string`
                            if let Some(alias) =
                                plugin.extract_type_alias(child, source, file_path)?
                            {
                                symbols.push(alias);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        "import_declaration" => {
            symbols.extend(plugin.extract_imports(node, source, file_path)?);
        }
        "const_declaration" => {
            symbols.extend(plugin.extract_consts(node, source, file_path)?);
        }
        "function_declaration" | "method_declaration" | "func_literal" => {
            let mut func = plugin.extract_function(
                node,
                source,
                file_path,
                literal_names.get(&node.id()).map(String::as_str),
            )?;
            if let Some(tp) = plugin.type_params_of(node, source) {
                func.metadata["type_params"] = serde_json::Value::String(tp);
            }
            symbols.push(func);
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        go_traverse_for_symbols(child, source, file_path, symbols, plugin, literal_names)?;
    }

    Ok(())
}

impl Default for GoPlugin {
    fn default() -> Self {
        Self::new().expect("Failed to create GoPlugin")
    }
}

impl LanguagePlugin for GoPlugin {
    fn semantics(&self) -> Option<&'static rgctl_plugin_api::LanguageSemantics> {
        Some(&crate::semantics::SEMANTICS)
    }

    fn deferred_binding_policy(&self) -> Option<rgctl_plugin_api::DeferredBindingPolicy> {
        Some(rgctl_plugin_api::DeferredBindingPolicy::DeclaredPackages {
            is_exported: |member| member.starts_with(char::is_uppercase),
        })
    }

    fn language_id(&self) -> &str {
        "go"
    }

    fn file_extensions(&self) -> Vec<&str> {
        vec!["go"]
    }

    fn cache_fingerprint(&self) -> Option<&[u8]> {
        Some(b"go-reachability-structural-builds-v7")
    }

    fn grammar(&self) -> Option<tree_sitter::Language> {
        Some(tree_sitter_go::LANGUAGE.into())
    }

    fn extract_symbols(&self, file_path: &Path, source: &[u8]) -> Result<Vec<Symbol>> {
        let tree = self.parse(file_path, source)?;
        let mut symbols = self.symbols_from_tree(tree.root_node(), source, file_path)?;
        rgctl_plugin_helpers::qualified_names::qualify_go_file(
            file_path,
            package_name(tree.root_node(), source),
            &mut symbols,
            &mut [],
        );
        rgctl_plugin_helpers::callable_identity::finish(
            rgctl_plugin_helpers::callable_identity::Policy::Go,
            &mut symbols,
            &mut [],
        );
        crate::dispatch::finalize_symbols(&mut symbols, file_path, source, tree.root_node());
        Ok(symbols)
    }

    fn extract_relations(
        &self,
        file_path: &Path,
        source: &[u8],
        _symbols: &[Symbol],
    ) -> Result<Vec<Relation>> {
        // Both entrypoints preserve the same source binding before target rewriting.
        extract_all_single_pass(self, file_path, source).map(|all| all.relations)
    }

    fn extract_all(&self, file_path: &Path, source: &[u8]) -> Result<ExtractAllResult> {
        extract_all_single_pass(self, file_path, source)
    }

    fn extract_all_in_repo(
        &self,
        file_path: &Path,
        logical_path: Option<&Path>,
        source: &[u8],
    ) -> Result<ExtractAllResult> {
        extract_all_single_pass_in_repo(self, file_path, logical_path, source)
    }

    fn declared_ast_handlers(&self) -> Option<&AstHandlerTable> {
        Some(go_ast_handlers())
    }

    fn calculate_complexity(
        &self,
        symbol: &Symbol,
        source: &[u8],
    ) -> Result<Option<ComplexityMetrics>> {
        if symbol.symbol_type != SymbolType::Function {
            return Ok(None);
        }

        if let Some(metrics) = complexity_from_metadata(symbol) {
            return Ok(Some(metrics));
        }

        let tree = parse_with_pool("go", tree_sitter_go::LANGUAGE.into(), source).map_err(|e| {
            Error::ParseError {
                file: symbol.location.file.clone().into(),
                line: symbol.location.start_line,
                message: e,
            }
        })?;

        let root = tree.root_node();
        let target_line = symbol.location.start_line - 1;

        fn find_function_at_line(node: Node, line: usize) -> Option<Node> {
            if matches!(node.kind(), "function_declaration" | "method_declaration")
                && node.start_position().row == line
            {
                return Some(node);
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if let Some(found) = find_function_at_line(child, line) {
                    return Some(found);
                }
            }
            None
        }

        if let Some(func_node) = find_function_at_line(root, target_line) {
            Ok(Some(ComplexityMetrics {
                cyclomatic: self.calculate_cyclomatic(func_node),
                cognitive: self.calculate_cognitive(func_node),
                loc: self.count_loc(func_node),
                parameters: symbol.parameters.len(),
                nesting_depth: self.count_nesting_depth(func_node),
                returns: self.count_returns(func_node),
            }))
        } else {
            Ok(None)
        }
    }
}
#[cfg(test)]
#[path = "tests/plugin_tests.rs"]
mod tests;
