//! Stable source-import roles, shared by registry keys and persisted nodes.
use rgctl_plugin_api::{Symbol, SymbolType};

/// Binding offsets select occurrences; only semantic facets identify a source
/// declaration. In particular, importing and re-exporting the same target are
/// separate declarations, as are aliases in different lexical owners.
pub(super) fn discriminator(symbol: &Symbol) -> Option<String> {
    if symbol.symbol_type != SymbolType::Import {
        return None;
    }
    let binding = symbol.import_binding.as_ref()?;
    let mut hash = blake3::Hasher::new();
    hash.update(b"source-import-v1");
    fn field(hash: &mut blake3::Hasher, value: Option<&str>) {
        match value {
            Some(value) => {
                hash.update(&[1]);
                hash.update(&(value.len() as u64).to_le_bytes());
                hash.update(value.as_bytes());
            }
            None => {
                hash.update(&[0]);
            }
        }
    }
    field(
        &mut hash,
        symbol
            .identity_discriminator_str()
            .filter(|s| !s.is_empty()),
    );
    field(&mut hash, Some(&binding.local));
    field(&mut hash, Some(&binding.target));
    field(&mut hash, binding.scope_owner.as_deref());
    field(&mut hash, binding.module.as_deref());
    field(&mut hash, binding.imported.as_deref());
    hash.update(&[u8::from(binding.exported), u8::from(binding.type_only)]);
    match binding.arity {
        Some(arity) => {
            hash.update(&[1]);
            hash.update(&arity.to_le_bytes());
        }
        None => {
            hash.update(&[0]);
        }
    }
    Some(format!("source-import:{}", hash.finalize().to_hex()))
}
