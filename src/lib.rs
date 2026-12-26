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
pub mod subcommand;
pub mod version;
mod xmlout;

use std::ffi::OsString;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

use clap::{CommandFactory, Parser};
use cli::{Cli, Command, is_builtin_command};
use config::Config;
use error::{Error, Result};
use output::{OutputOptions, Printer};

fn output_options(cli: &Cli) -> OutputOptions {
    OutputOptions {
        quiet: cli.quiet,
        color: if cli.no_color {
            Some(false)
        } else if cli.color {
            Some(true)
        } else {
            None
        },
        terse: cli.terse,
        no_abbrev: cli.no_abbrev,
        xml: cli.xmlout,
        table_style: cli.table_style,
        prompt_ids: cli.promptids,
    }
}

/// Entry point shared by the binary and integration tests.
pub fn run(cli: Cli) -> Result<()> {
    run_with_exit_code(cli).map(|_| ())
}

/// Like [`run`], but returns the process exit code (e.g. 102 for
/// `needs-rebooting` when a reboot is suggested).
pub fn run_with_exit_code(cli: Cli) -> Result<ExitCode> {
    if cli.promptids && cli.command.is_none() {
        output::print_prompt_ids();
        return Ok(ExitCode::SUCCESS);
    }
    if cli.xmlout
        && matches!(
            cli.command.as_ref(),
            Some(Command::Shell | Command::Completions { .. } | Command::Man | Command::Subcommand)
        )
    {
        return Err(error::Error::Backend(
            "XML output is not supported for this command".into(),
        ));
    }
    if matches!(cli.command.as_ref(), Some(Command::Shell)) {
        return run_shell(&cli);
    }

    if let Some(command) = &cli.command {
        match command {
            Command::Completions { shell } => {
                clap_complete::generate(
                    *shell,
                    &mut Cli::command(),
                    "saku",
                    &mut std::io::stdout(),
                );
                return Ok(ExitCode::SUCCESS);
            }
            Command::Man => {
                clap_mangen::Man::new(Cli::command()).render(&mut std::io::stdout())?;
                return Ok(ExitCode::SUCCESS);
            }
            Command::Subcommand => {
                let root = cli
                    .root
                    .clone()
                    .unwrap_or_else(|| std::path::PathBuf::from("/"));
                let discovery = subcommand::discover(&root);
                if cli.json {
                    let entries: Vec<_> = discovery
                        .execdir
                        .iter()
                        .chain(discovery.path.iter())
                        .map(|command| {
                            serde_json::json!({
                                "name": command.name,
                                "path": command.path.display().to_string(),
                            })
                        })
                        .collect();
                    let printer =
                        Printer::with_options(true, cli.verbose, cli.details, output_options(&cli));
                    printer.emit_json(&serde_json::json!({ "subcommands": entries }));
                } else if cli.terse {
                    let names: Vec<&str> = discovery
                        .execdir
                        .iter()
                        .chain(discovery.path.iter())
                        .map(|command| command.name.as_str())
                        .collect();
                    if !cli.quiet && !names.is_empty() {
                        println!("{}", names.join(", "));
                    }
                } else if !cli.quiet {
                    print!("{}", subcommand::render_listing(&root, &discovery));
                }
                return Ok(ExitCode::SUCCESS);
            }
            _ => {}
        }
    }
    let Some(command) = cli.command.clone() else {
        return Err(error::Error::Backend(
            "a subcommand is required (try 'saku --help')".into(),
        ));
    };

    let mut printer =
        Printer::with_options(cli.json, cli.verbose, cli.details, output_options(&cli));
    let result = run_command(cli, command, &mut printer);
    if printer.xml_mode() {
        if let Err(err) = &result {
            printer.xml_error(&err.to_string());
        }
        printer.finish_xml();
    }
    result
}

/// Whether `path` exists as a writable directory, or can be created below a
/// writable ancestor (libzypp's/zypper's `userMayUseDir`).
fn user_may_use_dir(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    if path.as_os_str().is_empty() {
        return false;
    }
    match std::fs::metadata(path) {
        Ok(metadata) => {
            if !metadata.is_dir() {
                return false;
            }
            let Ok(cpath) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
                return false;
            };
            // SAFETY: `cpath` is a valid NUL-terminated path for this call.
            unsafe { libc::access(cpath.as_ptr(), libc::R_OK | libc::W_OK | libc::X_OK) == 0 }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            user_may_use_dir(parent)
        }
        Err(_) => false,
    }
}

/// Default destination for `download`: zypper's package cache, with the same
/// non-root fallback to `$XDG_CACHE_HOME/zypp/packages`.
fn download_default_dir(config: &Config) -> Result<std::path::PathBuf> {
    let root_default = config.root.join("var/cache/zypp/packages");
    let configured = config.package_cache_dir();
    if unsafe { libc::geteuid() } == 0 || user_may_use_dir(&configured) {
        return Ok(configured);
    }
    if configured == root_default {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|value| !value.is_empty())
                    .map(|home| std::path::PathBuf::from(home).join(".cache"))
            });
        if let Some(base) = base {
            let fallback = base.join("zypp/packages");
            if user_may_use_dir(&fallback) {
                return Ok(fallback);
            }
            return Err(Error::Privileges(format!(
                "Insufficient privileges to use download directory '{}'.",
                fallback.display()
            )));
        }
    }
    Err(Error::Privileges(format!(
        "Insufficient privileges to use download directory '{}'.",
        configured.display()
    )))
}

fn run_command(cli: Cli, command: Command, printer: &mut Printer) -> Result<ExitCode> {
    let mut config = Config::resolve(
        cli.root.clone(),
        cli.gpg_auto_import_keys,
        cli.no_gpg_checks,
    );
    if let Some(path) = &cli.config {
        config.zypp_conf = path.clone();
        config.auto_refresh_delay = config::load_refresh_delay(path);
    }
    if let Some(dir) = &cli.reposd_dir {
        config.repos_dir = dir.clone();
    }
    if let Some(dir) = &cli.cache_dir {
        config.cache_dir = dir.clone();
        config.cache_dir_explicit = true;
    }
    if let Some(dir) = &cli.raw_cache_dir {
        config.raw_cache_dir = Some(dir.clone());
    }
    if let Some(dir) = &cli.solv_cache_dir {
        config.solv_cache_dir = Some(dir.clone());
    }
    if let Some(dir) = &cli.pkg_cache_dir {
        config.pkg_cache_dir = Some(dir.clone());
    }
    if let Some(dir) = &cli.servicesd_dir {
        config.services_dir = dir.clone();
        config.services_dir_explicit = true;
    }
    config.releasever = cli.releasever.clone();
    if !ignores_plus_repo(&command) {
        config.plus_repos = cli.plus_repo.clone();
    }
    config.plus_content = cli.plus_content.clone();
    config.disable_repositories = cli.disable_repositories;
    config.no_cd = cli.no_cd;
    config.no_remote = cli.no_remote;
    config.disable_system_resolvables = cli.disable_system_resolvables;
    config.ignore_unknown = cli.ignore_unknown;
    // `download` defaults to libzypp's package cache like zypper; non-root
    // users fall back to $XDG_CACHE_HOME/zypp/packages when the system cache
    // is not writable. Pin the chosen path so the backend downloads there too.
    if matches!(
        &command,
        Command::Download {
            directory: None,
            ..
        }
    ) {
        config.pkg_cache_dir = Some(download_default_dir(&config)?);
    }
    let backend = backend::create(&config)?;
    if !cli.repo.is_empty() {
        let repos = backend.repos()?;
        let aliases = commands::resolve_repo_specs(&repos, &cli.repo)?;
        backend.set_repo_filter(&aliases)?;
    }

    if printer.verbose() > 0 {
        printer.note(format!("backend: {}", backend.name()));
    }

    commands::dispatch(
        backend.as_ref(),
        command,
        printer,
        cli.no_refresh,
        cli.non_interactive,
        cli.auto_agree_with_licenses,
        cli.auto_agree_with_product_licenses,
    )
}

fn run_shell(outer: &Cli) -> Result<ExitCode> {
    let interactive = io::stdin().is_terminal();
    let stdin = io::stdin();
    let mut last_code = ExitCode::SUCCESS;
    let mut lines = stdin.lock().lines();
    loop {
        if interactive {
            print!("saku> ");
            io::stdout().flush()?;
        }
        let Some(line) = lines.next() else {
            break;
        };
        let line = line?;
        let words = split_shell_line(&line);
        if words.is_empty() {
            continue;
        }
        if !is_builtin_command(&words[0])
            && matches!(
                subcommand::find(std::path::Path::new("/"), &words[0]),
                subcommand::Lookup::Executable(_)
            )
        {
            eprintln!("saku: shell does not support execution of subcommands.");
            last_code = ExitCode::from(subcommand::EXIT_INVALID_ARGS);
            continue;
        }
        match words[0].as_str() {
            "exit" | "quit" => break,
            "help" | "?" if words.len() == 1 => {
                let _ = Cli::command().print_help();
                println!();
                continue;
            }
            _ => {}
        }
        let words: Vec<String> = words
            .into_iter()
            .map(|word| {
                if word == "?" {
                    "help".to_string()
                } else {
                    word
                }
            })
            .collect();
        let mut argv = vec![OsString::from("saku")];
        argv.extend(words.into_iter().map(OsString::from));
        let argv = cli::normalize_cli_args(argv);
        let parsed = match Cli::try_parse_from(&argv) {
            Ok(parsed) => parsed,
            Err(err) => {
                let _ = err.print();
                last_code = ExitCode::FAILURE;
                continue;
            }
        };
        let mut command = parsed;
        merge_shell_options(&mut command, outer);
        if matches!(&command.command, Some(Command::Shell)) {
            eprintln!("saku: nested shell is not supported");
            last_code = ExitCode::FAILURE;
            continue;
        }
        match run_with_exit_code(command) {
            Ok(code) => last_code = code,
            Err(err) => {
                eprintln!("saku: {err}");
                last_code = ExitCode::from(err.exit_code());
            }
        }
    }
    Ok(last_code)
}

fn merge_shell_options(inner: &mut Cli, outer: &Cli) {
    if inner.root.is_none() {
        inner.root = outer.root.clone();
    }
    inner.non_interactive |= outer.non_interactive;
    inner.quiet |= outer.quiet;
    inner.no_gpg_checks |= outer.no_gpg_checks;
    if outer.no_color {
        inner.no_color = true;
        inner.color = false;
    } else if outer.color && !inner.no_color {
        inner.color = true;
    }
    inner.no_abbrev |= outer.no_abbrev;
    inner.terse |= outer.terse;
    inner.ignore_unknown |= outer.ignore_unknown;
    if inner.reposd_dir.is_none() {
        inner.reposd_dir.clone_from(&outer.reposd_dir);
    }
    if inner.servicesd_dir.is_none() {
        inner.servicesd_dir.clone_from(&outer.servicesd_dir);
    }
    if inner.cache_dir.is_none() {
        inner.cache_dir.clone_from(&outer.cache_dir);
    }
    if inner.raw_cache_dir.is_none() {
        inner.raw_cache_dir.clone_from(&outer.raw_cache_dir);
    }
    if inner.solv_cache_dir.is_none() {
        inner.solv_cache_dir.clone_from(&outer.solv_cache_dir);
    }
    if inner.pkg_cache_dir.is_none() {
        inner.pkg_cache_dir.clone_from(&outer.pkg_cache_dir);
    }
    inner.disable_repositories |= outer.disable_repositories;
    inner.no_cd |= outer.no_cd;
    inner.no_remote |= outer.no_remote;
    inner.disable_system_resolvables |= outer.disable_system_resolvables;
    inner.json |= outer.json;
    inner.xmlout |= outer.xmlout;
    if outer.xmlout {
        inner.json = false;
        inner.terse = false;
    } else if outer.json {
        inner.xmlout = false;
    }
    if inner.xmlout {
        inner.json = false;
        inner.terse = false;
    }
    inner.verbose = inner.verbose.max(outer.verbose);
    inner.details |= outer.details;
    inner.gpg_auto_import_keys |= outer.gpg_auto_import_keys;
    if inner.repo.is_empty() {
        inner.repo.clone_from(&outer.repo);
    }
    if inner.releasever.is_none() {
        inner.releasever.clone_from(&outer.releasever);
    }
    if inner.plus_repo.is_empty() {
        inner.plus_repo.clone_from(&outer.plus_repo);
    }
    if inner.plus_content.is_empty() {
        inner.plus_content.clone_from(&outer.plus_content);
    }
    inner.no_refresh |= outer.no_refresh;
    inner.auto_agree_with_licenses |= outer.auto_agree_with_licenses;
    inner.auto_agree_with_product_licenses |= outer.auto_agree_with_product_licenses;
    if inner.table_style.is_none() {
        inner.table_style = outer.table_style;
    }
    inner.promptids |= outer.promptids;
}

fn split_shell_line(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '#' if current.is_empty() => break,
            ch if ch.is_whitespace() => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn ignores_plus_repo(command: &Command) -> bool {
    matches!(
        command,
        Command::Refresh { .. }
            | Command::Clean { .. }
            | Command::Addrepo { .. }
            | Command::Rmrepo { .. }
            | Command::Modifyrepo { .. }
            | Command::RenameRepo { .. }
            | Command::Services { .. }
            | Command::AddService { .. }
            | Command::RemoveService { .. }
            | Command::ModifyService { .. }
            | Command::RefreshServices { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn plus_repo_ignored_for_repo_management_commands() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let refresh = cli::Cli::parse_from(cli::normalize_cli_args(
                    ["saku", "--plus-repo", "https://example.test", "refresh"]
                        .into_iter()
                        .map(OsString::from),
                ));
                assert!(ignores_plus_repo(refresh.command.as_ref().unwrap()));

                let clean = cli::Cli::parse_from(cli::normalize_cli_args(
                    ["saku", "--plus-repo", "https://example.test", "clean"]
                        .into_iter()
                        .map(OsString::from),
                ));
                assert!(ignores_plus_repo(clean.command.as_ref().unwrap()));

                let repos = cli::Cli::parse_from(cli::normalize_cli_args(
                    ["saku", "--plus-repo", "https://example.test", "repos"]
                        .into_iter()
                        .map(OsString::from),
                ));
                assert!(!ignores_plus_repo(repos.command.as_ref().unwrap()));
            })
            .expect("spawn test thread")
            .join()
            .expect("test thread panicked");
    }
}
