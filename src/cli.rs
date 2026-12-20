use std::path::PathBuf;

use clap::{ArgAction, Parser, Subcommand};

use crate::backend::{DownloadMode, PackageKind};

#[derive(Debug, Parser)]
#[command(
    name = "saku",
    version,
    about = "A libzypp-based package manager (a zypper replacement)",
    propagate_version = true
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

    /// Do not ask anything; use default answers automatically
    #[arg(short = 'n', long = "non-interactive")]
    pub non_interactive: bool,

    /// Emit machine-readable JSON
    #[arg(long, global = true)]
    pub json: bool,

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

    /// Do not refresh repositories automatically before install, update or dup
    #[arg(long = "no-refresh", global = true)]
    pub no_refresh: bool,

    /// Automatically accept third-party package license agreements
    #[arg(short = 'l', long = "auto-agree-with-licenses", global = true)]
    pub auto_agree_with_licenses: bool,

    /// Automatically accept product license agreements (not package licenses)
    #[arg(long = "auto-agree-with-product-licenses", global = true)]
    pub auto_agree_with_product_licenses: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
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
        #[arg(short = 'c', long = "check", alias = "gpgcheck")]
        check: bool,

        /// Disable GPG signature checking
        #[arg(short = 'C', long = "no-check", alias = "no-gpgcheck")]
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

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,
    },

    /// Show detailed package information
    #[command(aliases = ["if", "show"])]
    Info {
        #[arg(required = true, num_args = 1.., value_name = "SPEC")]
        specs: Vec<String>,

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
        #[arg(short = 'i', long)]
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
        #[arg(long = "download-mode", value_enum, default_value_t = DownloadMode::Default)]
        download_mode: DownloadMode,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long)]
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
        #[arg(long = "download-mode", value_enum, default_value_t = DownloadMode::Default)]
        download_mode: DownloadMode,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long)]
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
        #[arg(short = 'y', long)]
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
        #[arg(long = "download-mode", value_enum, default_value_t = DownloadMode::Default)]
        download_mode: DownloadMode,

        /// Package type
        #[arg(short = 't', long = "type", value_enum, default_value_t = PackageKind::Package)]
        kind: PackageKind,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long)]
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
        #[arg(long = "download-mode", value_enum, default_value_t = DownloadMode::Default)]
        download_mode: DownloadMode,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long)]
        yes: bool,
    },

    /// List available patches
    #[command(alias = "lp")]
    ListPatches {
        /// List all patches, not only applicable ones
        #[arg(short = 'a', long)]
        all: bool,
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
        #[arg(long = "download-mode", value_enum, default_value_t = DownloadMode::Default)]
        download_mode: DownloadMode,

        /// Do not install recommended packages
        #[arg(long = "no-recommends")]
        no_recommends: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long)]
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
}
