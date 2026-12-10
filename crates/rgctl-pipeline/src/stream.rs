//! Bounded-channel streaming between parallel extractors and sequential graph merge.

use crate::parallel::with_pool;
use crossbeam::channel::{Receiver, bounded};
use rayon::prelude::*;
use rgctl_error::Result;
use rgctl_extraction::{ExtractionTail, Extractor, FileExtraction, GraphBuilder};
use rgctl_registry::LanguageRegistry;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Default in-flight extraction cap (~1024 file buffers max between extract and merge).
pub const DEFAULT_STREAM_CHANNEL_CAPACITY: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionFailure {
    pub path: PathBuf,
    pub error: String,
}

/// CPU-sum / wall sub-timings for [`stream_into_graph`] (Instant only; no extra I/O).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExtractPhaseTimings {
    /// Sum of `fs::read` across worker threads (can exceed wall).
    pub read_cpu: Duration,
    /// Sum of plugin extract (`extract_file_with_source`) across workers (can exceed wall).
    pub parse_cpu: Duration,
    /// Sequential pass-1 merge wall on the consumer thread.
    pub pass1_wall: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamStats {
    pub files_processed: usize,
    pub extraction_failures: Vec<ExtractionFailure>,
    pub extract_phases: ExtractPhaseTimings,
    /// Absolute path string → BLAKE3 hex from extract workers (feeds FileTracker).
    pub file_hashes: HashMap<String, String>,
}

/// Lossless sidecar payloads collected during streaming merge (moved out of FileExtraction).
#[derive(Debug, Default)]
pub struct LosslessSidecarBatch {
    /// Worker-compressed RGCS frames.
    pub frames: Vec<rgctl_graph::LosslessFrame>,
    /// Worker-built Green-CST columns.
    pub cst_files: Vec<rgctl_graph::CstFileColumns>,
}

enum StreamItem {
    Extracted(Box<FileExtraction>),
    BinarySkipped { path: PathBuf, hash: String },
    Failed(ExtractionFailure),
}

fn start_parallel_extraction_items(
    thread_count: Option<usize>,
    extractor: Arc<Extractor>,
    files: Arc<Vec<PathBuf>>,
    capacity: usize,
    on_file_done: impl Fn() + Send + Sync + 'static,
    read_ns: Arc<AtomicU64>,
    parse_ns: Arc<AtomicU64>,
) -> Receiver<StreamItem> {
    let (tx, rx) = bounded(capacity);
    std::thread::spawn(move || {
        with_pool(thread_count, || {
            files.par_iter().for_each(|path| {
                let read_start = Instant::now();
                let read_result = std::fs::read(path);
                read_ns.fetch_add(
                    duration_as_nanos_u64(read_start.elapsed()),
                    Ordering::Relaxed,
                );
                match read_result {
                    Ok(source) => {
                        if rgctl_extraction::discovery::is_binary_bytes(&source) {
                            let hash = rgctl_graph::content_store::hash_bytes(&source);
                            let _ = tx.send(StreamItem::BinarySkipped {
                                path: path.clone(),
                                hash,
                            });
                            on_file_done();
                            return;
                        }
                        let parse_start = Instant::now();
                        let extracted = extractor.extract_file_with_source(path, source);
                        parse_ns.fetch_add(
                            duration_as_nanos_u64(parse_start.elapsed()),
                            Ordering::Relaxed,
                        );
                        match extracted {
                            Ok(extraction) => {
                                let _ = tx.send(StreamItem::Extracted(Box::new(extraction)));
                            }
                            Err(err) => {
                                let _ = tx.send(StreamItem::Failed(ExtractionFailure {
                                    path: path.clone(),
                                    error: err.to_string(),
                                }));
                            }
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(StreamItem::Failed(ExtractionFailure {
                            path: path.clone(),
                            error: err.to_string(),
                        }));
                    }
                }
                on_file_done();
            });
        });
    });
    rx
}

/// Run parallel extractors into a bounded channel while the caller consumes on the main thread.
pub fn start_parallel_extraction(
    thread_count: Option<usize>,
    extractor: Arc<Extractor>,
    files: Arc<Vec<PathBuf>>,
    capacity: usize,
    on_file_done: impl Fn() + Send + Sync + 'static,
    read_ns: Arc<AtomicU64>,
    parse_ns: Arc<AtomicU64>,
) -> Receiver<std::result::Result<FileExtraction, ExtractionFailure>> {
    let (tx, rx) = bounded(capacity);
    std::thread::spawn(move || {
        with_pool(thread_count, || {
            files.par_iter().for_each(|path| {
                let read_start = Instant::now();
                let read_result = std::fs::read(path);
                read_ns.fetch_add(
                    duration_as_nanos_u64(read_start.elapsed()),
                    Ordering::Relaxed,
                );
                match read_result {
                    Ok(source) => {
                        if rgctl_extraction::discovery::is_binary_bytes(&source) {
                            on_file_done();
                            return;
                        }
                        let parse_start = Instant::now();
                        let extracted = extractor.extract_file_with_source(path, source);
                        parse_ns.fetch_add(
                            duration_as_nanos_u64(parse_start.elapsed()),
                            Ordering::Relaxed,
                        );
                        match extracted {
                            Ok(extraction) => {
                                let _ = tx.send(Ok(extraction));
                            }
                            Err(err) => {
                                let _ = tx.send(Err(ExtractionFailure {
                                    path: path.clone(),
                                    error: err.to_string(),
                                }));
                            }
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(ExtractionFailure {
                            path: path.clone(),
                            error: err.to_string(),
                        }));
                    }
                }
                on_file_done();
            });
        });
    });
    rx
}

/// Extract in parallel, merge pass-1 immediately, and retain only relation tails for pass 2.
pub fn stream_into_graph(
    thread_count: Option<usize>,
    extractor: &Extractor,
    _registry: Arc<LanguageRegistry>,
    files: &[PathBuf],
    capacity: usize,
    builder: &mut GraphBuilder,
    on_file_done: impl Fn() + Send + Sync + 'static,
) -> Result<(StreamStats, Vec<ExtractionTail>, LosslessSidecarBatch)> {
    stream_into_graph_observing(
        thread_count,
        extractor,
        files,
        capacity,
        builder,
        on_file_done,
        |_| {},
    )
}

/// Stream pass 1 while borrowing each extraction for additional indexing.
pub fn stream_into_graph_observing(
    thread_count: Option<usize>,
    extractor: &Extractor,
    files: &[PathBuf],
    capacity: usize,
    builder: &mut GraphBuilder,
    on_file_done: impl Fn() + Send + Sync + 'static,
    mut observe: impl FnMut(&FileExtraction),
) -> Result<(StreamStats, Vec<ExtractionTail>, LosslessSidecarBatch)> {
    let files = Arc::new(files.to_vec());
    let file_count = files.len();
    let read_ns = Arc::new(AtomicU64::new(0));
    let parse_ns = Arc::new(AtomicU64::new(0));
    let rx = start_parallel_extraction_items(
        thread_count,
        Arc::new(extractor.clone()),
        files,
        capacity,
        on_file_done,
        Arc::clone(&read_ns),
        Arc::clone(&parse_ns),
    );

    let mut tails = Vec::with_capacity(file_count);
    let mut stats = StreamStats::default();
    stats.file_hashes.reserve(file_count);
    let mut lossless = LosslessSidecarBatch::default();
    let mut pass1_wall = Duration::ZERO;
    while let Ok(item) = rx.recv() {
        match item {
            StreamItem::Extracted(mut extraction) => {
                observe(&extraction);
                if let Some(hash) = extraction.file_hash.take() {
                    stats
                        .file_hashes
                        .insert(extraction.path.to_string_lossy().into_owned(), hash);
                }
                if let Some(frame) = extraction.lossless_frame.take() {
                    lossless.frames.push(frame);
                }
                if let Some(cst) = extraction.green_cst.take() {
                    lossless.cst_files.push(cst);
                }
                let pass1_start = Instant::now();
                tails.push(extractor.populate_pass1(&mut extraction, builder)?);
                pass1_wall += pass1_start.elapsed();
                stats.files_processed += 1;
            }
            StreamItem::BinarySkipped { path, hash } => {
                stats
                    .file_hashes
                    .insert(path.to_string_lossy().into_owned(), hash);
            }
            StreamItem::Failed(failure) => {
                stats.extraction_failures.push(failure);
            }
        }
    }

    stats.extract_phases = ExtractPhaseTimings {
        read_cpu: Duration::from_nanos(read_ns.load(Ordering::Relaxed)),
        parse_cpu: Duration::from_nanos(parse_ns.load(Ordering::Relaxed)),
        pass1_wall,
    };

    Ok((stats, tails, lossless))
}

fn duration_as_nanos_u64(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn stream_reports_extraction_failures() {
        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(Arc::clone(&registry));
        let mut builder = GraphBuilder::new();
        let missing = TempDir::new().unwrap().path().join("missing.rs");

        let (stats, tails, _lossless_sidecars) = stream_into_graph(
            Some(1),
            &extractor,
            registry,
            &[missing.clone()],
            8,
            &mut builder,
            || {},
        )
        .unwrap();

        assert_eq!(stats.files_processed, 0);
        assert_eq!(stats.extraction_failures.len(), 1);
        assert_eq!(stats.extraction_failures[0].path, missing);
        assert!(tails.is_empty());
    }

    #[test]
    fn stream_records_extract_phase_timings() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("ok.rs");
        std::fs::write(&path, "fn hello() {}\n").unwrap();

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(Arc::clone(&registry));
        let mut builder = GraphBuilder::new();

        let (stats, tails, _lossless_sidecars) = stream_into_graph(
            Some(1),
            &extractor,
            registry,
            &[path],
            8,
            &mut builder,
            || {},
        )
        .unwrap();

        assert_eq!(stats.files_processed, 1);
        assert_eq!(tails.len(), 1);
        assert!(stats.extract_phases.parse_cpu > Duration::ZERO);
        assert!(stats.extract_phases.pass1_wall > Duration::ZERO);
    }

    #[test]
    fn stream_skips_binary_files_without_failure() {
        let temp = TempDir::new().unwrap();
        let ok_path = temp.path().join("ok.rs");
        let bin_path = temp.path().join("binary.rs");
        std::fs::write(&ok_path, "fn hello() {}\n").unwrap();
        std::fs::write(&bin_path, b"fn fake()\0\x00\x00").unwrap();

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(Arc::clone(&registry));
        let mut builder = GraphBuilder::new();

        let (stats, tails, _) = stream_into_graph(
            Some(2),
            &extractor,
            registry,
            &[ok_path, bin_path.clone()],
            8,
            &mut builder,
            || {},
        )
        .unwrap();

        assert_eq!(stats.files_processed, 1);
        assert!(stats.extraction_failures.is_empty());
        assert_eq!(tails.len(), 1);
        assert!(
            stats
                .file_hashes
                .contains_key(bin_path.to_string_lossy().as_ref()),
            "skipped binary file hash should be recorded for warm FileTracker reuse"
        );
    }

    /// Synthetic stand-in for an ANTLR-generated lexer/parser: a single
    /// string built from `operands` chained `+` operators, which tree-sitter
    /// represents as an equally deep left-leaning tree.
    fn deeply_nested_java(operands: usize) -> String {
        let mut src = String::with_capacity(operands * 16 + 64);
        src.push_str("public class Deep {\n    public static final String S =\n");
        for _ in 0..operands - 1 {
            src.push_str("        \"x\" +\n");
        }
        src.push_str("        \"x\";\n}\n");
        src
    }

    /// Operand count well past real ANTLR output (~1k) and past the 8k chain
    /// that still overflowed a 16 MiB stack on Linux x86_64 when the Java
    /// non-call walkers were recursive.
    const DEEP_OPERANDS: usize = 8000;

    /// Regression test for a stack overflow that aborted `rgctl discover` on
    /// any repository containing an ANTLR-generated Java lexer or parser: the
    /// Java plugin's post-single-pass relation walkers recursed once per AST
    /// level. They are now bounded iterative walks (P10), so extraction must
    /// succeed on an explicit 2 MiB stack -- the default Rayon worker stack.
    ///
    /// A regression does not fail an assertion: it aborts the test binary with
    /// "fatal runtime error: stack overflow", which is how the bug presented.
    #[test]
    fn extraction_survives_deeply_nested_source_on_2mib_stack() {
        let src = deeply_nested_java(DEEP_OPERANDS);
        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(registry);

        let extraction = std::thread::Builder::new()
            .name("deep-java-2mib".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                extractor
                    .extract_file_with_source(std::path::Path::new("Deep.java"), src.into_bytes())
            })
            .unwrap()
            .join()
            .unwrap()
            .unwrap();

        // P15: a silent empty extraction must not pass.
        let names: Vec<&str> = extraction.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(
            names.contains(&"Deep"),
            "class Deep not extracted: {names:?}"
        );
    }

    /// Same input through the real streaming path on the default-stack pool:
    /// the file must be committed to the graph, not dropped or failed.
    #[test]
    fn stream_extracts_deeply_nested_source_on_default_pool() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("Deep.java");
        std::fs::write(&path, deeply_nested_java(DEEP_OPERANDS)).unwrap();

        let registry = Arc::new(rgctl_languages::default_registry());
        let extractor = Extractor::new(Arc::clone(&registry));
        let mut builder = GraphBuilder::new();

        let (stats, _tails, _lossless_sidecars) = stream_into_graph(
            Some(2),
            &extractor,
            registry,
            &[path],
            8,
            &mut builder,
            || {},
        )
        .unwrap();

        assert_eq!(stats.files_processed, 1);
        assert!(stats.extraction_failures.is_empty());
        // File node alone is 1; the class must also be present.
        assert!(
            builder.node_count() > 1,
            "expected symbols from Deep.java, got {} node(s)",
            builder.node_count()
        );
    }
}
