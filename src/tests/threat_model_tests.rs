//! Regression tests for callee extraction in `rgctl vuln threat-model`.

use super::extract_call_callee;

#[test]
fn extracts_ascii_callee() {
    assert_eq!(
        extract_call_callee("subprocess.run(cmd)", "fallback"),
        "subprocess.run"
    );
    assert_eq!(
        extract_call_callee("os.system(payload)", "fallback"),
        "os.system"
    );
}

#[test]
fn multibyte_separator_does_not_panic() {
    // The separator before the callee is a 3-byte CJK character; the start index
    // must advance past the whole character, not one byte.
    assert_eq!(
        extract_call_callee("结果 subprocess.run(cmd)", "fallback"),
        "subprocess.run"
    );
    assert_eq!(extract_call_callee("调用run(cmd)", "fallback"), "run");
}

#[test]
fn falls_back_for_keywords_and_missing_call() {
    assert_eq!(extract_call_callee("if (x)", "fallback"), "fallback");
    assert_eq!(extract_call_callee("no call here", "fallback"), "fallback");
}
