//! Language plugin trait definitions
//!
//! This module defines the core plugin system for language and configuration format support.
//! Plugins enable extraction of symbols, relationships, and complexity metrics from source code.

mod ast_handlers;
mod call_extraction;
mod dispatch;
mod error;
mod go_call_bindings;
mod imports;
mod kind_dispatch;
mod lexical_call_targets;
mod parser_pool;
mod registrar;
mod scope_stack;
mod semantics;
mod signature;
mod single_pass;

pub use ast_handlers::{AstHandlerTable, HandlerMask};
pub use imports::{ImportArityCallIndex, ImportCallIndex};
pub use kind_dispatch::{KindDispatchOnce, KindDispatchTable, MAX_KIND_ID};
pub use parser_pool::{
    parse_with_pool, set_capture_last_tree, take_last_parsed_tree, with_thread_local_parser,
};
pub use scope_stack::{ScopeComplexity, ScopeFrame, ScopeKind, ScopeStack};
pub use semantics::{
    BindingObserver, CallNamespace, DeferredBinding, DeferredBindingPolicy, LanguageSemantics,
    no_additional_bindings,
};
pub use signature::*;
pub use single_pass::{
    COMPLEXITY_META_KEY, SinglePassCtx, ast_coverage_track_enabled, attach_complexity,
    complexity_from_metadata, coverage_handler_entries, coverage_tables_from_manifest,
    dispatch_lookup_tracked, dispatch_table_from_manifest, handler_table_from_kinds,
    set_ast_coverage_hit_fn, track_ast_kind,
};

pub use call_extraction::{
    C_CALL_KINDS, CPP_CALL_KINDS, CSHARP_CALL_KINDS, CallFileIndex, GO_CALL_KINDS, JS_CALL_KINDS,
    KOTLIN_CALL_KINDS, PHP_CALL_KINDS, PYTHON_CALL_KINDS, RUBY_CALL_KINDS, RUST_CALL_KINDS,
    TS_CALL_KINDS, callee_name, containing_function, containing_function_from_scope,
    infer_param_type_from_signature, infer_python_method_target, kotlin_call_callee,
    push_call_relation, push_call_relation_from, push_call_relation_from_indexed,
    push_call_relation_from_indexed_head, push_call_relation_from_indexed_head_with_binding,
    push_call_relation_from_indexed_with_binding, push_call_relation_scoped, ruby_call_callee,
    ruby_call_unresolved, walk_calls,
};

pub use dispatch::*;
pub use error::{Error, Result};
pub use go_call_bindings::{GoBindingRole, GoCallBindings};
pub use lexical_call_targets::{BindingVisibility, LexicalBinding, LexicalCallTargets};
pub use registrar::ConfigFormatRegistrar;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Ownership of a declaration's qualified name, independent of its spelling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualifiedNameOrigin {
    /// Explicit name supplied by the language plugin.
    #[default]
    Native,
    /// Generated name rooted in the logical file module; may be rebased.
    File,
    /// Generated name under an explicit lexical owner; never rebased.
    Lexical,
    /// Generated logical package namespace; rebased with package aliases retained.
    Package,
}
impl QualifiedNameOrigin {
    fn is_native(&self) -> bool {
        *self == Self::Native
    }
}

/// Normalized symbol visibility used for public/export classification.
///
/// Derived once at extraction time (plugin-typed, `modifiers` tokens,
/// metadata `visibility`, or language rules such as Go uppercase exports)
/// and stored as 2 hot bits in the columnar `NodeRow` (packed into the
/// `node_type` `u16` high bits) — query paths never touch cold
/// `NodeExtension` payloads or `properties["modifiers"]` to classify
/// public API seams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum SymbolVisibility {
    /// No visibility information (default; treated as not public).
    #[default]
    Unknown = 0,
    /// Exported / externally visible API (`pub`, `public`, `export`, Go
    /// uppercase exports, Elixir `def`, non-`static` C linkage).
    Public = 1,
    /// Private to the enclosing scope (`private`, `defp`, C `static`).
    Private = 2,
    /// Module / package internal (`internal`, `pub(crate)`, package-private).
    Internal = 3,
}

/// A symbol extracted from source code (function, class, struct, variable, etc.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Symbol {
    /// Symbol identifier (e.g., function name, class name)
    pub name: String,

    /// Symbol type (function, class, struct, enum, variable, etc.)
    pub symbol_type: SymbolType,

    /// Fully qualified name including module/namespace path
    pub qualified_name: Option<String>,

    /// Language-normalized source import binding; aliases retain declaration nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_binding: Option<Box<ImportBinding>>,

    /// Child-module file stem relative to the declaring file directory, proven
    /// by an out-of-line declaration.
    /// The declaring file owns this child; `.rs` versus `/mod.rs` is resolved
    /// against extracted files. Inline or path-attributed modules leave it unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_target: Option<Box<ModuleTarget>>,

    /// Authoritative language namespace used for resolution without renaming declarations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_namespace: Option<Box<str>>,

    /// Provenance used to preserve native owners across logical-path rebasing.
    #[serde(default, skip_serializing_if = "QualifiedNameOrigin::is_native")]
    pub qualified_name_origin: QualifiedNameOrigin,

    /// Source location
    pub location: SourceLocation,

    /// Function signature (for functions/methods)
    pub signature: Option<String>,

    /// Return type (for functions)
    pub return_type: Option<String>,

    /// Parameters (for functions/methods)
    pub parameters: Vec<Parameter>,

    /// Fields (for structs/classes)
    pub fields: Vec<Field>,

    /// Modifiers (pub, async, static, etc.)
    pub modifiers: Vec<String>,

    /// Documentation comment
    pub documentation: Option<String>,

    /// Language-specific metadata
    pub metadata: serde_json::Value,

    /// Exact 0-indexed start byte of the symbol declaration (`None` = unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_byte: Option<u32>,

    /// Exact exclusive end byte of the symbol declaration (`None` = unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_byte: Option<u32>,

    /// Identifier token start relative to [`Self::start_byte`] (`None` = unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_rel_offset: Option<u16>,

    /// Raw identifier token length when it differs from [`Self::name`] (synthesized FQNs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_token_len: Option<u16>,

    /// Overflow `(rel_start, len)` when the identifier starts ≥ 65535 bytes after `start_byte`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_span_overflow: Option<(u32, u32)>,

    /// Declaration vs implementation role for callable symbols (avoids `serde_json::Map` on hot ingest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callable_role: Option<CallableRole>,

    /// Canonical parameter/overload identity discriminator (`None` when unique without discriminator).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_discriminator: Option<Box<str>>,

    /// MRO override dispatch identity when distinct or explicitly suppressed (`Some("")`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_identity: Option<Box<str>>,

    /// Explicit trait / inherent override owner (e.g. Rust `trait:Display` or `<inherent>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_owner: Option<Box<str>>,

    /// Normalized parameter-type tuple `(T1,T2)` used for literal/formal call-site matching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter_identity: Option<Box<str>>,

    /// Generic type-parameter arity when non-zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generic_arity: Option<u8>,

    /// Typed applicability facts; never part of stable declaration identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callable_signature: Option<Box<CallableSignature>>,

    /// Membership of a callable in source-level dispatch.
    #[serde(default)]
    pub callable_member_kind: Option<CallableMemberKind>,

    /// Language-owned participation in override contracts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_capability: Option<OverrideCapability>,

    /// Source type role when the storage node kind is less specific (e.g. mixin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_kind: Option<DispatchTypeKind>,
    /// This Go variable owns an executable package initializer.
    #[serde(default, skip_serializing_if = "is_false")]
    pub package_initializer: bool,

    /// Number of parent contracts in a methodless structural constraint.
    #[serde(default)]
    pub structural_contract_parents: Option<u32>,

    /// Exact declaring type when the callable QName encodes a trait/interface role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_owner: Option<Box<str>>,

    /// Canonical declared extension receiver; absent on ordinary callables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_receiver_type: Option<Box<str>>,

    /// Lexical visibility for a local/member extension, in its declaration file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_scope: Option<(u32, u32)>,

    /// True when an earlier dynamic definition is superseded by a later redefinition in the same scope.
    #[serde(default, skip_serializing_if = "is_false")]
    pub superseded_definition: bool,

    /// Source language identifier (borrowed `'static` in hot paths; avoids `metadata["language"]` `BTreeMap`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<std::borrow::Cow<'static, str>>,

    /// Precomputed single-pass complexity metrics (avoids JSON round-trip per function).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complexity: Option<ComplexityMetrics>,

    /// Normalized visibility (typed — avoids per-symbol `modifiers` string
    /// joins and cold property lookups on query paths).
    #[serde(default, skip_serializing_if = "is_unknown_visibility")]
    pub visibility: SymbolVisibility,
}

fn is_unknown_visibility(v: &SymbolVisibility) -> bool {
    *v == SymbolVisibility::Unknown
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Role of a callable symbol declaration vs body implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallableRole {
    /// Header prototype, interface signature, or overload declaration without body.
    Declaration,
    /// Concrete callable implementation with body.
    Implementation,
}

impl CallableRole {
    /// Canonical string representation matching persisted graph properties.
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Declaration => "declaration",
            Self::Implementation => "implementation",
        }
    }
}

/// Source ownership used to index callable contracts independently of signatures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallableMemberKind {
    /// A function without a receiver.
    Free,
    /// A callable declared on a concrete receiver.
    Receiver,
    /// A contract member declaring a callable slot.
    Contract,
}

impl Symbol {
    /// Effective language string (typed field first, legacy JSON metadata fallback).
    #[inline]
    pub fn language_str(&self) -> Option<&str> {
        if let Some(ref lang) = self.language {
            return Some(lang.as_ref());
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata.get("language").and_then(|v| v.as_str())
    }

    /// Effective callable role (typed field first, legacy JSON metadata fallback).
    #[inline]
    pub fn callable_role_str(&self) -> Option<&str> {
        if let Some(role) = self.callable_role {
            return Some(role.as_str());
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata.get("callable_role").and_then(|v| v.as_str())
    }

    /// Effective canonical identity discriminator (typed field first, legacy JSON metadata fallback).
    #[inline]
    pub fn identity_discriminator_str(&self) -> Option<&str> {
        if let Some(ref d) = self.identity_discriminator {
            return Some(d.as_ref());
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata
            .get("identity_discriminator")
            .and_then(|v| v.as_str())
    }

    /// Effective MRO override identity (typed field first, legacy JSON metadata fallback).
    #[inline]
    pub fn override_identity_str(&self) -> Option<&str> {
        if let Some(ref d) = self.override_identity {
            return Some(d.as_ref());
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata
            .get("override_identity")
            .and_then(|v| v.as_str())
    }

    /// Effective override owner (typed field first, legacy JSON metadata fallback).
    #[inline]
    pub fn override_owner_str(&self) -> Option<&str> {
        if let Some(ref o) = self.override_owner {
            return Some(o.as_ref());
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata.get("override_owner").and_then(|v| v.as_str())
    }

    /// Effective normalized parameter tuple (typed field first, legacy JSON metadata fallback).
    #[inline]
    pub fn parameter_identity_str(&self) -> Option<&str> {
        if let Some(ref p) = self.parameter_identity {
            return Some(p.as_ref());
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata
            .get("parameter_identity")
            .and_then(|v| v.as_str())
    }

    /// Effective generic parameter count.
    #[inline]
    pub fn generic_arity_val(&self) -> Option<usize> {
        if let Some(a) = self.generic_arity {
            return Some(a as usize);
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata
            .get("generic_arity")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
    }

    /// Whether this callable was superseded by a later dynamic redefinition.
    #[inline]
    pub fn is_superseded_definition(&self) -> bool {
        self.superseded_definition
            || (!self.metadata.is_null() && self.metadata["superseded_definition"] == true)
    }
}

impl Default for Symbol {
    fn default() -> Self {
        Self {
            name: String::new(),
            symbol_type: SymbolType::Variable,
            qualified_name: None,
            import_binding: None,
            module_target: None,
            resolution_namespace: None,
            qualified_name_origin: QualifiedNameOrigin::Native,
            location: SourceLocation {
                file: String::new(),
                start_line: 0,
                end_line: 0,
                start_column: 0,
                end_column: 0,
            },
            signature: None,
            return_type: None,
            parameters: Vec::new(),
            fields: Vec::new(),
            modifiers: Vec::new(),
            documentation: None,
            metadata: serde_json::Value::Null,
            start_byte: None,
            end_byte: None,
            name_rel_offset: None,
            name_token_len: None,
            name_span_overflow: None,
            callable_role: None,
            identity_discriminator: None,
            override_identity: None,
            override_owner: None,
            parameter_identity: None,
            generic_arity: None,
            callable_signature: None,
            callable_member_kind: None,
            override_capability: None,
            dispatch_kind: None,
            package_initializer: false,
            structural_contract_parents: None,
            dispatch_owner: None,
            extension_receiver_type: None,
            extension_scope: None,
            superseded_definition: false,
            language: None,
            complexity: None,
            visibility: SymbolVisibility::Unknown,
        }
    }
}

/// Type of symbol
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SymbolType {
    /// Function or method
    Function,
    /// Inherent / instance method (distinct from free `Function` for `Self` resolution).
    Method,
    /// Class or struct
    Class,
    /// Struct (languages without classes)
    Struct,
    /// Enum
    Enum,
    /// Interface or trait
    Interface,
    /// Java annotation type (`@interface`) or language equivalent
    Annotation,
    /// Module or namespace
    Module,
    /// Variable or constant
    Variable,
    /// Type alias
    TypeAlias,
    /// Macro
    Macro,
    /// Import/use statement
    Import,
    /// SQL table definition (Phase 11.2)
    Table,
    /// External dependency (e.g. Docker base image)
    Dependency,
    /// CI/CD job definition
    Job,
    /// Build or pipeline step
    BuildStep,
    /// Ansible playbook
    AnsiblePlaybook,
    /// Ansible play within a playbook
    AnsiblePlay,
    /// Ansible task or handler step
    AnsibleTask,
    /// Ansible role
    AnsibleRole,
    /// Ansible handler
    AnsibleHandler,
    /// Ansible variable usage
    AnsibleVariable,
    /// Ansible template file
    AnsibleTemplate,
    /// Chef cookbook
    ChefCookbook,
    /// Chef recipe
    ChefRecipe,
    /// Chef resource declaration
    ChefResource,
    /// Chef attribute
    ChefAttribute,
    /// Chef ERB template
    ChefTemplate,
    /// Chef custom resource
    ChefCustomResource,
    /// Puppet module
    PuppetModule,
    /// Puppet class
    PuppetClass,
    /// Puppet defined type
    PuppetDefinedType,
    /// Puppet resource declaration
    PuppetResource,
    /// Puppet variable
    PuppetVariable,
    /// Puppet fact reference
    PuppetFact,
    /// Puppet node definition (`node { ... }`)
    PuppetNode,
}

/// Source code location
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocation {
    /// File path
    pub file: String,

    /// Start line (1-indexed)
    pub start_line: usize,

    /// End line (1-indexed)
    pub end_line: usize,

    /// Start column (0-indexed)
    pub start_column: usize,

    /// End column (0-indexed)
    pub end_column: usize,
}

/// Function/method parameter
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parameter {
    /// Parameter name
    pub name: String,

    /// Parameter type
    pub param_type: Option<String>,

    /// Default value
    pub default_value: Option<String>,
}

/// Source coordinates carried with an extracted field until graph materialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSourceSpan {
    pub start_byte: u32,
    pub end_byte: u32,
    pub name_rel_offset: Option<u16>,
    pub name_token_len: Option<u16>,
    pub name_span_overflow: Option<(u32, u32)>,
    pub start_line: u32,
    pub end_line: u32,
}

/// Struct/class field
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    /// Field declaration and identifier coordinates, when backed by source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_span: Option<FieldSourceSpan>,
    /// Field name
    pub name: String,

    /// Field type
    pub field_type: Option<String>,

    /// Visibility (public, private, etc.)
    pub visibility: Option<String>,
}

/// Proven physical-file relationship of an out-of-line source module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleTarget {
    /// File stem relative to the declaring file directory; extension is unresolved.
    pub path: Box<str>,
    /// Inline module owners between the declaring file root and this declaration.
    pub inline_depth: u16,
    /// The declaring file's child-directory convention requires proof that it is
    /// itself out of line, rather than an arbitrary standalone crate-root file.
    pub requires_parent: bool,
}

/// A language-owned import binding. Paths retain their language spelling;
/// shared resolution resolves them against indexed source files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportBinding {
    /// Name visible at the use site (alias, imported member, or module prefix).
    pub local: Box<str>,
    /// Original qualified symbol, type, namespace, or module URI; searchable.
    pub target: Box<str>,
    /// Source module specifier, e.g. ./left.js, .left, or a Go package path.
    pub module: Option<Box<str>>,
    /// Original imported member; None denotes a namespace/type/module prefix.
    pub imported: Option<Box<str>>,
    /// Callable arity selected by language import syntax, e.g. Elixir only:.
    pub arity: Option<u16>,
    /// Optional repository-relative declaring file known from language syntax.
    pub target_file: Option<Box<str>>,
    /// Lexical visibility range in source bytes; None denotes file scope.
    pub scope: Option<(u32, u32)>,
    /// Stable lexical declaration owner, independent of offsets and body text.
    pub scope_owner: Option<Box<str>>,
    /// This binding is exported under local, e.g. an ECMAScript re-export.
    pub exported: bool,
    /// Type-only imports cannot supply runtime call bindings.
    pub type_only: bool,
    /// Source syntax explicitly chose the local import name.
    #[serde(default)]
    pub explicit_alias: bool,
    /// An explicit show filter exists, even when its intersection is empty.
    #[serde(default)]
    pub has_show: bool,
    /// Explicit namespace-prefix member filters.
    pub show: Vec<Box<str>>,
    pub hide: Vec<Box<str>>,
}

/// Source coordinates select a binding; they never enter declaration identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportCall {
    /// A visible import cannot uniquely supply this member; block generic fallback.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unresolved: bool,
    pub binding_start: u32,
    pub local: Box<str>,
    /// Member suffix when called through a namespace/type/module prefix.
    pub member: Option<Box<str>>,
}

/// A relationship between symbols (calls, uses, implements, extends, etc.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Relation {
    /// Source symbol identifier
    pub from: String,

    /// Target symbol identifier
    pub to: String,

    /// Exact source import binding selected before graph resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_call: Option<Box<ImportCall>>,

    /// Relationship type
    pub relation_type: RelationType,

    /// Source location where relation occurs
    pub location: SourceLocation,

    /// Additional metadata
    pub metadata: serde_json::Value,

    /// Best-effort hint for target's qualified name (e.g., "Helper.transform")
    /// Used for cross-file symbol resolution when `to` is a simple name.
    /// This is a best-effort guess based on local context (variable types, imports, etc.)
    /// and may not always be accurate. The graph builder will fall back to fuzzy matching
    /// if the hint doesn't resolve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_qualified_hint: Option<String>,

    /// Language-authorized exact fallback, e.g. PHP namespace-to-global function lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_qualified_hint: Option<Box<str>>,

    /// Provenance of a generated target namespace, used when rebasing cached facts.
    #[serde(default, skip_serializing_if = "QualifiedNameOrigin::is_native")]
    pub to_qualified_hint_origin: QualifiedNameOrigin,

    /// Language-owned call binding intent, separate from best-effort hints.
    #[serde(default, skip_serializing_if = "CallBinding::is_named")]
    pub call_binding: CallBinding,

    /// The callee is a lexical value/type, not a directly named declaration.
    /// Preserve the raw call fact without inventing a direct or external edge.
    #[serde(default, skip_serializing_if = "is_false")]
    pub indirect_call: bool,

    /// Best-effort hint for target's containing type/class (e.g., "Helper")
    /// Used when we can infer the class from variable type but not the full qualified name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_type_hint: Option<String>,

    /// Call-site / reference identifier start byte in the source file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_site_start_byte: Option<u32>,

    /// Call-site / reference identifier byte length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_site_byte_len: Option<u16>,

    /// Source language identifier (borrowed `'static` in hot paths; avoids `metadata["language"]` `BTreeMap`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<std::borrow::Cow<'static, str>>,

    /// Caller overload identity discriminator (`""` when explicitly un-discriminated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_identity_discriminator: Option<Box<str>>,

    /// Callee overload identity discriminator resolved from same-file evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_identity_discriminator: Option<Box<str>>,

    /// The target identity was proven by an exact lexical source binding.
    #[serde(default, skip_serializing_if = "is_false")]
    pub lexical_callable_target: bool,

    /// Conservative literal/formal argument type tuple `(int,String)` at a call site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_identity_discriminator: Option<Box<str>>,

    /// True when Tier-1 callable-identity resolution governs this `Calls` edge.
    #[serde(default, skip_serializing_if = "is_false")]
    pub exact_callable_resolution: bool,

    /// True when `to_qualified_hint` was speculatively inferred from the enclosing owner.
    #[serde(default, skip_serializing_if = "is_false")]
    pub inferred_callable_owner: bool,

    /// Explicit type-argument arity at a generic call site (e.g. `foo::<A, B>()`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_generic_arity: Option<u8>,

    /// Source call evidence, independent of speculative target identities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_signature: Option<Box<CallSignature>>,

    /// Syntax-proven receiver or explicit parent/trait selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<Box<CallDispatch>>,

    /// Source-authorized nominal lookup scopes when the owner is cross-file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver_type_lookup: Option<Box<ReceiverTypeLookup>>,

    /// Conjunctive source constraints on a C# generic receiver. Each bound has its
    /// own ordered nominal lookup; every bound must resolve before selecting
    /// from their combined declared member family.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver_type_constraints: Option<Box<[ReceiverTypeLookup]>>,

    /// Canonical source receiver required by an explicitly selected extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_receiver_type: Option<Box<str>>,

    /// Source hierarchy role, independent of the persisted relation spelling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heritage_kind: Option<HeritageKind>,
}

/// Intern common language IDs to `'static` borrows so `Relation.language` allocates zero heap bytes.
#[inline]
pub fn intern_language_cow(language: &str) -> std::borrow::Cow<'static, str> {
    let s: &'static str = match language {
        "c" => "c",
        "cpp" => "cpp",
        "csharp" => "csharp",
        "go" => "go",
        "groovy" => "groovy",
        "java" => "java",
        "javascript" => "javascript",
        "kotlin" => "kotlin",
        "php" => "php",
        "puppet" => "puppet",
        "python" => "python",
        "ruby" => "ruby",
        "rust" => "rust",
        "typescript" => "typescript",
        "swift" => "swift",
        "scala" => "scala",
        "dart" => "dart",
        "elixir" => "elixir",
        "lua" => "lua",
        "bash" => "bash",
        "sql" => "sql",
        "hcl" => "hcl",
        "erb" => "erb",
        "markdown" => "markdown",
        _ => return std::borrow::Cow::Owned(language.to_string()),
    };
    std::borrow::Cow::Borrowed(s)
}

impl Relation {
    /// Effective language string (typed field first, legacy JSON metadata fallback).
    #[inline]
    pub fn language_str(&self) -> Option<&str> {
        if let Some(ref lang) = self.language {
            return Some(lang.as_ref());
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata.get("language").and_then(|v| v.as_str())
    }

    /// Effective caller identity discriminator (typed field first, legacy JSON metadata fallback).
    #[inline]
    pub fn from_identity_discriminator_str(&self) -> Option<&str> {
        if let Some(ref d) = self.from_identity_discriminator {
            return Some(d.as_ref());
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata
            .get("from_identity_discriminator")
            .and_then(|v| v.as_str())
    }

    /// Effective callee identity discriminator (typed field first, legacy JSON metadata fallback).
    #[inline]
    pub fn to_identity_discriminator_str(&self) -> Option<&str> {
        if let Some(ref d) = self.to_identity_discriminator {
            return Some(d.as_ref());
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata
            .get("to_identity_discriminator")
            .and_then(|v| v.as_str())
    }

    /// Effective call-site argument tuple discriminator.
    #[inline]
    pub fn argument_identity_discriminator_str(&self) -> Option<&str> {
        if let Some(ref d) = self.argument_identity_discriminator {
            return Some(d.as_ref());
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata
            .get("argument_identity_discriminator")
            .and_then(|v| v.as_str())
    }

    /// Whether exact callable-identity resolution is active on this relation.
    #[inline]
    pub fn is_exact_callable_resolution(&self) -> bool {
        self.exact_callable_resolution
            || (!self.metadata.is_null()
                && self
                    .metadata
                    .get("exact_callable_resolution")
                    .and_then(|v| v.as_bool())
                    == Some(true))
    }

    /// Whether `to_qualified_hint` was inferred from the caller's enclosing owner.
    #[inline]
    pub fn is_inferred_callable_owner(&self) -> bool {
        self.inferred_callable_owner
            || (!self.metadata.is_null() && self.metadata["inferred_callable_owner"] == true)
    }

    /// Explicit generic type-argument count at a call site, if any.
    #[inline]
    pub fn explicit_generic_arity_val(&self) -> Option<usize> {
        if let Some(a) = self.explicit_generic_arity {
            return Some(a as usize);
        }
        if self.metadata.is_null() {
            return None;
        }
        self.metadata
            .get("explicit_generic_arity")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
    }
}

impl Default for Relation {
    fn default() -> Self {
        Self {
            from: String::new(),
            to: String::new(),
            import_call: None,
            relation_type: RelationType::Calls,
            location: SourceLocation {
                file: String::new(),
                start_line: 0,
                end_line: 0,
                start_column: 0,
                end_column: 0,
            },
            metadata: serde_json::Value::Null,
            to_qualified_hint: None,
            fallback_qualified_hint: None,
            to_qualified_hint_origin: QualifiedNameOrigin::Native,
            call_binding: CallBinding::Named,
            indirect_call: false,
            to_type_hint: None,
            call_site_start_byte: None,
            call_site_byte_len: None,
            language: None,
            from_identity_discriminator: None,
            to_identity_discriminator: None,
            lexical_callable_target: false,
            argument_identity_discriminator: None,
            exact_callable_resolution: false,
            inferred_callable_owner: false,
            explicit_generic_arity: None,
            call_signature: None,
            dispatch: None,
            receiver_type_lookup: None,
            receiver_type_constraints: None,
            extension_receiver_type: None,
            heritage_kind: None,
        }
    }
}

/// Combined output from [`LanguagePlugin::extract_all`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtractAllResult {
    /// Extracted symbols.
    pub symbols: Vec<Symbol>,
    /// Extracted relations.
    pub relations: Vec<Relation>,
    /// Out-of-line content blobs keyed by Blake3 hex (`body_ref` / `blob_ref`).
    pub content_blobs: HashMap<String, String>,
    /// Optional per-file module or package qualification provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_namespace: Option<Box<str>>,
}

impl ExtractAllResult {
    /// Build from symbols and relations with no out-of-line blobs.
    pub fn from_parts(symbols: Vec<Symbol>, relations: Vec<Relation>) -> Self {
        Self {
            symbols,
            relations,
            content_blobs: HashMap::new(),
            file_namespace: None,
        }
    }
}

/// Type of relationship between symbols
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RelationType {
    /// Function call
    Calls,
    /// Uses/imports
    Uses,
    /// Implements interface/trait
    Implements,
    /// Extends class/inherits
    Extends,
    /// Subject is annotated with a type (Java `@Ann`, etc.)
    AnnotatedWith,
    /// Sealed type permits another type (Java `permits`)
    Permits,
    /// Defines (module defines symbol)
    Defines,
    /// References (variable reference)
    References,
    /// Instantiates (creates instance)
    Instantiates,
    /// Modifies (writes to variable)
    Modifies,
    /// Job/step depends on another (CI pipelines)
    DependsOn,
    /// Playbook/play includes a role
    IncludesRole,
    /// Role meta dependency
    DependsOnRole,
    /// Play runs a task
    ExecutesTask,
    /// Task notifies handler
    NotifiesHandler,
    /// Playbook imports another playbook
    IncludesPlaybook,
    /// Task uses a Jinja2 variable
    UsesVariable,
    /// Task renders template
    RendersTemplate,
    /// Cookbook depends on another cookbook
    DependsOnCookbook,
    /// Recipe includes another recipe
    IncludesRecipe,
    /// Recipe declares a resource
    DeclaresResource,
    /// Resource uses ERB template
    UsesTemplate,
    /// Cookbook defines attribute
    DefinesAttribute,
    /// Resource notifies another resource
    NotifiesResource,
    /// Puppet module depends on another module
    DependsOnModule,
    /// Puppet class includes another class
    IncludesClass,
    /// Puppet class inherits from another class
    InheritsClass,
    /// Puppet resource requires another resource
    RequiresResource,
    /// Puppet class or resource uses a fact
    UsesFact,
    /// Handler or controller exposes an HTTP/RPC route endpoint
    ExposesRoute,
    /// Class, constructor, field, or handler injects a dependency provider/type
    Injects,
}

/// Code complexity metrics
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplexityMetrics {
    /// Cyclomatic complexity (decision points + 1)
    pub cyclomatic: usize,

    /// Cognitive complexity (nested conditions, recursion weight)
    pub cognitive: usize,

    /// Lines of code
    pub loc: usize,

    /// Number of parameters
    pub parameters: usize,

    /// Nesting depth
    pub nesting_depth: usize,

    /// Number of return statements
    pub returns: usize,
}

/// Language plugin capabilities
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageCapabilities {
    /// Can extract function definitions
    pub extracts_functions: bool,

    /// Can extract class/struct definitions
    pub extracts_types: bool,

    /// Can extract module/namespace structure
    pub extracts_modules: bool,

    /// Can extract relationships (calls, uses, etc.)
    pub extracts_relations: bool,

    /// Can calculate complexity metrics
    pub calculates_complexity: bool,

    /// Can extract documentation comments
    pub extracts_documentation: bool,

    /// Supports incremental parsing
    pub supports_incremental: bool,
}

impl Default for LanguageCapabilities {
    fn default() -> Self {
        Self {
            extracts_functions: true,
            extracts_types: true,
            extracts_modules: true,
            extracts_relations: true,
            calculates_complexity: true,
            extracts_documentation: true,
            supports_incremental: false,
        }
    }
}

/// Language plugin trait for extracting symbols and relationships from source code
pub trait LanguagePlugin: Send + Sync {
    /// Unique language identifier (e.g., "rust", "python", "typescript")
    fn language_id(&self) -> &str;

    /// File extensions this plugin handles (e.g., ["rs", "rust"])
    fn file_extensions(&self) -> Vec<&str>;

    /// TreeSitter grammar for this language (if available)
    fn grammar(&self) -> Option<tree_sitter::Language>;

    /// Executable language-owned ownership and binding rules.
    fn semantics(&self) -> Option<&'static LanguageSemantics> {
        None
    }

    /// Language-owned rules for authoritative bindings in source-free snapshots.
    fn deferred_binding_policy(&self) -> Option<DeferredBindingPolicy> {
        None
    }

    /// Plugin capabilities
    fn capabilities(&self) -> LanguageCapabilities {
        LanguageCapabilities::default()
    }

    /// Optional AST handler table for bi-directional `*-ast-coverage.json` sync.
    ///
    /// Maps grammar `kind_id` → [`HandlerMask`]. Default returns `None` (opt-in);
    /// language plugins SHOULD override once their single-pass jump table is wired.
    fn declared_ast_handlers(&self) -> Option<&AstHandlerTable> {
        None
    }

    /// Optional extra fingerprint bytes (e.g. Tier-2 `tags.scm` source) mixed into
    /// the [`FactsCache`] manifest hash so query edits invalidate cached extractions.
    fn cache_fingerprint(&self) -> Option<&[u8]> {
        None
    }

    /// Extract symbols from source code
    ///
    /// # Arguments
    /// * `file_path` - Path to the source file
    /// * `source` - Source code as bytes
    ///
    /// # Returns
    /// Vector of extracted symbols
    fn extract_symbols(&self, file_path: &Path, source: &[u8]) -> Result<Vec<Symbol>>;

    /// Extract relationships between symbols
    ///
    /// # Arguments
    /// * `file_path` - Path to the source file
    /// * `source` - Source code as bytes
    /// * `symbols` - Previously extracted symbols (for context)
    ///
    /// # Returns
    /// Vector of extracted relationships
    fn extract_relations(
        &self,
        file_path: &Path,
        source: &[u8],
        symbols: &[Symbol],
    ) -> Result<Vec<Relation>>;

    /// Extract symbols and relations in one pass (prefer a single tree-sitter parse).
    ///
    /// Default calls [`extract_symbols`](Self::extract_symbols) then
    /// [`extract_relations`](Self::extract_relations). Plugins that parse twice
    /// SHOULD override to share one AST.
    fn extract_all(&self, file_path: &Path, source: &[u8]) -> Result<ExtractAllResult> {
        let symbols = self.extract_symbols(file_path, source)?;
        let relations = self.extract_relations(file_path, source, &symbols)?;
        Ok(ExtractAllResult {
            symbols,
            relations,
            content_blobs: HashMap::new(),
            file_namespace: None,
        })
    }

    /// Extract symbols and relations in a single pass with an optional
    /// repository-relative logical path for module qualification.
    fn extract_all_in_repo(
        &self,
        file_path: &Path,
        _logical_path: Option<&Path>,
        source: &[u8],
    ) -> Result<ExtractAllResult> {
        self.extract_all(file_path, source)
    }

    /// Calculate complexity metrics for a symbol
    ///
    /// # Arguments
    /// * `symbol` - The symbol to analyze
    /// * `source` - Source code as bytes
    ///
    /// # Returns
    /// Complexity metrics if calculable
    fn calculate_complexity(
        &self,
        symbol: &Symbol,
        source: &[u8],
    ) -> Result<Option<ComplexityMetrics>>;

    /// Check if this plugin can handle a file
    fn can_handle(&self, file_path: &Path) -> bool {
        self.matches_path(&file_path.to_string_lossy())
    }

    /// Path-based routing (supports extensionless or path-heuristic languages).
    fn matches_path(&self, path: &str) -> bool {
        let normalized = path.replace('\\', "/");
        let path_obj = Path::new(&normalized);
        if let Some(ext) = path_obj.extension().and_then(|e| e.to_str())
            && self.file_extensions().contains(&ext)
        {
            return true;
        }
        path_obj
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| {
                self.file_extensions()
                    .iter()
                    .any(|ext| name.eq_ignore_ascii_case(ext))
            })
    }
}

/// Configuration format plugin for extracting key-value pairs from config files
pub trait ConfigFormatPlugin: Send + Sync {
    /// Format identifier (e.g., "yaml", "json", "toml")
    fn format_id(&self) -> &str;

    /// File extensions this plugin handles
    fn file_extensions(&self) -> Vec<&str>;

    /// Extract configuration keys from a config file
    ///
    /// # Arguments
    /// * `file_path` - Path to config file
    /// * `source` - File content as bytes
    ///
    /// # Returns
    /// Vector of (key_path, value) tuples where key_path is dot-separated (e.g., "server.port")
    fn extract_config_keys(&self, file_path: &Path, source: &[u8]) -> Result<Vec<ConfigKey>>;

    /// Check if this plugin can handle a file
    fn can_handle(&self, file_path: &Path) -> bool {
        if let Some(ext) = file_path.extension().and_then(|e| e.to_str()) {
            self.file_extensions().contains(&ext)
        } else {
            false
        }
    }
}

/// A configuration key extracted from a config file
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigKey {
    /// Dot-separated key path (e.g., "database.connection.timeout")
    pub key_path: String,

    /// String representation of value
    pub value: String,

    /// Value type
    pub value_type: ConfigValueType,

    /// Source location
    pub location: SourceLocation,
}

/// Type of configuration value
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConfigValueType {
    /// String value
    String,
    /// Number (int or float)
    Number,
    /// Boolean
    Boolean,
    /// Array/list
    Array,
    /// Object/map
    Object,
    /// Null
    Null,
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Mock language plugin for testing
    struct MockPlugin;

    impl LanguagePlugin for MockPlugin {
        fn language_id(&self) -> &str {
            "mock"
        }

        fn file_extensions(&self) -> Vec<&str> {
            vec!["mock", "mck"]
        }

        fn grammar(&self) -> Option<tree_sitter::Language> {
            None
        }

        fn extract_symbols(&self, file_path: &Path, _source: &[u8]) -> Result<Vec<Symbol>> {
            Ok(vec![Symbol {
                name: "test_function".to_string(),
                symbol_type: SymbolType::Function,
                qualified_name: Some("mock::test_function".to_string()),
                location: SourceLocation {
                    file: file_path.to_string_lossy().to_string(),
                    start_line: 1,
                    end_line: 5,
                    start_column: 0,
                    end_column: 1,
                },
                signature: Some("fn test_function(x: i32) -> i32".to_string()),
                return_type: Some("i32".to_string()),
                parameters: vec![Parameter {
                    name: "x".to_string(),
                    param_type: Some("i32".to_string()),
                    default_value: None,
                }],
                fields: vec![],
                modifiers: vec!["pub".to_string()],
                documentation: Some("Test function".to_string()),
                metadata: serde_json::json!({}),
                ..Default::default()
            }])
        }

        fn extract_relations(
            &self,
            file_path: &Path,
            _source: &[u8],
            _symbols: &[Symbol],
        ) -> Result<Vec<Relation>> {
            Ok(vec![Relation {
                from: "test_function".to_string(),
                to: "helper_function".to_string(),
                relation_type: RelationType::Calls,
                location: SourceLocation {
                    file: file_path.to_string_lossy().to_string(),
                    start_line: 3,
                    end_line: 3,
                    start_column: 4,
                    end_column: 20,
                },
                metadata: serde_json::json!({}),
                ..Default::default()
            }])
        }

        fn calculate_complexity(
            &self,
            _symbol: &Symbol,
            _source: &[u8],
        ) -> Result<Option<ComplexityMetrics>> {
            Ok(Some(ComplexityMetrics {
                cyclomatic: 3,
                cognitive: 5,
                loc: 10,
                parameters: 1,
                nesting_depth: 2,
                returns: 1,
            }))
        }
    }

    /// Mock config plugin for testing
    struct MockConfigPlugin;

    impl ConfigFormatPlugin for MockConfigPlugin {
        fn format_id(&self) -> &str {
            "mock-config"
        }

        fn file_extensions(&self) -> Vec<&str> {
            vec!["conf"]
        }

        fn extract_config_keys(&self, file_path: &Path, _source: &[u8]) -> Result<Vec<ConfigKey>> {
            Ok(vec![ConfigKey {
                key_path: "server.port".to_string(),
                value: "8080".to_string(),
                value_type: ConfigValueType::Number,
                location: SourceLocation {
                    file: file_path.to_string_lossy().to_string(),
                    start_line: 1,
                    end_line: 1,
                    start_column: 0,
                    end_column: 16,
                },
            }])
        }
    }

    #[test]
    fn test_mock_plugin_language_id() {
        let plugin = MockPlugin;
        assert_eq!(plugin.language_id(), "mock");
    }

    #[test]
    fn test_mock_plugin_file_extensions() {
        let plugin = MockPlugin;
        assert_eq!(plugin.file_extensions(), vec!["mock", "mck"]);
    }

    #[test]
    fn test_mock_plugin_can_handle() {
        let plugin = MockPlugin;
        assert!(plugin.can_handle(Path::new("test.mock")));
        assert!(plugin.can_handle(Path::new("test.mck")));
        assert!(!plugin.can_handle(Path::new("test.rs")));
    }

    #[test]
    fn test_mock_plugin_extract_symbols() {
        let plugin = MockPlugin;
        let path = PathBuf::from("test.mock");
        let source = b"mock source code";
        let symbols = plugin.extract_symbols(&path, source).unwrap();

        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "test_function");
        assert_eq!(symbols[0].symbol_type, SymbolType::Function);
        assert_eq!(
            symbols[0].qualified_name,
            Some("mock::test_function".to_string())
        );
        assert_eq!(symbols[0].parameters.len(), 1);
        assert_eq!(symbols[0].parameters[0].name, "x");
    }

    #[test]
    fn test_mock_plugin_extract_relations() {
        let plugin = MockPlugin;
        let path = PathBuf::from("test.mock");
        let source = b"mock source code";
        let symbols = vec![];
        let relations = plugin.extract_relations(&path, source, &symbols).unwrap();

        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].from, "test_function");
        assert_eq!(relations[0].to, "helper_function");
        assert_eq!(relations[0].relation_type, RelationType::Calls);
    }

    #[test]
    fn test_mock_plugin_calculate_complexity() {
        let plugin = MockPlugin;
        let symbol = Symbol {
            name: "test".to_string(),
            symbol_type: SymbolType::Function,
            qualified_name: None,
            location: SourceLocation {
                file: "test.mock".to_string(),
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 10,
            },
            signature: None,
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: serde_json::json!({}),
            ..Default::default()
        };
        let source = b"mock source";
        let complexity = plugin.calculate_complexity(&symbol, source).unwrap();

        assert!(complexity.is_some());
        let complexity = complexity.unwrap();
        assert_eq!(complexity.cyclomatic, 3);
        assert_eq!(complexity.cognitive, 5);
        assert_eq!(complexity.loc, 10);
    }

    #[test]
    fn test_mock_config_plugin_format_id() {
        let plugin = MockConfigPlugin;
        assert_eq!(plugin.format_id(), "mock-config");
    }

    #[test]
    fn test_mock_config_plugin_extract_config_keys() {
        let plugin = MockConfigPlugin;
        let path = PathBuf::from("test.conf");
        let source = b"server.port = 8080";
        let keys = plugin.extract_config_keys(&path, source).unwrap();

        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key_path, "server.port");
        assert_eq!(keys[0].value, "8080");
        assert_eq!(keys[0].value_type, ConfigValueType::Number);
    }

    #[test]
    fn test_symbol_type_variants() {
        let types = vec![
            SymbolType::Function,
            SymbolType::Method,
            SymbolType::Class,
            SymbolType::Struct,
            SymbolType::Enum,
            SymbolType::Interface,
            SymbolType::Annotation,
            SymbolType::Module,
            SymbolType::Variable,
            SymbolType::TypeAlias,
            SymbolType::Macro,
            SymbolType::Import,
            SymbolType::Table,
            SymbolType::Dependency,
            SymbolType::Job,
            SymbolType::BuildStep,
        ];
        assert_eq!(types.len(), 16);
    }

    #[test]
    fn test_relation_type_variants() {
        let types = [
            RelationType::Calls,
            RelationType::Uses,
            RelationType::Implements,
            RelationType::Extends,
            RelationType::AnnotatedWith,
            RelationType::Permits,
            RelationType::Defines,
            RelationType::References,
            RelationType::Instantiates,
            RelationType::Modifies,
            RelationType::DependsOn,
            RelationType::ExposesRoute,
            RelationType::Injects,
        ];
        assert_eq!(types.len(), 13);
    }

    #[test]
    fn test_capabilities_default() {
        let caps = LanguageCapabilities::default();
        assert!(caps.extracts_functions);
        assert!(caps.extracts_types);
        assert!(caps.extracts_modules);
        assert!(caps.extracts_relations);
        assert!(caps.calculates_complexity);
        assert!(caps.extracts_documentation);
        assert!(!caps.supports_incremental);
    }

    #[test]
    fn test_source_location_serialization() {
        let loc = SourceLocation {
            file: "test.rs".to_string(),
            start_line: 10,
            end_line: 20,
            start_column: 4,
            end_column: 8,
        };
        let json = serde_json::to_string(&loc).unwrap();
        let deserialized: SourceLocation = serde_json::from_str(&json).unwrap();
        assert_eq!(loc, deserialized);
    }

    #[test]
    fn test_complexity_metrics_serialization() {
        let metrics = ComplexityMetrics {
            cyclomatic: 5,
            cognitive: 8,
            loc: 42,
            parameters: 3,
            nesting_depth: 4,
            returns: 2,
        };
        let json = serde_json::to_string(&metrics).unwrap();
        let deserialized: ComplexityMetrics = serde_json::from_str(&json).unwrap();
        assert_eq!(metrics, deserialized);
    }
}
