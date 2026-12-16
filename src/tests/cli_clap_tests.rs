//! Clap command-tree integrity and global-flag non-collision tests.

use super::args::CpgExportFormatArg;
use super::{Cli, Commands, CpgCommands, OutputFormat};
use clap::{CommandFactory, Parser};
use std::path::PathBuf;

fn run_on_large_stack<F>(f: F)
where
    F: FnOnce() + Send + 'static,
{
    let result = std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(f)
        .expect("spawn thread")
        .join();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[test]
fn clap_command_tree_passes_debug_assert() {
    run_on_large_stack(|| {
        Cli::command().debug_assert();
    });
}

#[test]
fn cpg_export_parses_without_global_flag_collision() {
    run_on_large_stack(|| {
        // 1. Default mode (no global -f / -o, default export format = graphson).
        let cli =
            Cli::try_parse_from(["rgctl", "cpg", "export", "--export-output", "/tmp/cpg.json"])
                .expect("default cpg export should parse");
        assert_eq!(cli.format, None);
        assert_eq!(cli.output, None);
        match cli.command {
            Commands::Cpg {
                action:
                    CpgCommands::Export {
                        export_format,
                        export_output,
                        ..
                    },
            } => {
                assert_eq!(export_format, CpgExportFormatArg::Graphson);
                assert_eq!(export_output, "/tmp/cpg.json");
            }
            _ => panic!("expected CpgCommands::Export"),
        }

        // 2. Global -f json before subcommand + explicit --export-format graphml.
        let cli = Cli::try_parse_from([
            "rgctl",
            "-f",
            "json",
            "cpg",
            "export",
            "--export-format",
            "graphml",
            "--export-output",
            "/tmp/cpg.graphml",
        ])
        .expect("-f json cpg export graphml should parse");
        assert_eq!(cli.format, Some(OutputFormat::Json));
        assert_eq!(cli.output, None);
        match cli.command {
            Commands::Cpg {
                action:
                    CpgCommands::Export {
                        export_format,
                        export_output,
                        ..
                    },
            } => {
                assert_eq!(export_format, CpgExportFormatArg::Graphml);
                assert_eq!(export_output, "/tmp/cpg.graphml");
            }
            _ => panic!("expected CpgCommands::Export"),
        }

        // 3. Global -f json and -o <meta> alongside --export-format json alias and --export-output.
        let cli = Cli::try_parse_from([
            "rgctl",
            "cpg",
            "export",
            "--export-format",
            "json",
            "--export-output",
            "/tmp/cpg.json",
            "-f",
            "json",
            "-o",
            "/tmp/status.json",
        ])
        .expect("cpg export with global -f and -o should parse");
        assert_eq!(cli.format, Some(OutputFormat::Json));
        assert_eq!(cli.output, Some(PathBuf::from("/tmp/status.json")));
        match cli.command {
            Commands::Cpg {
                action:
                    CpgCommands::Export {
                        export_format,
                        export_output,
                        ..
                    },
            } => {
                assert_eq!(export_format, CpgExportFormatArg::Graphson);
                assert_eq!(export_output, "/tmp/cpg.json");
            }
            _ => panic!("expected CpgCommands::Export"),
        }
    });
}
