//! Regression tests for hash prefix formatting in `rgctl clones`.

use super::hash_prefix;

#[test]
fn hash_prefix_truncates_ascii() {
    assert_eq!(hash_prefix("0123456789abcdef"), "0123456789ab");
    assert_eq!(hash_prefix("short"), "short");
    assert_eq!(hash_prefix(""), "");
}

#[test]
fn hash_prefix_never_splits_multibyte_char() {
    // 4 ASCII bytes + 3 CJK chars: byte 12 falls inside the third CJK char
    // (10..13), so the prefix must back off to byte 10 instead of panicking.
    let prefix = hash_prefix("abcd中文中文中文");
    assert_eq!(prefix, "abcd中文");
    assert_eq!(prefix.len(), 10);

    // Same with a 2-byte character straddling the cut: `é` occupies bytes
    // 11..13, so the prefix must back off to byte 11.
    let prefix = hash_prefix("abcdefghijkéz");
    assert_eq!(prefix, "abcdefghijk");
}
