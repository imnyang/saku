use std::process::ExitCode;

use clap::Parser;
use saku::cli::{Cli, is_builtin_command};

fn main() -> ExitCode {
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // zypper accepts `?` as an alias for `help`.
    if let Some(index) = args.iter().skip(1).position(|arg| arg == "?") {
        let index = index + 1;
        if index + 1 < args.len() {
            args[index] = "help".into();
        } else {
            args[index] = "--help".into();
        }
    }

    #[cfg(feature = "zypp")]
    {
        use saku::backend::zypp::{BUILD_CACHE_COMMAND, build_cache};

        let args: Vec<String> = args
            .iter()
            .skip(1)
            .take(4)
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        if let [command, root, alias] = args.as_slice()
            && command == BUILD_CACHE_COMMAND
        {
            return match build_cache(root, alias) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
    }

    // zypper-style external subcommands: `saku <name>` runs `saku-<name>`
    // from the subcommand directory or $PATH when `<name>` is not built in.
    if args.len() >= 2
        && let Some(first) = args[1].to_str()
    {
        if first == "help"
            && let Some(target) = args.get(2).and_then(|arg| arg.to_str())
            && !is_builtin_command(target)
        {
            match saku::subcommand::find(std::path::Path::new("/"), target) {
                saku::subcommand::Lookup::Executable(subcommand) => {
                    return saku::subcommand::show_manual(&subcommand);
                }
                saku::subcommand::Lookup::NotExecutable(_) | saku::subcommand::Lookup::NotFound => {
                }
            }
        } else if !first.starts_with('-') && first != "?" && !is_builtin_command(first) {
            match saku::subcommand::find(std::path::Path::new("/"), first) {
                saku::subcommand::Lookup::Executable(subcommand) => {
                    let remaining: Vec<_> = args.iter().skip(2).cloned().collect();
                    return saku::subcommand::execute(&subcommand, &remaining);
                }
                saku::subcommand::Lookup::NotExecutable(path) => {
                    eprintln!("saku: subcommand '{}' is not executable", path.display());
                    return ExitCode::from(126);
                }
                saku::subcommand::Lookup::NotFound => {}
            }
        }
    }

    let args = saku::cli::normalize_cli_args(args);
    // zypper rejects global options combined with external subcommands
    // rather than forwarding them or silently ignoring the command.
    if let Some(leading) = saku::cli::leading_command(&args)
        && leading.index > 1
        && leading.known_globals
        && let Some(name) = args[leading.index].to_str()
        && !name.starts_with('-')
        && !is_builtin_command(name)
        && let saku::subcommand::Lookup::Executable(subcommand) =
            saku::subcommand::find(std::path::Path::new("/"), name)
    {
        let leading_args = &args[1..leading.index];
        let has_flag = |long: &str, short: &str| {
            leading_args
                .iter()
                .any(|arg| matches!(arg.to_str(), Some(value) if value == long || value == short))
        };
        if has_flag("--help", "-h") {
            return saku::subcommand::show_manual(&subcommand);
        }
        if has_flag("--version", "-V") {
            // Let clap handle the global version action.
        } else {
            eprintln!(
                "saku: Subcommand {} does not support saku global options.",
                subcommand.file_name
            );
            eprintln!("Type 'saku help <COMMAND>' to get command-specific help.");
            return ExitCode::from(saku::subcommand::EXIT_INVALID_ARGS);
        }
    }
    let cli = Cli::parse_from(args);

    match saku::run_with_exit_code(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("saku: {err}");
            ExitCode::from(err.exit_code())
        }
    }
}
