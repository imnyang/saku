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

use clap::CommandFactory;
use cli::{Cli, Command};
use config::Config;
use error::Result;
use output::Printer;

/// Entry point shared by the binary and integration tests.
pub fn run(cli: Cli) -> Result<()> {
    match &cli.command {
        Command::Completions { shell } => {
            clap_complete::generate(*shell, &mut Cli::command(), "saku", &mut std::io::stdout());
            return Ok(());
        }
        Command::Man => {
            clap_mangen::Man::new(Cli::command()).render(&mut std::io::stdout())?;
            return Ok(());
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

    commands::dispatch(backend.as_ref(), cli.command, &mut printer)
}
