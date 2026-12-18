//! [`faxenoff/code-daemon-embed-v1`](https://huggingface.co/faxenoff/code-daemon-embed-v1) embedder.

#[cfg(feature = "semantic-onnx")]
use crate::semantic_onnx::{Postprocess, SharedOnnxEmbedder};
#[cfg(feature = "semantic-onnx")]
use crate::semantic_onnx_tokenizer::{OnnxTokenizer, resolve_sentencepiece_path};
use rgctl_error::{Error, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

/// Stable model id stored in semantic indexes built with code-daemon.
pub const CODE_DAEMON_MODEL_ID: &str = "code-daemon:v1";

/// Hugging Face repository hosting the pinned `code-daemon-embed-v1` ONNX bundle.
pub const CODE_DAEMON_HF_REPO: &str = "faxenoff/code-daemon-embed-v1";

/// Immutable Hugging Face revision matching the `code-daemon:v1` SentencePiece IDs and weights.
pub const CODE_DAEMON_HF_REVISION: &str = "fac326ef8d643c3ca84dc4ab96f9d70df84043e3";

/// Environment variable overriding the root directory for cached runtime models.
pub const CODE_DAEMON_CACHE_ENV: &str = "RGCTL_MODEL_CACHE_DIR";

/// Environment variable overriding the base download URL (for mirrors or tests).
pub const CODE_DAEMON_BASE_URL_ENV: &str = "RGCTL_CODE_DAEMON_BASE_URL";

/// Native embedding width before MRL truncation.
pub const CODE_DAEMON_NATIVE_DIMS: usize = 768;

/// Default max sequence length for code-daemon.
pub const CODE_DAEMON_MAX_SEQ_LEN: usize = 128;

/// Recommended MRL truncation sizes (must be multiples of 8 for binary quant).
pub const CODE_DAEMON_MRL_DIMS: [usize; 3] = [256, 512, 768];

/// Default ONNX filename in the model bundle directory (FP32; INT8 requires newer ORT ops).
pub const CODE_DAEMON_ONNX_FILE: &str = "model.onnx";

/// External ONNX initializer weights filename referenced by [`CODE_DAEMON_ONNX_FILE`].
pub const CODE_DAEMON_MODEL_DATA_FILE: &str = "model.onnx.data";

/// Default SentencePiece filename in the model bundle directory.
pub const CODE_DAEMON_TOKENIZER_FILE: &str = "sentencepiece.bpe.model";

/// Pinned model asset metadata for integrity-verified runtime downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeDaemonAssetSpec {
    /// Filename within the Hugging Face revision and local cache directory.
    pub filename: &'static str,
    /// Exact byte length of the pinned asset.
    pub expected_size: u64,
    /// Expected lowercase hex SHA-256 digest.
    pub sha256: &'static str,
}

/// All three pinned files required by `code-daemon:v1`.
pub const CODE_DAEMON_ASSETS: [CodeDaemonAssetSpec; 3] = [
    CodeDaemonAssetSpec {
        filename: CODE_DAEMON_ONNX_FILE,
        expected_size: 401_005,
        sha256: "cbadf94d27eaf84c23b4d83004640b04997af29eec5f5906fca7f2f87761e2c1",
    },
    CodeDaemonAssetSpec {
        filename: CODE_DAEMON_MODEL_DATA_FILE,
        expected_size: 215_744_512,
        sha256: "df20d8d73699c91ed681f460dae498bfdca6c6de8d45f65e48841a4a60a47794",
    },
    CodeDaemonAssetSpec {
        filename: CODE_DAEMON_TOKENIZER_FILE,
        expected_size: 752_604,
        sha256: "e571e6ea78112c80b29b17132fe7cf222725590d08aa983717bb7151f53f6971",
    },
];

/// Resolved local paths for a complete `code-daemon-embed-v1` model bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeDaemonBundlePaths {
    /// Path to `model.onnx`.
    pub model_path: PathBuf,
    /// Path to `model.onnx.data`.
    pub data_path: PathBuf,
    /// Path to `sentencepiece.bpe.model`.
    pub tokenizer_path: PathBuf,
}

/// Default model directory under a repository root.
pub fn default_model_dir(repo_root: &Path) -> PathBuf {
    repo_root
        .join(".rgctl")
        .join("models")
        .join("code-daemon-embed-v1")
}

/// Default ONNX path under a repository root.
pub fn default_model_path(repo_root: &Path) -> PathBuf {
    default_model_dir(repo_root).join(CODE_DAEMON_ONNX_FILE)
}

/// Default SentencePiece path under a repository root.
pub fn default_tokenizer_path(repo_root: &Path) -> PathBuf {
    default_model_dir(repo_root).join(CODE_DAEMON_TOKENIZER_FILE)
}

/// Default user cache directory for runtime-downloaded `code-daemon-embed-v1` weights.
///
/// Honors `RGCTL_MODEL_CACHE_DIR` when set; otherwise uses the platform cache directory
/// (`<cache_dir>/rgctl/models/code-daemon-embed-v1`, falling back to temp dir).
pub fn user_model_cache_dir() -> PathBuf {
    if let Ok(custom) = std::env::var(CODE_DAEMON_CACHE_ENV) {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("code-daemon-embed-v1");
        }
    }
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("rgctl")
        .join("models")
        .join("code-daemon-embed-v1")
}

/// Resolve the download URL for a pinned `code-daemon-embed-v1` asset.
pub fn asset_download_url(filename: &str) -> String {
    if let Ok(base) = std::env::var(CODE_DAEMON_BASE_URL_ENV) {
        let trimmed = base.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return format!("{trimmed}/{filename}");
        }
    }
    format!(
        "https://huggingface.co/{CODE_DAEMON_HF_REPO}/resolve/{CODE_DAEMON_HF_REVISION}/{filename}"
    )
}

/// Ensure every asset in `specs` exists in `dir` with the expected byte size,
/// streaming any missing or mismatched asset via `fetch` with SHA-256 verification
/// and atomic rename.
pub fn ensure_assets_in_dir<F>(
    dir: &Path,
    specs: &[CodeDaemonAssetSpec],
    mut fetch: F,
) -> Result<CodeDaemonBundlePaths>
where
    F: FnMut(&CodeDaemonAssetSpec, &str, &mut dyn Write) -> Result<()>,
{
    for spec in specs {
        let dest = dir.join(spec.filename);
        if is_cached_with_expected_size(&dest, spec.expected_size) {
            continue;
        }
        fs::create_dir_all(dir).map_err(|err| {
            Error::ConfigError(format!(
                "create model cache directory {}: {err}",
                dir.display()
            ))
        })?;

        let url = asset_download_url(spec.filename);
        let part_path = staging_path(dir, spec.filename);
        let outcome = stream_and_verify(&part_path, spec, &url, &mut fetch);
        if let Err(err) = outcome {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }
        promote_staged_file(&part_path, &dest, spec.expected_size)?;
    }

    Ok(CodeDaemonBundlePaths {
        model_path: dir.join(CODE_DAEMON_ONNX_FILE),
        data_path: dir.join(CODE_DAEMON_MODEL_DATA_FILE),
        tokenizer_path: dir.join(CODE_DAEMON_TOKENIZER_FILE),
    })
}

fn is_cached_with_expected_size(path: &Path, expected_size: u64) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.len() == expected_size)
        .unwrap_or(false)
}

fn staging_path(dir: &Path, filename: &str) -> PathBuf {
    let unique = uuid::Uuid::new_v4().simple();
    dir.join(format!(".{filename}.part.{}.{unique}", std::process::id()))
}

struct HashingWriter<W: Write> {
    inner: W,
    hasher: Sha256,
    bytes_written: u64,
}

impl<W: Write> HashingWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            bytes_written: 0,
        }
    }

    fn finish(mut self) -> io::Result<(u64, String)> {
        self.inner.flush()?;
        let digest = self.hasher.finalize();
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        Ok((self.bytes_written, hex))
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        self.bytes_written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn stream_and_verify<F>(
    part_path: &Path,
    spec: &CodeDaemonAssetSpec,
    url: &str,
    fetch: &mut F,
) -> Result<()>
where
    F: FnMut(&CodeDaemonAssetSpec, &str, &mut dyn Write) -> Result<()>,
{
    let file = File::create(part_path).map_err(|err| {
        Error::ConfigError(format!(
            "create temporary model file {}: {err}",
            part_path.display()
        ))
    })?;
    let mut writer = HashingWriter::new(BufWriter::with_capacity(64 * 1024, file));
    fetch(spec, url, &mut writer)?;
    let (actual_size, actual_sha256) = writer.finish().map_err(|err| {
        Error::ConfigError(format!(
            "flush downloaded model file {}: {err}",
            part_path.display()
        ))
    })?;

    if actual_size != spec.expected_size {
        return Err(Error::ConfigError(format!(
            "downloaded {} has unexpected size: got {} bytes, expected {} bytes (from {})",
            spec.filename, actual_size, spec.expected_size, url
        )));
    }
    if actual_sha256 != spec.sha256 {
        return Err(Error::ConfigError(format!(
            "SHA-256 mismatch for {}: got {}, expected {} (from {})",
            spec.filename, actual_sha256, spec.sha256, url
        )));
    }
    Ok(())
}

fn promote_staged_file(part_path: &Path, dest: &Path, expected_size: u64) -> Result<()> {
    match fs::rename(part_path, dest) {
        Ok(()) => Ok(()),
        Err(err) => {
            if is_cached_with_expected_size(dest, expected_size) {
                let _ = fs::remove_file(part_path);
                return Ok(());
            }
            if dest.exists() {
                let _ = fs::remove_file(dest);
                if fs::rename(part_path, dest).is_ok() {
                    return Ok(());
                }
            }
            let _ = fs::remove_file(part_path);
            Err(Error::ConfigError(format!(
                "move downloaded model into {}: {err}",
                dest.display()
            )))
        }
    }
}

/// Download any missing `code-daemon-embed-v1` files into [`user_model_cache_dir`]
/// with streaming SHA-256 verification.
#[cfg(feature = "semantic-onnx")]
pub fn ensure_code_daemon_model_cached() -> Result<CodeDaemonBundlePaths> {
    let cache_dir = user_model_cache_dir();
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .user_agent(concat!("rgctl/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| {
            Error::ConfigError(format!("build HTTP client for model download: {err}"))
        })?;

    ensure_assets_in_dir(&cache_dir, &CODE_DAEMON_ASSETS, |spec, url, writer| {
        let size_mb = spec.expected_size as f64 / (1024.0 * 1024.0);
        tracing::info!(
            file = spec.filename,
            url = url,
            size_bytes = spec.expected_size,
            cache_dir = %cache_dir.display(),
            "downloading code-daemon-embed-v1 asset"
        );
        eprintln!(
            "Downloading code-daemon-embed-v1/{} ({:.1} MB) -> {}",
            spec.filename,
            size_mb,
            cache_dir.display()
        );

        let mut response = client.get(url).send().map_err(|err| {
            Error::ConfigError(format!(
                "failed to download {} from {url}: {err}. \
                 To work offline, use the default `--embedder vocab`, pass `--model <path>`, \
                 or pre-populate {}",
                spec.filename,
                cache_dir.display()
            ))
        })?;

        let status = response.status();
        if !status.is_success() {
            return Err(Error::ConfigError(format!(
                "failed to download {} from {url}: HTTP {status}. \
                 To work offline, use `--embedder vocab` or pass `--model <path>`",
                spec.filename
            )));
        }

        io::copy(&mut response, writer).map_err(|err| {
            Error::ConfigError(format!(
                "interrupted while downloading {} from {url}: {err}",
                spec.filename
            ))
        })?;
        Ok(())
    })
}

/// Validate MRL dimensions for code-daemon indexes.
pub fn validate_mrl_dimensions(dimensions: usize) -> Result<()> {
    if dimensions > CODE_DAEMON_NATIVE_DIMS {
        return Err(Error::ConfigError(format!(
            "code-daemon supports at most {CODE_DAEMON_NATIVE_DIMS} dimensions (MRL); got {dimensions}"
        )));
    }
    if !dimensions.is_multiple_of(8) {
        return Err(Error::ConfigError(
            "code-daemon dimensions must be a multiple of 8 for binary quantization".into(),
        ));
    }
    Ok(())
}

/// Load code-daemon ONNX embedder with SentencePiece + MRL + L2 normalization.
#[cfg(feature = "semantic-onnx")]
pub fn load_code_daemon_embedder(
    model_path: &Path,
    tokenizer_path: Option<&Path>,
    dimensions: usize,
) -> Result<SharedOnnxEmbedder> {
    validate_mrl_dimensions(dimensions)?;
    let sp_path = resolve_sentencepiece_path(model_path, tokenizer_path)?;
    load_code_daemon_with_tokenizer(&sp_path, dimensions, |tokenizer| {
        SharedOnnxEmbedder::load_with(
            model_path,
            CODE_DAEMON_MODEL_ID,
            dimensions,
            CODE_DAEMON_NATIVE_DIMS,
            tokenizer,
            Postprocess::CodeDaemonMrl,
        )
    })
}

/// Load the cached `code-daemon-embed-v1` embedder, downloading verified weights on first use.
#[cfg(feature = "semantic-onnx")]
pub fn load_cached_code_daemon_embedder(dimensions: usize) -> Result<SharedOnnxEmbedder> {
    validate_mrl_dimensions(dimensions)?;
    let bundle = ensure_code_daemon_model_cached()?;
    load_code_daemon_embedder(&bundle.model_path, Some(&bundle.tokenizer_path), dimensions)
}

#[cfg(feature = "semantic-onnx")]
fn load_code_daemon_with_tokenizer<F>(
    sp_path: &Path,
    dimensions: usize,
    load: F,
) -> Result<SharedOnnxEmbedder>
where
    F: FnOnce(OnnxTokenizer) -> Result<SharedOnnxEmbedder>,
{
    validate_mrl_dimensions(dimensions)?;
    let tokenizer = OnnxTokenizer::SentencePiece {
        path: sp_path.to_path_buf(),
        max_seq_len: CODE_DAEMON_MAX_SEQ_LEN,
        bos_id: 2,
        eos_id: 3,
        pad_id: 0,
    };
    load(tokenizer)
}

#[cfg(test)]
#[path = "tests/semantic_code_daemon_tests.rs"]
mod semantic_code_daemon_tests;
