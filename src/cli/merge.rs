//! `rgctl merge` — cross-repo park-and-resolve into one snapshot.

use super::args::OutputFormat;
use super::context::CliContext;
use anyhow::{Context, Result, bail};
use rgctl_analysis::{CfgPdgArchive, CfgPdgArchiveMmap, StreamingCfgPdgArchiveWriter};
use rgctl_extraction::{MergeReport, merge::merge_repositories_with_remap};
use rgctl_graph::SnapshotNodeStore;
use std::path::PathBuf;

pub struct MergeArgs {
    pub repos: Vec<PathBuf>,
    pub output_dir: PathBuf,
}

pub fn run(ctx: &CliContext, args: MergeArgs) -> Result<()> {
    if args.repos.is_empty() {
        bail!("rgctl merge requires at least one repository path");
    }
    // Store `(archive_path, repo_name, [(offset, len, old_id, new_id)])` instead of
    // keeping every input mmap open simultaneously; sort by file offset for sequential reads.
    let mut archives = Vec::new();
    let report =
        merge_repositories_with_remap(&args.repos, &args.output_dir, |dir, name, digest, remap| {
            let path = dir
                .join("analysis")
                .join(rgctl_analysis::CFG_PDG_ARCHIVE_FILE);
            if path.is_file() {
                match CfgPdgArchiveMmap::open(&path) {
                    Ok(archive) if archive.graph_digest() == Some(digest) => {
                        let mut entries = Vec::new();
                        archive.for_each_primary_toc_entry(|old, offset, len| {
                            if let Some(&new) = remap.get(&old) {
                                entries.push((offset, len, old, new));
                            }
                        });
                        entries.sort_unstable_by_key(|&(offset, _, _, _)| offset);
                        archives.push((path, name.to_owned(), entries));
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(
                            path = %path.display(),
                            error = %err,
                            "skipping unreadable or incompatible CFG/PDG archive during merge"
                        );
                    }
                }
            }
            Ok(())
        })
        .with_context(|| {
            format!(
                "merge {} repos into {}",
                args.repos.len(),
                args.output_dir.display()
            )
        })?;
    let path = CfgPdgArchive::default_path(&args.output_dir);
    if archives.is_empty() {
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
    } else {
        let merged = SnapshotNodeStore::open_from_repo(&args.output_dir)?;
        let merged_digest = if archives.len() == args.repos.len() {
            Some(merged.content_digest()?)
        } else {
            None
        };
        let mut writer =
            StreamingCfgPdgArchiveWriter::create_preserving(&path, merged_digest, &[])?;
        let mut scratch = Vec::new();
        for (archive_path, name, entries) in archives {
            let archive = CfgPdgArchiveMmap::open(&archive_path)?;
            for (offset, len, old, new) in entries {
                if let Some(alias) =
                    archive.rewrite_record_header_at(offset, len, old, new, &name, &mut scratch)?
                {
                    writer.append(new, Some(alias), &scratch)?;
                }
            }
        }
        writer.finish()?;
    }
    emit_report(ctx, &report)?;
    Ok(())
}

fn emit_report(ctx: &CliContext, report: &MergeReport) -> Result<()> {
    match ctx.format {
        OutputFormat::Json => {
            let payload = serde_json::json!({
                "schema_version": 1,
                "command": "merge",
                "repos_merged": report.repos_merged,
                "total_nodes": report.total_nodes,
                "total_edges": report.total_edges,
                "parked_relations_evaluated": report.parked_relations_evaluated,
                "cross_repo_edges_resolved": report.cross_repo_edges_resolved,
                "stubs_rewired": report.stubs_rewired,
                "ambiguous_skipped": report.ambiguous_skipped,
            });
            ctx.emit_json_value(&payload)?;
        }
        OutputFormat::Text
        | OutputFormat::Graphviz
        | OutputFormat::Mermaid
        | OutputFormat::Sarif => {
            let text = format!(
                "Merged {} repos → {} nodes, {} edges\n\
                 parked evaluated: {}\n\
                 cross-repo resolved: {}\n\
                 stubs rewired: {}\n\
                 ambiguous skipped: {}\n",
                report.repos_merged,
                report.total_nodes,
                report.total_edges,
                report.parked_relations_evaluated,
                report.cross_repo_edges_resolved,
                report.stubs_rewired,
                report.ambiguous_skipped,
            );
            ctx.emit(&text)?;
        }
    }
    Ok(())
}
