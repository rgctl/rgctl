//! Executable per-language ownership and binding contracts.
use crate::{LexicalCallTargets, Relation, RelationType};
use serde::{Deserialize, Serialize};
use tree_sitter::Node;

/// Whether ordinary values share the namespace used by bare named calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallNamespace {
    Values,
    NamedCallables,
    Structural,
}
/// A language-owned observer, invoked by the existing bounded traversal.
pub type BindingObserver =
    for<'tree, 'source> fn(Node<'tree>, &'source [u8], &mut LexicalCallTargets<'source>);
/// Rules selected once per file; no second language registry is required.
pub struct LanguageSemantics {
    pub id: &'static str,
    /// Bump when executable ownership or binding rules change; facts caches
    /// include this version in the selected plugin's fingerprint.
    pub version: u32,
    /// Native fact identities or targets depend on the physical source path.
    /// Such facts may be reused at that path, but not transplanted by content.
    pub path_sensitive_facts: bool,
    /// Native facts depend on the file's basename (e.g. Go `_GOOS`/`_GOARCH`/`_test`
    /// build-constraint suffixes), not its directory path. Relocating a file with the
    /// same basename remains cache-reusable after package re-qualification.
    pub filename_sensitive_facts: bool,
    pub call_namespace: CallNamespace,
    pub function_items_capture: bool,
    pub observe_bindings: BindingObserver,
    /// The adapter supplies all binders rather than extending legacy defaults.
    pub native_bindings: bool,
    /// Additional lexical containers in this grammar.
    pub lexical_scope: fn(&str) -> bool,
    /// Applicability policy for source signatures in this language.
    pub signature_matcher: Option<crate::SignatureMatcher>,
    /// Language-owned hierarchy order used by the authoritative resolver.
    pub dispatch_policy: crate::DispatchPolicy,
}
impl LanguageSemantics {
    pub const fn new(
        id: &'static str,
        call_namespace: CallNamespace,
        function_items_capture: bool,
        observe_bindings: BindingObserver,
    ) -> Self {
        Self {
            id,
            version: 2,
            path_sensitive_facts: false,
            filename_sensitive_facts: false,
            call_namespace,
            function_items_capture,
            observe_bindings,
            native_bindings: false,
            lexical_scope: |_| false,
            signature_matcher: None,
            dispatch_policy: crate::DispatchPolicy::ClassOverInterface,
        }
    }
}
/// Binding evidence that can be replayed when source is unavailable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeferredBinding {
    #[default]
    Hints,
    /// Hints cannot substitute for the missing source binding.
    RequiresSource,
    /// A package-level callable under an exact imported package path.
    PackageCallable,
    /// A package-level callable under one of the file's default imports.
    DefaultPackageCallable,
    /// A type under an exact imported package path.
    PackageType,
}

impl DeferredBinding {
    /// Whether the parked binding needs source before it can select a target.
    pub fn requires_source(self) -> bool {
        self == Self::RequiresSource
    }
}

/// Language policy for selecting evidence to carry across a snapshot boundary.
#[derive(Debug, Clone, Copy)]
pub enum DeferredBindingPolicy {
    /// Package selectors can be replayed using authoritative package identity.
    DeclaredPackages {
        /// Determines whether a package member is visible to another package.
        is_exported: fn(&str) -> bool,
    },
    /// A language adapter identifies calls that require source binding.
    RequireSourceWhen(fn(&Relation) -> bool),
}

impl DeferredBindingPolicy {
    /// Whether package-declaration evidence is available in this language.
    pub fn declared_packages(self) -> bool {
        matches!(self, Self::DeclaredPackages { .. })
    }

    /// Whether this package selector can be carried across repositories.
    pub fn exported_member(self, member: &str) -> bool {
        match self {
            Self::DeclaredPackages { is_exported } => is_exported(member),
            Self::RequireSourceWhen(_) => false,
        }
    }

    /// Classify a parked declaration or receiver binding.
    pub fn relation(self, relation: &Relation, imported_package: bool) -> DeferredBinding {
        match self {
            Self::RequireSourceWhen(needs_source) if needs_source(relation) => {
                DeferredBinding::RequiresSource
            }
            Self::DeclaredPackages { .. }
                if imported_package
                    && matches!(
                        relation.relation_type,
                        RelationType::Extends | RelationType::Implements
                    ) =>
            {
                DeferredBinding::PackageType
            }
            _ => DeferredBinding::Hints,
        }
    }
}

/// Default for languages without additional syntax-specific binding events.
pub fn no_additional_bindings(_: Node<'_>, _: &[u8], _: &mut LexicalCallTargets<'_>) {}
