use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;

use clap::{ArgAction, CommandFactory, Parser, Subcommand};

use crate::backend::{DownloadMode, PackageKind};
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

/// Find the first positional command after the leading global options.
///
/// `args` should already have been passed through [`normalize_cli_args`].
pub fn leading_command(args: &[OsString]) -> Option<LeadingCommand> {
    use std::collections::HashMap;

    let command = <Cli as CommandFactory>::command();
    let mut long: HashMap<String, bool> = HashMap::new();
    let mut short: HashMap<char, bool> = HashMap::new();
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
        if let Some(long_arg) = text.strip_prefix("--") {
            let (name, has_value) = match long_arg.split_once('=') {
                Some((name, _)) => (format!("--{name}"), true),
                None => (text.to_string(), false),
            };
            match long.get(&name) {
                Some(true) if !has_value => skip_next = true,
                Some(_) => {}
                None => known_globals = false,
            }
            index += 1;
            continue;
        }
        let body = &text[1..];
        let mut takes_next = false;
        for (pos, ch) in body.char_indices() {
            match short.get(&ch) {
                Some(true) => {
                    if body[pos + ch.len_utf8()..].is_empty() {
                        takes_next = true;
                    }
                    break;
                }
                Some(false) => {}
                None => {
                    known_globals = false;
                    break;
                }
            }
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
pub fn normalize_cli_args<I>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = OsString>,
{
    let command = <Cli as CommandFactory>::command();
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
                if takes_global_value(text) {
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
        normalized.push(arg);
    }

    normalized
}

fn takes_global_value(option: &str) -> bool {
    matches!(
        option,
        "-R" | "--root"
            | "--installroot"
            | "-c"
            | "--config"
            | "-D"
            | "--reposd-dir"
            | "-C"
            | "--cache-dir"
            | "--raw-cache-dir"
            | "--solv-cache-dir"
            | "--pkg-cache-dir"
            | "--servicesd-dir"
            | "--userdata"
            | "-r"
            | "--repo"
            | "--releasever"
            | "--plus-repo"
            | "--plus-content"
            | "--table-style"
    )
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// List configured repositories
    #[command(alias = "lr")]
    Repos {
        /// Export all defined repositories as a single local .repo file
        #[arg(short, long, value_name = "FILE")]
        export: Option<String>,
    },

    /// Add a repository
    #[command(alias = "ar")]
    Addrepo {
        /// Repository URL (or .repo file URL)
        #[arg(value_name = "URL")]
        url: String,

        /// Repository alias (derived from the URL when omitted)
        #[arg(value_name = "ALIAS")]
        alias: Option<String>,

        /// Human-readable repository name
        #[arg(long, value_name = "NAME")]
        name: Option<String>,

        /// Add the repository in disabled state
        #[arg(long)]
        disabled: bool,

        /// Disable GPG signature checking
        #[arg(long = "no-gpgcheck")]
        no_gpgcheck: bool,

        /// Repository priority (lower wins)
        #[arg(long, value_name = "N")]
        priority: Option<i32>,

        /// Enable automatic refresh of the repository
        #[arg(short = 'f', long = "refresh")]
        refresh: bool,

        /// Keep downloaded packages in the cache
        #[arg(short = 'k', long = "keeppackages", alias = "keep-packages")]
        keeppackages: bool,
    },

    /// Modify repository properties
    #[command(alias = "mr")]
    Modifyrepo {
        /// Repository aliases, names, numbers or URIs (repeatable)
        #[arg(
            required_unless_present = "all",
            num_args = 1..,
            value_name = "ALIAS|NAME|#|URI"
        )]
        repos: Vec<String>,

        /// Apply the changes to all repositories
        #[arg(short = 'a', long)]
        all: bool,

        /// Human-readable repository name
        #[arg(short = 'n', long, value_name = "NAME")]
        name: Option<String>,

        /// Enable the repository
        #[arg(short = 'e', long)]
        enable: bool,

        /// Disable the repository
        #[arg(short = 'd', long)]
        disable: bool,

        /// Enable GPG signature checking
        #[arg(short = 'c', short_alias = 'g', long = "check", alias = "gpgcheck")]
        check: bool,

        /// Disable GPG signature checking
        #[arg(
            short = 'C',
            short_alias = 'G',
            long = "no-check",
            alias = "no-gpgcheck"
        )]
        no_check: bool,

        /// Repository priority (lower wins)
        #[arg(short = 'p', long, value_name = "N")]
        priority: Option<i32>,

        /// Enable automatic refresh of the repository
        #[arg(short = 'f', long = "refresh")]
        refresh: bool,

        /// Disable automatic refresh of the repository (verbatim `-F`; the
        /// global `--no-refresh` flag is also honored for this command)
        #[arg(short = 'F', long = "no-autorefresh")]
        no_autorefresh: bool,

        /// Keep downloaded packages in the cache
        #[arg(short = 'k', long = "keep-packages", alias = "keeppackages")]
        keep_packages: bool,

        /// Do not keep downloaded packages in the cache
        #[arg(short = 'K', long = "no-keep-packages", alias = "no-keeppackages")]
        no_keep_packages: bool,
    },

    /// Remove a repository
    #[command(aliases = ["rr", "removerepo"])]
    Rmrepo {
        /// Repository alias
        alias: String,
    },

    /// Refresh repository metadata
    #[command(alias = "ref")]
    Refresh {
        /// Repository aliases (all repositories when omitted)
        repos: Vec<String>,

        /// Force metadata download even when repositories are up to date
        #[arg(short, long)]
        force: bool,
    },

    /// Search packages by name
    #[command(alias = "se")]
    Search {
        #[arg(required = true, num_args = 1.., value_name = "QUERY")]
        query: Vec<String>,

        /// Only show installed packages
        #[arg(short = 'i', long, conflicts_with = "not_installed_only")]
        installed_only: bool,

        /// Only show packages which are not installed
        #[arg(
            short = 'u',
            long = "not-installed-only",
            conflicts_with = "installed_only"
        )]
        not_installed_only: bool,

        /// Also search summaries and descriptions (like zypper -d)
        #[arg(short = 'd', long = "search-descriptions")]
        search_descriptions: bool,

        /// Search for an exact match of the query
        #[arg(long = "match-exact")]
        match_exact: bool,

        /// Search for a match to partial words (default; accepted for zypper compatibility)
        #[arg(long = "match-substrings", conflicts_with = "match_exact")]
        match_substrings: bool,

        /// Perform a case-sensitive search
        #[arg(short = 'C', long = "case-sensitive")]
        case_sensitive: bool,

        /// Search in package file lists
        #[arg(short = 'f', long = "file-list")]
        file_list: bool,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,
    },

    /// Show detailed package information
    #[command(aliases = ["if", "show"])]
    Info {
        #[arg(required = true, num_args = 1.., value_name = "SPEC")]
        specs: Vec<String>,

        /// Print information for packages partially matching the name
        #[arg(short = 's', long = "match-substrings")]
        match_substrings: bool,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,
    },

    /// Search for packages providing a capability
    #[command(alias = "wp")]
    WhatProvides {
        #[arg(required = true, num_args = 1.., value_name = "CAPABILITY")]
        capabilities: Vec<String>,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,
    },

    /// List packages
    #[command(alias = "pa")]
    Packages {
        /// Only show installed packages
        #[arg(short = 'i', long, alias = "installed-only")]
        installed: bool,

        /// Only show available (not installed) packages
        #[arg(short = 'u', long, alias = "not-installed-only")]
        available: bool,

        /// Only show installed packages with an update candidate
        #[arg(long)]
        updates: bool,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,
    },

    /// Install packages (resolve and commit)
    #[command(alias = "in")]
    Install {
        #[arg(required = true, num_args = 1.., value_name = "SPEC")]
        specs: Vec<String>,

        /// Select packages from the specified repository (repeatable)
        #[arg(long = "from", value_name = "ALIAS|NAME|#|URI")]
        from: Vec<String>,

        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Reinstall packages that are already installed
        #[arg(short, long)]
        force: bool,

        /// Download packages but do not install them
        #[arg(short = 'd', long = "download-only")]
        download_only: bool,

        /// Download mode: default, only, in-advance, in-heaps, as-needed
        #[arg(
            long = "download-mode",
            alias = "download",
            value_enum,
            default_value_t = DownloadMode::Default
        )]
        download_mode: DownloadMode,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Install also recommended packages (default; accepted for zypper compatibility)
        #[arg(long = "recommends", conflicts_with = "no_recommends")]
        recommends: bool,

        /// Allow replacing a newer package with an older one (not yet supported)
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages (not yet supported)
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages (not yet supported)
        #[arg(long = "allow-vendor-change")]
        allow_vendor_change: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Reinstall packages, even if they are already installed
    #[command(alias = "ri")]
    Reinstall {
        #[arg(required = true, num_args = 1.., value_name = "SPEC")]
        specs: Vec<String>,

        /// Select packages from the specified repository (repeatable)
        #[arg(long = "from", value_name = "ALIAS|NAME|#|URI")]
        from: Vec<String>,

        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Download packages but do not install them
        #[arg(short = 'd', long = "download-only")]
        download_only: bool,

        /// Download mode: default, only, in-advance, in-heaps, as-needed
        #[arg(
            long = "download-mode",
            alias = "download",
            value_enum,
            default_value_t = DownloadMode::Default
        )]
        download_mode: DownloadMode,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Install also recommended packages (default; accepted for zypper compatibility)
        #[arg(long = "recommends", conflicts_with = "no_recommends")]
        recommends: bool,

        /// Allow replacing a newer package with an older one (not yet supported)
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages (not yet supported)
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages (not yet supported)
        #[arg(long = "allow-vendor-change")]
        allow_vendor_change: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Remove packages
    #[command(alias = "rm")]
    Remove {
        #[arg(required = true, num_args = 1.., value_name = "SPEC")]
        specs: Vec<String>,

        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,

        /// Also remove dependencies that become unneeded
        #[arg(short = 'u', long = "clean-deps")]
        clean_deps: bool,

        /// Force the solver to remove dependent packages automatically
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Do not force the solver to remove dependent packages
        #[arg(long = "no-force-resolution")]
        no_force_resolution: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Update installed packages
    #[command(alias = "up")]
    Update {
        /// Packages to update (all installed packages when omitted)
        #[arg(value_name = "SPEC")]
        specs: Vec<String>,

        /// Restrict the update to the specified repository (repeatable)
        #[arg(long = "from", value_name = "ALIAS|NAME|#|URI")]
        from: Vec<String>,

        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Download packages but do not install them
        #[arg(short = 'd', long = "download-only")]
        download_only: bool,

        /// Download mode: default, only, in-advance, in-heaps, as-needed
        #[arg(
            long = "download-mode",
            alias = "download",
            value_enum,
            default_value_t = DownloadMode::Default
        )]
        download_mode: DownloadMode,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Force the operation (accepted for zypper compatibility)
        #[arg(short = 'f', long)]
        force: bool,

        /// Install also recommended packages (default; accepted for zypper compatibility)
        #[arg(long = "recommends", conflicts_with = "no_recommends")]
        recommends: bool,

        /// Allow replacing a newer package with an older one (not yet supported)
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages (not yet supported)
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages (not yet supported)
        #[arg(long = "allow-vendor-change")]
        allow_vendor_change: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Install needed patches
    #[command(alias = "p")]
    Patch {
        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Download packages but do not install them
        #[arg(short = 'd', long = "download-only")]
        download_only: bool,

        /// Download mode: default, only, in-advance, in-heaps, as-needed
        #[arg(
            long = "download-mode",
            alias = "download",
            value_enum,
            default_value_t = DownloadMode::Default
        )]
        download_mode: DownloadMode,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Force the operation (accepted for zypper compatibility)
        #[arg(short = 'f', long)]
        force: bool,

        /// Install also recommended packages (default; accepted for zypper compatibility)
        #[arg(long = "recommends", conflicts_with = "no_recommends")]
        recommends: bool,

        /// Allow replacing a newer package with an older one (not yet supported)
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages (not yet supported)
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages (not yet supported)
        #[arg(long = "allow-vendor-change")]
        allow_vendor_change: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// List available patches
    #[command(alias = "lp")]
    ListPatches {
        /// List all patches, not only applicable ones
        #[arg(short = 'a', long)]
        all: bool,

        /// Select patches with the specified category
        #[arg(short = 'g', long = "category", value_name = "CATEGORY")]
        category: Option<String>,

        /// Select patches referencing the specified Bugzilla issue (any when omitted)
        #[arg(
            short = 'b',
            long = "bugzilla",
            value_name = "ISSUE",
            num_args = 0..=1,
            default_missing_value = ""
        )]
        bugzilla: Option<String>,
    },

    /// List available updates
    #[command(alias = "lu")]
    ListUpdates {
        /// List all packages with newer versions, even if not installable
        #[arg(short = 'a', long)]
        all: bool,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,
    },

    /// List all available patches
    #[command(alias = "pch")]
    Patches {
        /// Repository aliases, names, numbers or URIs (all repositories when omitted)
        #[arg(value_name = "REPOSITORY")]
        repos: Vec<String>,

        /// Select patches with the specified category
        #[arg(short = 'g', long = "category", value_name = "CATEGORY")]
        category: Option<String>,

        /// Select patches referencing the specified Bugzilla issue (any when omitted)
        #[arg(
            short = 'b',
            long = "bugzilla",
            value_name = "ISSUE",
            num_args = 0..=1,
            default_missing_value = ""
        )]
        bugzilla: Option<String>,
    },

    /// Check for applicable patches
    #[command(name = "patch-check", alias = "pchk")]
    PatchCheck {
        /// Consider only patches affecting the package manager
        #[arg(long)]
        updatestack_only: bool,

        /// Treat optional patches as needed
        #[arg(long)]
        with_optional: bool,

        /// Exclude optional patches (default)
        #[arg(long)]
        without_optional: bool,
    },

    /// List all available patterns
    #[command(alias = "pt")]
    Patterns {
        /// Only show installed patterns
        #[arg(
            short = 'i',
            long = "installed-only",
            conflicts_with = "not_installed_only"
        )]
        installed_only: bool,

        /// Only show patterns that are not installed
        #[arg(
            short = 'u',
            long = "not-installed-only",
            conflicts_with = "installed_only"
        )]
        not_installed_only: bool,

        /// Repository aliases, names, numbers or URIs (all repositories when omitted)
        #[arg(value_name = "REPOSITORY")]
        repos: Vec<String>,
    },

    /// List all available products
    #[command(alias = "pd")]
    Products {
        /// Only show installed products
        #[arg(
            short = 'i',
            long = "installed-only",
            conflicts_with = "not_installed_only"
        )]
        installed_only: bool,

        /// Only show products that are not installed
        #[arg(
            short = 'u',
            long = "not-installed-only",
            conflicts_with = "installed_only"
        )]
        not_installed_only: bool,

        /// Repository aliases, names, numbers or URIs (all repositories when omitted)
        #[arg(value_name = "REPOSITORY")]
        repos: Vec<String>,
    },

    /// Show detailed information for patches
    #[command(name = "patch-info")]
    PatchInfo {
        #[arg(required = true, num_args = 1.., value_name = "PATCH")]
        specs: Vec<String>,
    },

    /// Show detailed information for patterns
    #[command(name = "pattern-info")]
    PatternInfo {
        #[arg(required = true, num_args = 1.., value_name = "PATTERN")]
        specs: Vec<String>,
    },

    /// Show detailed information for products
    #[command(name = "product-info")]
    ProductInfo {
        #[arg(required = true, num_args = 1.., value_name = "PRODUCT")]
        specs: Vec<String>,
    },

    /// Rename a repository
    #[command(name = "renamerepo", alias = "nr")]
    RenameRepo {
        /// Repository alias, name, number or URI
        #[arg(value_name = "ALIAS|#|URI")]
        repo: String,

        /// New repository alias
        #[arg(value_name = "NEW_ALIAS")]
        new_alias: String,
    },

    /// Distribution upgrade
    #[command(alias = "dist-upgrade")]
    Dup {
        /// Restrict the upgrade to the specified repository (repeatable)
        #[arg(long = "from", value_name = "ALIAS|NAME|#|URI")]
        from: Vec<String>,

        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Download packages but do not install them
        #[arg(short = 'd', long = "download-only")]
        download_only: bool,

        /// Download mode: default, only, in-advance, in-heaps, as-needed
        #[arg(
            long = "download-mode",
            alias = "download",
            value_enum,
            default_value_t = DownloadMode::Default
        )]
        download_mode: DownloadMode,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Force the operation (accepted for zypper compatibility)
        #[arg(short = 'f', long)]
        force: bool,

        /// Install also recommended packages (default; accepted for zypper compatibility)
        #[arg(long = "recommends", conflicts_with = "no_recommends")]
        recommends: bool,

        /// Allow replacing a newer package with an older one (not yet supported)
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages (not yet supported)
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages (not yet supported)
        #[arg(long = "allow-vendor-change")]
        allow_vendor_change: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// List running processes which might still use deleted files
    Ps {
        /// Short table; repeat to show only service processes (-ss) or service names (-sss)
        #[arg(short = 's', long = "short", action = ArgAction::Count)]
        short: u8,

        /// For each associated service print FORMAT with %s replaced by the service name
        #[arg(long, value_name = "FORMAT")]
        print: Option<String>,
    },

    /// Check whether a reboot is required after updates
    NeedsRebooting,

    /// Clean cached data (downloaded packages by default)
    #[command(alias = "cc")]
    Clean {
        /// Repository aliases (all repositories when omitted)
        repos: Vec<String>,

        /// Clean the metadata cache instead of packages
        #[arg(short = 'm', long)]
        metadata: bool,

        /// Clean the raw metadata cache
        #[arg(short = 'M', long = "raw-metadata")]
        raw_metadata: bool,

        /// Clean metadata and packages
        #[arg(short = 'a', long)]
        all: bool,
    },

    /// List package locks
    #[command(alias = "ll")]
    Locks,

    /// Add a package lock
    #[command(alias = "al")]
    Addlock {
        #[arg(value_name = "SPEC")]
        spec: String,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,
    },

    /// Remove a package lock
    #[command(alias = "rl")]
    Removelock {
        #[arg(value_name = "SPEC")]
        spec: String,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,
    },

    /// Compare two version strings
    #[command(name = "versioncmp", alias = "vcmp")]
    VersionCmp {
        /// Treat a missing release number as matching any release
        #[arg(short = 'm', long = "match")]
        match_release: bool,

        #[arg(value_name = "VERSION1")]
        version1: String,

        #[arg(value_name = "VERSION2")]
        version2: String,
    },

    /// Print the target operating system ID string
    #[command(name = "targetos", alias = "tos")]
    TargetOs,

    /// Print the detected system architecture
    #[command(name = "system-architecture")]
    SystemArchitecture,

    /// Download packages to a local directory
    Download {
        #[arg(required = true, num_args = 1.., value_name = "PACKAGE")]
        specs: Vec<String>,

        /// Select packages from the specified repository (repeatable)
        #[arg(long = "from", value_name = "ALIAS|NAME|#|URI")]
        from: Vec<String>,

        /// Destination directory (default: zypper's package cache; see
        /// --pkg-cache-dir, --cache-dir and --root)
        #[arg(
            short = 'd',
            long = "directory",
            alias = "download-dir",
            value_name = "DIR"
        )]
        directory: Option<PathBuf>,

        /// Download all packages and capabilities matching the arguments
        #[arg(long = "all-matches")]
        all_matches: bool,

        /// Solve and report what would be downloaded without writing files
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Report licenses of installed packages
    Licenses,

    /// List requested locales
    #[command(alias = "lloc")]
    Locales {
        /// Show corresponding packages
        #[arg(short = 'p', long)]
        packages: bool,

        /// List all available locales
        #[arg(short = 'a', long)]
        all: bool,

        /// Locale patterns
        #[arg(value_name = "LOCALE")]
        locales: Vec<String>,
    },

    /// Add locales to the requested locales
    #[command(name = "addlocale", alias = "aloc")]
    AddLocale {
        #[arg(required = true, num_args = 1.., value_name = "LOCALE")]
        locales: Vec<String>,

        /// Do not install corresponding packages
        #[arg(short = 'n', long = "no-packages")]
        no_packages: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Remove locales from the requested locales
    #[command(name = "removelocale", alias = "rloc")]
    RemoveLocale {
        #[arg(required = true, num_args = 1.., value_name = "LOCALE")]
        locales: Vec<String>,

        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Do not remove corresponding packages
        #[arg(short = 'n', long = "no-packages")]
        no_packages: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Remove useless package locks
    #[command(name = "cleanlocks", alias = "cl")]
    CleanLocks {
        /// Remove only duplicate locks
        #[arg(short = 'd', long = "only-duplicates")]
        only_duplicates: bool,

        /// Remove only locks that match nothing
        #[arg(short = 'e', long = "only-empty")]
        only_empty: bool,
    },

    /// Verify installed package dependencies and repair them if needed
    #[command(alias = "ve")]
    Verify {
        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Download packages but do not install them
        #[arg(short = 'd', long = "download-only")]
        download_only: bool,

        /// Download mode: default, only, in-advance, in-heaps, as-needed
        #[arg(
            long = "download-mode",
            alias = "download",
            value_enum,
            default_value_t = DownloadMode::Default
        )]
        download_mode: DownloadMode,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Install source packages and their build dependencies
    #[command(alias = "si")]
    SourceInstall {
        #[arg(required = true, num_args = 1.., value_name = "NAME")]
        specs: Vec<String>,

        /// Install only build dependencies
        #[arg(short = 'd', long = "build-deps-only")]
        build_deps_only: bool,

        /// Do not install build dependencies
        #[arg(
            short = 'D',
            long = "no-build-deps",
            conflicts_with = "build_deps_only"
        )]
        no_build_deps: bool,

        /// Solve and print the transaction without committing
        #[arg(long = "dry-run")]
        dry_run: bool,

        /// Download packages but do not install them
        #[arg(long = "download-only")]
        download_only: bool,

        /// Download mode: default, only, in-advance, in-heaps, as-needed
        #[arg(
            long = "download-mode",
            alias = "download",
            value_enum,
            default_value_t = DownloadMode::Default
        )]
        download_mode: DownloadMode,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Download source rpms for all installed packages to a local directory
    #[command(name = "source-download")]
    SourceDownload {
        /// Download all source rpms to this directory
        #[arg(
            short = 'd',
            long = "directory",
            alias = "download-dir",
            value_name = "DIR",
            default_value = "/var/cache/zypper/source-download"
        )]
        directory: PathBuf,

        /// Delete extraneous source rpms in the local directory (default)
        #[arg(long, conflicts_with = "no_delete")]
        delete: bool,

        /// Do not delete extraneous source rpms in the local directory
        #[arg(long = "no-delete")]
        no_delete: bool,

        /// Do not download or delete anything; show missing and extraneous source rpms
        #[arg(long = "status", alias = "dry-run")]
        status: bool,
    },

    /// Install newly added recommended packages
    #[command(name = "install-new-recommends", alias = "inr")]
    InstallNewRecommends {
        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Download packages but do not install them
        #[arg(short = 'd', long = "download-only")]
        download_only: bool,

        /// Download mode: default, only, in-advance, in-heaps, as-needed
        #[arg(
            long = "download-mode",
            alias = "download",
            value_enum,
            default_value_t = DownloadMode::Default
        )]
        download_mode: DownloadMode,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Remove PTFs, preferring to replace dependent packages
    #[command(name = "removeptf", alias = "rmptf")]
    RemovePtf {
        #[arg(required = true, num_args = 1.., value_name = "PTF|CAPABILITY")]
        specs: Vec<String>,

        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Download packages but do not install them
        #[arg(short = 'd', long = "download-only")]
        download_only: bool,

        /// Download mode: default, only, in-advance, in-heaps, as-needed
        #[arg(
            long = "download-mode",
            alias = "download",
            value_enum,
            default_value_t = DownloadMode::Default
        )]
        download_mode: DownloadMode,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Remove old kernels according to multiversion.kernels
    #[command(name = "purge-kernels")]
    PurgeKernels {
        /// Solve and print the transaction without committing
        #[arg(short = 'D', long)]
        dry_run: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },

    /// Enter the command shell
    #[command(alias = "sh")]
    Shell,

    /// List configured repository index services
    #[command(alias = "ls")]
    Services {
        /// Service aliases, names, numbers or URIs to show (all when omitted)
        #[arg(value_name = "SERVICE")]
        services: Vec<String>,

        /// Show base URI of repositories
        #[arg(short = 'u', long = "uri")]
        uri: bool,

        /// Show repository priority
        #[arg(short = 'p', long = "priority")]
        priority: bool,

        /// Show details such as URI and type
        #[arg(short = 'd', long = "show-details")]
        show_details: bool,

        /// Show repositories belonging to services
        #[arg(long = "with-repos")]
        with_repos: bool,

        /// Show enabled services only
        #[arg(short = 'E', long = "show-enabled-only")]
        enabled_only: bool,

        /// Sort by URI
        #[arg(short = 'U', long = "sort-by-uri")]
        sort_by_uri: bool,

        /// Sort by name
        #[arg(short = 'N', long = "sort-by-name")]
        sort_by_name: bool,

        /// Sort by URL
        #[arg(short = 'P', long = "sort-by-priority")]
        sort_by_priority: bool,
    },

    /// Add a repository index service
    #[command(name = "addservice", alias = "as")]
    AddService {
        /// Service URL
        #[arg(value_name = "URI")]
        url: String,

        /// Unique service alias
        #[arg(value_name = "ALIAS")]
        alias: String,

        /// Descriptive name
        #[arg(short = 'n', long = "name", value_name = "NAME")]
        name: Option<String>,

        /// Enable the service (default)
        #[arg(short = 'e', long)]
        enable: bool,

        /// Disable the service
        #[arg(short = 'd', long)]
        disable: bool,

        /// Enable automatic refresh
        #[arg(short = 'f', long = "refresh")]
        refresh: bool,

        /// Disable automatic refresh
        #[arg(short = 'F', long = "no-refresh")]
        no_refresh: bool,

        /// Service type (always auto-detected; value is accepted for zypper compatibility and ignored)
        #[arg(short = 't', long = "type", value_name = "TYPE")]
        service_type: Option<String>,
    },

    /// Modify a repository index service
    #[command(name = "modifyservice", alias = "ms")]
    ModifyService {
        /// Service aliases, names, numbers or URIs
        #[arg(value_name = "ALIAS|#|URI")]
        services: Vec<String>,

        /// Apply changes to all services
        #[arg(short = 'a', long)]
        all: bool,

        /// Descriptive name
        #[arg(short = 'n', long = "name", value_name = "NAME")]
        name: Option<String>,

        /// Enable the service
        #[arg(short = 'e', long)]
        enable: bool,

        /// Disable the service
        #[arg(short = 'd', long)]
        disable: bool,

        /// Enable automatic refresh
        #[arg(short = 'f', long = "refresh")]
        refresh: bool,

        /// Disable automatic refresh
        #[arg(short = 'F', long = "no-refresh", alias = "no-autorefresh")]
        no_refresh: bool,

        /// Apply changes to local services
        #[arg(long = "local")]
        local: bool,

        /// Apply changes to remote services
        #[arg(short = 't', long = "remote")]
        remote: bool,

        /// Apply changes to services of the given type
        #[arg(short = 'm', long = "medium-type", value_name = "TYPE")]
        medium_type: Option<String>,

        /// Add a repository alias to the list to enable on next refresh
        #[arg(short = 'i', long = "ar-to-enable", value_name = "ALIAS")]
        ar_to_enable: Vec<String>,

        /// Add a repository alias to the list to disable on next refresh
        #[arg(short = 'I', long = "ar-to-disable", value_name = "ALIAS")]
        ar_to_disable: Vec<String>,

        /// Remove a repository alias from the list to enable on next refresh
        #[arg(short = 'j', long = "rr-to-enable", value_name = "ALIAS")]
        rr_to_enable: Vec<String>,

        /// Remove a repository alias from the list to disable on next refresh
        #[arg(short = 'J', long = "rr-to-disable", value_name = "ALIAS")]
        rr_to_disable: Vec<String>,

        /// Clear the list of repositories to enable on next refresh
        #[arg(short = 'k', long = "cl-to-enable")]
        cl_to_enable: bool,

        /// Clear the list of repositories to disable on next refresh
        #[arg(short = 'K', long = "cl-to-disable")]
        cl_to_disable: bool,
    },

    /// Remove a repository index service
    #[command(name = "removeservice", alias = "rs")]
    RemoveService {
        /// Service alias, name, number or URI
        #[arg(value_name = "ALIAS|#|URI")]
        service: String,

        /// Ignore user authentication data in the URI
        #[arg(long = "loose-auth")]
        loose_auth: bool,

        /// Ignore query string in the URI
        #[arg(long = "loose-query")]
        loose_query: bool,
    },

    /// Refresh repository index services
    #[command(alias = "refs")]
    RefreshServices {
        /// Force a complete refresh
        #[arg(short = 'f', long)]
        force: bool,

        /// Refresh repositories provided by the services as well
        #[arg(long = "with-repos")]
        with_repos: bool,

        /// Restore enabled/disabled state of service repositories
        #[arg(long = "restore-status")]
        restore_status: bool,
    },

    /// Update saku itself from GitHub releases
    #[command(alias = "selfupdate")]
    SelfUpdate {
        /// Install prefix (default: derived from the running binary path)
        #[arg(long, value_name = "DIR")]
        prefix: Option<PathBuf>,

        /// Only check whether a newer release is available
        #[arg(long)]
        check: bool,
    },

    /// Generate shell completion script
    Completions {
        /// Shell to generate completions for
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },

    /// Generate a man page
    Man,

    /// List available subcommands
    Subcommand,
}
