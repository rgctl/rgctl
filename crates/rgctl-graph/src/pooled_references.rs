//! Identity of shared references whose lifetime is determined by live Uses edges.
use crate::{schema::NodeType, stable_key::NAMESPACE_RGCTL};
use std::sync::LazyLock;
use uuid::Uuid;

static INCLUDE_NAMESPACE: LazyLock<Uuid> =
    LazyLock::new(|| Uuid::new_v5(&NAMESPACE_RGCTL, b"c-include-reference"));

/// Stable identity of one normalized C-preprocessor include reference.
/// The namespace and bytes preserve the existing pooled-reference ID contract.
pub fn c_include_reference_id(name: &str) -> Uuid {
    Uuid::new_v5(&INCLUDE_NAMESPACE, name.as_bytes())
}

/// Recognize this reference family from hot columns without decoding properties.
/// Other fileless imports, even with the same name, are outside its lifecycle.
pub fn is_c_include_reference(
    id: Uuid,
    name: &str,
    node_type: NodeType,
    file_path: Option<&str>,
) -> bool {
    node_type == NodeType::Import && file_path.is_none() && id == c_include_reference_id(name)
}
