use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use tempfile::tempdir;

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn leak_str(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn make_specs(files: &[(&'static str, &[u8])]) -> Vec<CodeDaemonAssetSpec> {
    files
        .iter()
        .map(|(name, payload)| CodeDaemonAssetSpec {
            filename: name,
            expected_size: payload.len() as u64,
            sha256: leak_str(sha256_hex(payload)),
        })
        .collect()
}

#[test]
fn pinned_code_daemon_assets_have_valid_sha256_and_urls() {
    assert_eq!(CODE_DAEMON_ASSETS.len(), 3);
    for spec in CODE_DAEMON_ASSETS {
        assert!(spec.expected_size > 0);
        assert_eq!(spec.sha256.len(), 64);
        assert!(
            spec.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid sha256 hex for {}",
            spec.filename
        );
        let url = asset_download_url(spec.filename);
        assert!(url.ends_with(spec.filename));
    }
}

#[test]
fn ensure_assets_downloads_verifies_and_reuses_cache() {
    let dir = tempdir().unwrap();
    let cache_dir = dir.path().join("models").join("code-daemon-embed-v1");
    let payloads: HashMap<&str, &[u8]> = HashMap::from([
        (CODE_DAEMON_ONNX_FILE, b"onnx-graph-bytes".as_slice()),
        (
            CODE_DAEMON_MODEL_DATA_FILE,
            b"weights-blob-bytes-123".as_slice(),
        ),
        (CODE_DAEMON_TOKENIZER_FILE, b"sp-tokenizer-bytes".as_slice()),
    ]);
    let specs = make_specs(&[
        (CODE_DAEMON_ONNX_FILE, payloads[CODE_DAEMON_ONNX_FILE]),
        (
            CODE_DAEMON_MODEL_DATA_FILE,
            payloads[CODE_DAEMON_MODEL_DATA_FILE],
        ),
        (
            CODE_DAEMON_TOKENIZER_FILE,
            payloads[CODE_DAEMON_TOKENIZER_FILE],
        ),
    ]);

    let mut fetch_calls = 0usize;
    let bundle = ensure_assets_in_dir(&cache_dir, &specs, |spec, _url, writer| {
        fetch_calls += 1;
        writer.write_all(payloads[spec.filename]).unwrap();
        Ok(())
    })
    .unwrap();

    assert_eq!(fetch_calls, 3);
    assert_eq!(
        fs::read(&bundle.model_path).unwrap(),
        payloads[CODE_DAEMON_ONNX_FILE]
    );
    assert_eq!(
        fs::read(&bundle.data_path).unwrap(),
        payloads[CODE_DAEMON_MODEL_DATA_FILE]
    );
    assert_eq!(
        fs::read(&bundle.tokenizer_path).unwrap(),
        payloads[CODE_DAEMON_TOKENIZER_FILE]
    );

    // No staging files left behind.
    let leftover_parts: Vec<_> = fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".part."))
        .collect();
    assert!(leftover_parts.is_empty());

    // Second call hits cache with zero fetches.
    let mut second_calls = 0usize;
    let cached = ensure_assets_in_dir(&cache_dir, &specs, |_spec, _url, _writer| {
        second_calls += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(second_calls, 0);
    assert_eq!(cached, bundle);
}

#[test]
fn ensure_assets_replaces_stale_or_lfs_pointer_sized_file() {
    let dir = tempdir().unwrap();
    let cache_dir = dir.path().join("code-daemon-embed-v1");
    fs::create_dir_all(&cache_dir).unwrap();

    let payload = b"actual-model-weights-data-longer-than-pointer";
    let specs = make_specs(&[(CODE_DAEMON_MODEL_DATA_FILE, payload)]);

    // Simulate a truncated / LFS-pointer file of wrong length.
    fs::write(cache_dir.join(CODE_DAEMON_MODEL_DATA_FILE), b"short").unwrap();

    let mut fetch_calls = 0usize;
    let bundle = ensure_assets_in_dir(&cache_dir, &specs, |_spec, _url, writer| {
        fetch_calls += 1;
        writer.write_all(payload).unwrap();
        Ok(())
    })
    .unwrap();

    assert_eq!(fetch_calls, 1);
    assert_eq!(fs::read(&bundle.data_path).unwrap(), payload);
}

#[test]
fn ensure_assets_rejects_sha256_mismatch_and_cleans_staging() {
    let dir = tempdir().unwrap();
    let cache_dir = dir.path().join("code-daemon-embed-v1");
    let specs = make_specs(&[(CODE_DAEMON_ONNX_FILE, b"expected-bytes")]);

    let err = ensure_assets_in_dir(&cache_dir, &specs, |_spec, _url, writer| {
        // Same byte length, different content -> SHA-256 mismatch.
        writer.write_all(b"corrupt!-bytes").unwrap();
        Ok(())
    })
    .unwrap_err();

    let msg = err.to_string();
    assert!(msg.contains("SHA-256 mismatch"), "unexpected error: {msg}");
    assert!(!cache_dir.join(CODE_DAEMON_ONNX_FILE).exists());
    let leftover: Vec<_> = fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert!(leftover.is_empty(), "leftover staging files: {leftover:?}");
}

#[test]
fn ensure_assets_rejects_size_mismatch_and_cleans_staging() {
    let dir = tempdir().unwrap();
    let cache_dir = dir.path().join("code-daemon-embed-v1");
    let specs = make_specs(&[(CODE_DAEMON_ONNX_FILE, b"expected-bytes")]);

    let err = ensure_assets_in_dir(&cache_dir, &specs, |_spec, _url, writer| {
        writer.write_all(b"short").unwrap();
        Ok(())
    })
    .unwrap_err();

    let msg = err.to_string();
    assert!(msg.contains("unexpected size"), "unexpected error: {msg}");
    assert!(!cache_dir.join(CODE_DAEMON_ONNX_FILE).exists());
}

#[test]
fn ensure_assets_propagates_fetch_error_and_cleans_staging() {
    let dir = tempdir().unwrap();
    let cache_dir = dir.path().join("code-daemon-embed-v1");
    let specs = make_specs(&[(CODE_DAEMON_ONNX_FILE, b"expected-bytes")]);

    let err = ensure_assets_in_dir(&cache_dir, &specs, |_spec, _url, _writer| {
        Err(Error::ConfigError("network unreachable".into()))
    })
    .unwrap_err();

    assert!(err.to_string().contains("network unreachable"));
    assert!(!cache_dir.join(CODE_DAEMON_ONNX_FILE).exists());
    let leftover: Vec<_> = fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert!(leftover.is_empty());
}
