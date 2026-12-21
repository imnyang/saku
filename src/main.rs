use std::process::ExitCode;

use clap::Parser;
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

    let args = saku::cli::normalize_cli_args(args);
    let cli = Cli::parse_from(args);

    match saku::run_with_exit_code(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("saku: {err}");
            ExitCode::FAILURE
        }
    }
}
