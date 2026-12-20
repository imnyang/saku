use std::process::ExitCode;

use clap::Parser;
use saku::cli::Cli;

fn main() -> ExitCode {
    #[cfg(feature = "zypp")]
    {
        use saku::backend::zypp::{BUILD_CACHE_COMMAND, build_cache};

        let args: Vec<String> = std::env::args().skip(1).take(4).collect();
        if let [command, root, alias] = args.as_slice()
            && command == BUILD_CACHE_COMMAND
        {
            return match build_cache(root, alias) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
    }

    let cli = Cli::parse();

    match saku::run_with_exit_code(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("saku: {err}");
            ExitCode::FAILURE
        }
    }
}
