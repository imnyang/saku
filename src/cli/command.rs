use std::path::PathBuf;

use clap::{ArgAction, Subcommand};

use crate::backend::{DownloadMode, PackageKind};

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

        /// Interactively pick packages to inspect or install
        #[arg(short = 'I', long = "interactive")]
        interactive: bool,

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
        /// Packages, capabilities, local .rpm files, or http(s)/file:// .rpm URLs
        /// (prefix specs with +/~ to install or -/! to remove)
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

        /// Allow replacing a newer package with an older one
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages
        #[arg(long = "allow-vendor-change")]
        allow_vendor_change: bool,

        /// Accept unsigned rpm packages given on the command line (compatibility flag)
        #[arg(long = "allow-unsigned-rpm")]
        allow_unsigned_rpm: bool,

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

        /// Allow replacing a newer package with an older one
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages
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

        /// Allow replacing a newer package with an older one
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages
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

        /// Allow replacing a newer package with an older one
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages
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
        #[arg(long, conflicts_with = "without_optional")]
        with_optional: bool,

        /// Exclude optional patches (default)
        #[arg(long, conflicts_with = "with_optional")]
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

        /// Allow replacing a newer package with an older one
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages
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
        /// Source package names, globs, or local/URL .src.rpm files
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
        /// Installed PTFs/capabilities to remove, or +/~ specs to install
        #[arg(required = true, num_args = 1.., value_name = "PTF|CAPABILITY")]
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

        /// Allow replacing a newer package with an older one
        #[arg(long = "oldpackage")]
        oldpackage: bool,

        /// Force the solver to find a resolution instead of asking
        #[arg(long = "force-resolution")]
        force_resolution: bool,

        /// Allow installing packages that replace files from other packages
        #[arg(long = "replacefiles")]
        replace_files: bool,

        /// Allow changing the vendor of installed packages
        #[arg(long = "allow-vendor-change")]
        allow_vendor_change: bool,

        /// Accept unsigned rpm packages given on the command line (compatibility flag)
        #[arg(long = "allow-unsigned-rpm")]
        allow_unsigned_rpm: bool,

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

    /// Show transaction history from /var/log/zypp/history
    History {
        /// Maximum number of entries to show (0 for all)
        #[arg(short = 'n', long = "limit", default_value_t = 25)]
        limit: usize,

        /// Filter by action (e.g. install, remove, radd)
        #[arg(short = 'a', long = "action", value_name = "ACTION")]
        action: Option<String>,

        /// Filter by package name substring
        #[arg(short = 'p', long = "package", value_name = "PACKAGE")]
        package: Option<String>,

        /// Show oldest entries first
        #[arg(long = "reverse")]
        reverse: bool,
    },

    /// Generate shell completion script
    Completions {
        /// Shell to generate completions for
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },

    /// Internal dynamic shell completion helper
    #[command(name = "__complete", hide = true)]
    Complete {
        /// Completion category (repos, installed, packages)
        kind: String,

        /// Prefix to complete
        #[arg(default_value = "")]
        prefix: String,
    },

    /// Generate a man page
    Man,

    /// List available subcommands
    Subcommand,
}
