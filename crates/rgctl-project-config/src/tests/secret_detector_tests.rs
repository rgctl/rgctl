//! Secret detector unit tests.
//!
//! Includes the `redact` char-boundary regression: head/tail must be whole
//! characters, never fixed byte slices.

use super::*;

#[test]
fn test_secret_detection() {
    let config = r#"
api_key: "sk_live_1234567890abcdef"
password: "mysecretpassword123"
debug: true
"#;
    let detector = SecretDetector::new();
    let secrets = detector.scan(config);
    assert!(secrets.len() >= 2);
    assert!(secrets.iter().any(|s| s.severity == Severity::Critical));
}

#[test]
fn test_false_positive_filtering() {
    let config = "password: changeme\napi_key: your_api_key_here\n";
    let detector = SecretDetector::new();
    let secrets = detector.scan(config);
    assert!(secrets.is_empty());
}

#[test]
fn test_redact_is_char_boundary_safe() {
    assert_eq!(redact("short"), "***");
    assert_eq!(redact("abcdefghij"), "abcd...ghij");
    // 8 CJK characters = 24 bytes: must be fully masked, not head/tail split
    // (a byte-length guard would reveal the whole secret).
    assert_eq!(redact("中文字符中文测试"), "***");
    assert_eq!(redact("密钥密钥密钥密钥"), "***");
    // 9 CJK characters: head/tail must be whole characters, never byte slices.
    assert_eq!(redact("中文字符中文测试密"), "中文字符...文测试密");
}
