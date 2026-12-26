use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::PathBuf;

use clap::{ArgAction, CommandFactory, Parser};

use crate::output::parse_table_style;

#[derive(Debug, Parser)]
#[command(
    name = "saku",
    version,
    about = "A libzypp-based package manager (a zypper replacement)",
    propagate_version = true,
    arg_required_else_help = true
)]
pub struct Cli {
    /// Operate on a different root directory (chroot-style)
    #[arg(
        short = 'R',
        long,
        global = true,
        value_name = "DIR",
        alias = "installroot"
    )]
    pub root: Option<PathBuf>,

    /// Use an alternative configuration file instead of the default zypp.conf
    #[arg(short = 'c', long = "config", value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// User-defined transaction id (accepted for zypper compatibility)
    #[arg(long = "userdata", global = true, value_name = "STRING")]
    pub userdata: Option<String>,

    /// Do not treat patches with the reboot-needed flag as interactive
    #[arg(long = "non-interactive-include-reboot-patches", global = true)]
    pub non_interactive_include_reboot_patches: bool,

    /// Use an alternative repository definition directory
    #[arg(short = 'D', long = "reposd-dir", value_name = "DIR")]
    pub reposd_dir: Option<PathBuf>,

    /// Use an alternative cache directory
    #[arg(short = 'C', long = "cache-dir", value_name = "DIR")]
    pub cache_dir: Option<PathBuf>,

    /// Use an alternative raw metadata cache directory
    #[arg(long = "raw-cache-dir", global = true, value_name = "DIR")]
    pub raw_cache_dir: Option<PathBuf>,

    /// Use an alternative solv cache directory
    #[arg(long = "solv-cache-dir", global = true, value_name = "DIR")]
    pub solv_cache_dir: Option<PathBuf>,

    /// Use an alternative package cache directory
    #[arg(long = "pkg-cache-dir", global = true, value_name = "DIR")]
    pub pkg_cache_dir: Option<PathBuf>,

    /// Use an alternative services definition directory
    #[arg(long = "servicesd-dir", global = true, value_name = "DIR")]
    pub servicesd_dir: Option<PathBuf>,

    /// Do not ask anything; use default answers automatically
    #[arg(short = 'n', long = "non-interactive")]
    pub non_interactive: bool,

    /// Suppress normal output, print only error messages
    #[arg(short = 'q', long, global = true)]
    pub quiet: bool,

    /// Do not perform GPG signature checks
    #[arg(long = "no-gpg-checks", global = true)]
    pub no_gpg_checks: bool,

    /// Force colored output
    #[arg(long, global = true, conflicts_with = "no_color")]
    pub color: bool,

    /// Disable colored output
    #[arg(long = "no-color", global = true)]
    pub no_color: bool,

    /// Do not abbreviate text in tables
    #[arg(short = 'A', long = "no-abbrev", global = true)]
    pub no_abbrev: bool,

    /// Terse output for machine consumption (also -t where the command has no -t option)
    #[arg(long, global = true)]
    pub terse: bool,

    /// Ignore unknown packages (also -i where the command has no -i option)
    #[arg(long = "ignore-unknown", global = true)]
    pub ignore_unknown: bool,

    /// Emit machine-readable JSON
    #[arg(long, global = true, conflicts_with = "xmlout")]
    pub json: bool,

    /// Emit zypper-compatible XML
    #[arg(short = 'x', long = "xmlout", global = true, conflicts_with_all = ["json", "terse"])]
    pub xmlout: bool,

    /// Increase log verbosity (repeatable)
    #[arg(short, long, global = true, action = ArgAction::Count)]
    pub verbose: u8,

    /// Show every package in the transaction plan (do not truncate lists)
    #[arg(long, global = true)]
    pub details: bool,

    /// Automatically trust and import new repository signing keys
    #[arg(long = "gpg-auto-import-keys", global = true)]
    pub gpg_auto_import_keys: bool,

    /// Work only with the specified repository (repeatable)
    #[arg(
        short = 'r',
        long = "repo",
        global = true,
        value_name = "ALIAS|NAME|#|URI"
    )]
    pub repo: Vec<String>,

    /// Set the value of $releasever in all .repo files for this command
    #[arg(long = "releasever", global = true, value_name = "VERSION")]
    pub releasever: Option<String>,

    /// Use an additional temporary repository for this operation (repeatable; also -p)
    #[arg(long = "plus-repo", global = true, value_name = "URI")]
    pub plus_repo: Vec<String>,

    /// Additionally use disabled repositories providing a content keyword (repeatable)
    #[arg(long = "plus-content", global = true, value_name = "TAG")]
    pub plus_content: Vec<String>,

    /// Do not read metadata from repositories
    #[arg(long = "disable-repositories", global = true)]
    pub disable_repositories: bool,

    /// Ignore CD/DVD repositories
    #[arg(long = "no-cd", global = true)]
    pub no_cd: bool,

    /// Ignore remote repositories
    #[arg(long = "no-remote", global = true)]
    pub no_remote: bool,

    /// Do not read installed packages
    #[arg(long = "disable-system-resolvables", global = true)]
    pub disable_system_resolvables: bool,

    /// Do not refresh repositories automatically before install, update or dup
    #[arg(long = "no-refresh", global = true)]
    pub no_refresh: bool,

    /// Automatically accept third-party package license agreements
    #[arg(short = 'l', long = "auto-agree-with-licenses", global = true)]
    pub auto_agree_with_licenses: bool,

    /// Automatically accept product license agreements (not package licenses)
    #[arg(long = "auto-agree-with-product-licenses", global = true)]
    pub auto_agree_with_product_licenses: bool,

    /// Table line style 0-11 (also -s; 0 ASCII, 10 colons, 11 no lines)
    #[arg(
        long = "table-style",
        global = true,
        value_name = "0-11",
        value_parser = parse_table_style
    )]
    pub table_style: Option<crate::output::TableStyle>,

    /// List zypper prompt IDs and exit (with a command: emit IDs before prompts)
    #[arg(long = "promptids", global = true)]
    pub promptids: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Whether `name` is a built-in saku command (or built-in help aliases).
pub fn is_builtin_command(name: &str) -> bool {
    if matches!(name, "help" | "?" | "subcommand") {
        return true;
    }
    <Cli as CommandFactory>::command()
        .get_subcommands()
        .any(|command| {
            command.get_name() == name || command.get_all_aliases().any(|alias| alias == name)
        })
}

/// Where the command starts in `args` after leading global options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeadingCommand {
    pub index: usize,
    /// False when an unrecognized global option appeared before the command.
    pub known_globals: bool,
}

fn global_option_arity(command: &clap::Command) -> (HashMap<String, bool>, HashMap<char, bool>) {
    let mut long = HashMap::new();
    let mut short = HashMap::new();
    for arg in command.get_arguments() {
        let takes_value = arg.get_action().takes_values();
        if let Some(name) = arg.get_long() {
            long.insert(format!("--{name}"), takes_value);
        }
        if let Some(aliases) = arg.get_long_and_visible_aliases() {
            for alias in aliases {
                long.insert(format!("--{alias}"), takes_value);
            }
        }
        if let Some(name) = arg.get_short() {
            short.insert(name, takes_value);
        }
        if let Some(aliases) = arg.get_all_short_aliases() {
            for alias in aliases {
                short.insert(alias, takes_value);
            }
        }
    }
    // Clap generates these itself, so they are not in `get_arguments()`.
    long.entry("--help".into()).or_insert(false);
    long.entry("--version".into()).or_insert(false);
    short.entry('h').or_insert(false);
    short.entry('V').or_insert(false);
    (long, short)
}

/// Inspect a leading global option token and return `(takes_next_arg, is_known)`.
fn scan_global_option(
    text: &str,
    long: &HashMap<String, bool>,
    short: &HashMap<char, bool>,
) -> (bool, bool) {
    if let Some(long_arg) = text.strip_prefix("--") {
        let (name, has_value) = match long_arg.split_once('=') {
            Some((name, _)) => (format!("--{name}"), true),
            None => (text.to_string(), false),
        };
        return match long.get(&name) {
            Some(true) => (!has_value, true),
            Some(false) => (false, true),
            None => (false, false),
        };
    }
    let body = &text[1..];
    for (pos, ch) in body.char_indices() {
        match short.get(&ch) {
            Some(true) => return (body[pos + ch.len_utf8()..].is_empty(), true),
            Some(false) => {}
            None => return (false, false),
        }
    }
    (false, true)
}

/// Find the first positional command after the leading global options.
///
/// `args` should already have been passed through [`normalize_cli_args`].
pub fn leading_command(args: &[OsString]) -> Option<LeadingCommand> {
    let command = <Cli as CommandFactory>::command();
    let (long, short) = global_option_arity(&command);

    let mut known_globals = true;
    let mut skip_next = false;
    let mut end_options = false;
    let mut index = 1;
    while index < args.len() {
        let Some(text) = args[index].to_str() else {
            return Some(LeadingCommand {
                index,
                known_globals,
            });
        };
        if skip_next {
            skip_next = false;
            index += 1;
            continue;
        }
        if end_options || !text.starts_with('-') || text == "-" {
            return Some(LeadingCommand {
                index,
                known_globals,
            });
        }
        if text == "--" {
            end_options = true;
            index += 1;
            continue;
        }
        let (takes_next, known) = scan_global_option(text, &long, &short);
        if !known {
            known_globals = false;
        }
        if takes_next {
            skip_next = true;
        }
        index += 1;
    }
    None
}

/// Rewrite accepted zypper shorthands before clap parses them:
/// - global `-p` is translated to `--plus-repo`, except for subcommands that
///   define their own `-p` option
/// - global `-s` is translated to `--table-style`, except for subcommands that
///   define their own `-s` option (`info` and `ps`)
/// - global `-t` is translated to `--terse`, except for subcommands that
///   define their own `-t` option (package type, service type/remote, ...)
/// - global `-i` is translated to `--ignore-unknown`, except for subcommands
///   that define their own `-i` option (installed-only, ...)
/// - `search -x` is translated to `--match-exact` so the global `-x`/`--xmlout`
///   short can be defined without a clap conflict
/// - `modifyservice` (`ms`) `-r`/`-R`/`-l` are translated to
///   `--refresh`/`--no-refresh`/`--local` so they do not collide with global
///   short options
pub fn normalize_cli_args<I>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = OsString>,
{
    let command = <Cli as CommandFactory>::command();
    let (long_globals, short_globals) = global_option_arity(&command);
    let owners = |short: char| -> HashSet<String> {
        let mut commands = HashSet::new();
        for subcommand in command.get_subcommands() {
            let owns = subcommand
                .get_arguments()
                .any(|arg| arg.get_short() == Some(short));
            if owns {
                commands.insert(subcommand.get_name().to_string());
                for alias in subcommand.get_all_aliases() {
                    commands.insert(alias.to_string());
                }
            }
        }
        commands
    };
    let local_p_commands = owners('p');
    let local_s_commands = owners('s');
    let local_t_commands = owners('t');
    let local_i_commands = owners('i');

    let mut normalized = Vec::new();
    let mut command_seen = false;
    let mut local_p = false;
    let mut local_s = false;
    let mut local_t = false;
    let mut local_i = false;
    let mut in_search = false;
    let mut in_modifyservice = false;
    let mut skip_value = false;
    let mut end_options = false;

    for (index, arg) in args.into_iter().enumerate() {
        if index == 0 {
            normalized.push(arg);
            continue;
        }
        if skip_value {
            skip_value = false;
            normalized.push(arg);
            continue;
        }
        let Some(text) = arg.to_str() else {
            normalized.push(arg);
            continue;
        };
        if end_options {
            normalized.push(arg);
            continue;
        }
        if text == "--" {
            end_options = true;
            normalized.push(arg);
            continue;
        }

        if !command_seen {
            if text == "-p" {
                normalized.push("--plus-repo".into());
                skip_value = true;
                continue;
            }
            if text == "-s" {
                normalized.push("--table-style".into());
                skip_value = true;
                continue;
            }
            if text == "-t" {
                normalized.push("--terse".into());
                continue;
            }
            if text == "-i" {
                normalized.push("--ignore-unknown".into());
                continue;
            }
            if let Some(rest) = text.strip_prefix("-p")
                && !text.starts_with("--")
                && !rest.is_empty()
            {
                let value = rest.strip_prefix('=').unwrap_or(rest);
                normalized.push(format!("--plus-repo={value}").into());
                continue;
            }
            if let Some(rest) = text.strip_prefix("-s")
                && !text.starts_with("--")
                && !rest.starts_with('-')
                && !rest.is_empty()
            {
                let value = rest.strip_prefix('=').unwrap_or(rest);
                normalized.push(format!("--table-style={value}").into());
                continue;
            }
            if text.starts_with('-') {
                let (takes_next, _) = scan_global_option(text, &long_globals, &short_globals);
                if takes_next {
                    skip_value = true;
                }
                normalized.push(arg);
                continue;
            }
            local_p = local_p_commands.contains(text);
            local_s = local_s_commands.contains(text);
            local_t = local_t_commands.contains(text);
            local_i = local_i_commands.contains(text);
            in_search = matches!(text, "search" | "se");
            in_modifyservice = matches!(text, "modifyservice" | "ms");
            command_seen = true;
            normalized.push(arg);
            continue;
        }

        if !local_p {
            if text == "-p" {
                normalized.push("--plus-repo".into());
                skip_value = true;
                continue;
            }
            if let Some(rest) = text.strip_prefix("-p")
                && !text.starts_with("--")
                && !rest.is_empty()
            {
                let value = rest.strip_prefix('=').unwrap_or(rest);
                normalized.push(format!("--plus-repo={value}").into());
                continue;
            }
        }
        if !local_s {
            if text == "-s" {
                normalized.push("--table-style".into());
                skip_value = true;
                continue;
            }
            if let Some(rest) = text.strip_prefix("-s")
                && !text.starts_with("--")
                && !rest.starts_with('-')
                && !rest.is_empty()
            {
                let value = rest.strip_prefix('=').unwrap_or(rest);
                normalized.push(format!("--table-style={value}").into());
                continue;
            }
        }
        if !local_t && text == "-t" {
            normalized.push("--terse".into());
            continue;
        }
        if !local_i && text == "-i" {
            normalized.push("--ignore-unknown".into());
            continue;
        }
        if in_search && text == "-x" {
            normalized.push("--match-exact".into());
            continue;
        }
        if in_modifyservice {
            match text {
                "-r" => {
                    normalized.push("--refresh".into());
                    continue;
                }
                "-R" => {
                    normalized.push("--no-refresh".into());
                    continue;
                }
                "-l" => {
                    normalized.push("--local".into());
                    continue;
                }
                _ => {}
            }
        }
        normalized.push(arg);
    }

    normalized
}

mod command;
pub use self::command::Command;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifyservice_accepts_legacy_short_flags() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let args = normalize_cli_args(
                    ["saku", "modifyservice", "-r", "-l", "svc1"]
                        .into_iter()
                        .map(OsString::from),
                );
                assert_eq!(
                    args,
                    ["saku", "modifyservice", "--refresh", "--local", "svc1"]
                );

                let args = normalize_cli_args(
                    ["saku", "ms", "-R", "svc1"].into_iter().map(OsString::from),
                );
                assert_eq!(args, ["saku", "ms", "--no-refresh", "svc1"]);
            })
            .expect("spawn test thread")
            .join()
            .expect("test thread panicked");
    }
}
