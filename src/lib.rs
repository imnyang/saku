pub mod backend;
pub mod cli;
pub mod commands;
pub mod config;
pub mod download;
pub mod error;
pub mod metalink;
pub mod output;
#[allow(dead_code)]
mod repo_file;
pub mod self_update;
pub mod version;

use std::process::ExitCode;

use clap::CommandFactory;
use cli::{Cli, Command};
use config::Config;
use error::Result;
use output::Printer;

/// Entry point shared by the binary and integration tests.
pub fn run(cli: Cli) -> Result<()> {
    run_with_exit_code(cli).map(|_| ())
}

/// Like [`run`], but returns the process exit code (e.g. 102 for
/// `needs-rebooting` when a reboot is suggested).
pub fn run_with_exit_code(cli: Cli) -> Result<ExitCode> {
    match &cli.command {
        Command::Completions { shell } => {
            clap_complete::generate(*shell, &mut Cli::command(), "saku", &mut std::io::stdout());
            return Ok(ExitCode::SUCCESS);
        }
        Command::Man => {
            clap_mangen::Man::new(Cli::command()).render(&mut std::io::stdout())?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::SelfUpdate { prefix, check } => {
            let printer = Printer::new(cli.json, cli.verbose, cli.details);
            if *check {
                let report = self_update::check()?;
                if printer.json_mode() {
                    printer.emit_json(&serde_json::json!({ "self_update": report }));
                } else if report.update_available {
                    printer.note(format!(
                        "Update available: saku {} -> {} (run 'sudo saku self-update')",
                        report.current_version, report.latest_version
                    ));
                } else {
                    printer.note(format!("saku {} is up to date.", report.current_version));
                }
            } else {
                let report = self_update::run(prefix.as_deref())?;
                if printer.json_mode() {
                    printer.emit_json(&serde_json::json!({ "self_update": report }));
                } else if report.updated {
                    printer.note(format!(
                        "Updated saku {} to {} ({})",
                        report.current_version, report.latest_version, report.path
                    ));
                } else {
                    printer.note(format!(
                        "saku {} is already up to date.",
                        report.current_version
                    ));
                }
            }
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }

    let config = Config::resolve(cli.root.clone(), cli.gpg_auto_import_keys);
    let backend = backend::create(&config)?;
    if !cli.repo.is_empty() {
        let repos = backend.repos()?;
        let aliases = commands::resolve_repo_specs(&repos, &cli.repo)?;
        backend.set_repo_filter(&aliases)?;
    }
    let mut printer = Printer::new(cli.json, cli.verbose, cli.details);

    if printer.verbose() > 0 {
        printer.note(format!("backend: {}", backend.name()));
    }

    commands::dispatch(
        backend.as_ref(),
        cli.command,
        &mut printer,
        cli.no_refresh,
        cli.non_interactive,
        cli.auto_agree_with_licenses,
        cli.auto_agree_with_product_licenses,
    )
}
