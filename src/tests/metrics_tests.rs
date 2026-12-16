//! Regression tests for display truncation in `rgctl metrics`.

use super::truncate;

#[test]
fn truncate_keeps_short_names() {
    assert_eq!(truncate("short", 32), "short");
    assert_eq!(truncate("exact", 5), "exact");
}

#[test]
fn truncate_ascii_behaves_like_before() {
    assert_eq!(truncate("abcdefgh", 4), "abc…");
}

#[test]
fn truncate_never_splits_multibyte_char() {
    // "中文字符" is 12 bytes; a 4-byte budget must not cut inside a character.
    assert_eq!(truncate("中文字符", 4), "中…");
    // "中文abcdef" — the cut at byte 7 lands on an ASCII boundary here, but a
    // budget inside a multi-byte char must back off instead of panicking.
    assert_eq!(truncate("中文abcdef", 8), "中文a…");
    assert_eq!(truncate("中文abcdef", 5), "中…");
}

#[test]
fn truncate_handles_zero_budget() {
    assert_eq!(truncate("abcdef", 0), "…");
}
