//! Typed hierarchy and receiver intent shared by language adapters and resolution.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DispatchPolicy {
    PythonC3,
    CppLeftmost,
    #[default]
    ClassOverInterface,
    RubyModules,
    RustInherentOverTrait,
    RightmostMixins,
    EmbeddingPromotion,
}
impl DispatchPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PythonC3 => "python_c3",
            Self::CppLeftmost => "cpp_leftmost",
            Self::ClassOverInterface => "class_over_interface",
            Self::RubyModules => "ruby_modules",
            Self::RustInherentOverTrait => "rust_inherent_over_trait",
            Self::RightmostMixins => "rightmost_mixins",
            Self::EmbeddingPromotion => "go_promotion",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "python_c3" => Self::PythonC3,
            "cpp_leftmost" => Self::CppLeftmost,
            "class_over_interface" => Self::ClassOverInterface,
            "ruby_modules" => Self::RubyModules,
            "rust_inherent_over_trait" => Self::RustInherentOverTrait,
            "rightmost_mixins" => Self::RightmostMixins,
            "go_promotion" => Self::EmbeddingPromotion,
            _ => return None,
        })
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DispatchTypeKind {
    #[default]
    Class,
    Interface,
    Mixin,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeritageKind {
    Class,
    Interface,
    Mixin,
    Embedding,
}

/// Whether a source member participates in each kind of override contract.
/// Hiding a class member can still implement an independently declared interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideCapability {
    pub class: bool,
    pub interface: bool,
    pub inheritable: bool,
}
impl OverrideCapability {
    pub const ALL: Self = Self {
        class: true,
        interface: true,
        inheritable: true,
    };
    pub const NONE: Self = Self {
        class: false,
        interface: false,
        inheritable: false,
    };
    pub const fn bits(self) -> u8 {
        self.class as u8 | ((self.interface as u8) << 1) | ((self.inheritable as u8) << 2)
    }
    pub const fn from_bits(bits: u8) -> Self {
        Self {
            class: bits & 1 != 0,
            interface: bits & 2 != 0,
            inheritable: bits & 4 != 0,
        }
    }
}
impl Default for OverrideCapability {
    fn default() -> Self {
        Self::ALL
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DispatchKind {
    /// A proven declared receiver type; does not enumerate runtime implementations.
    Receiver,
    SelfReceiver,
    /// Begin lookup after the lexical declaring type, never at its child override.
    Parent,
    /// A source-selected trait/base in the lexical type's ancestry.
    NamedParent,
    /// A concrete source implementation selected by a named trait.
    TraitImplementation,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallDispatch {
    pub kind: DispatchKind,
    /// Qualified declared receiver type, or lexical declaring type for parent calls.
    pub owner: Box<str>,
    /// Qualified selected base/trait for NamedParent or TraitImplementation.
    pub selector: Option<Box<str>>,
}

/// Language-owned authorization for resolving one source call.
/// Written member syntax is not evidence that a same-named free declaration is
/// its target. Proven owners use `CallDispatch`; proven qualified bindings keep
/// their full declaration family instead of falling back to a bare selector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallBinding {
    /// A language-authorized named function/static/module lookup.
    #[default]
    Named,
    /// A member call; requires declared receiver or exact lexical binding proof.
    Receiver,
    /// A source-proven qualified declaration family; no bare-name fallback.
    Qualified,
    /// Invocation evidence is retained, but no named target is authorized.
    Unresolved,
}
impl CallBinding {
    pub fn is_named(&self) -> bool {
        *self == Self::Named
    }
}

/// Language-owned nominal type lookup scopes, ordered from nearest to farthest.
/// Names within a scope have equal priority; ambiguity is preserved in pass 2.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiverTypeLookup {
    pub scopes: Vec<Vec<Box<str>>>,
    /// Optional remaining struct-field accesses (`a.b.c` -> `["b", "c"]`) to follow
    /// on the resolved base type during Pass 2 cross-file dispatch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub field_chain: Vec<Box<str>>,
}
