use std::process::ExitCode;

use clap::{CommandFactory, Parser};
use saku::cli::Cli;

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
                saku::subcommand::Lookup::NotExecutable(path) => {
                    eprintln!("saku: subcommand '{}' is not executable", path.display());
                    return ExitCode::from(126);
                }
                saku::subcommand::Lookup::NotFound => {}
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
    let cli = Cli::parse_from(args);

    match saku::run_with_exit_code(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("saku: {err}");
            ExitCode::from(err.exit_code())
        }
    }
}

fn is_builtin_command(name: &str) -> bool {
    if matches!(name, "help" | "?" | "subcommand") {
        return true;
    }
    <Cli as CommandFactory>::command()
        .get_subcommands()
        .any(|command| {
            command.get_name() == name || command.get_all_aliases().any(|alias| alias == name)
        })
}
