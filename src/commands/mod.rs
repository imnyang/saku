mod locale;
mod lock;
mod query;
mod repo;
mod service;
mod source_download;
mod system;
mod transaction;

use std::process::ExitCode;

use crate::backend::Backend;
use crate::cli::Command;
use crate::error::Result;
use crate::output::Printer;

pub use repo::resolve_repo_specs;

/// Shared dispatch context: the backend, output printer, and global CLI flags.
pub(super) struct Ctx<'a> {
    backend: &'a dyn Backend,
    out: &'a mut Printer,
    no_refresh: bool,
    non_interactive: bool,
    auto_agree_with_licenses: bool,
    auto_agree_with_product_licenses: bool,
}

/// Exit code used by zypper when `needs-rebooting` suggests a reboot.
pub const EXIT_REBOOT_NEEDED: u8 = 102;

pub fn dispatch(
    backend: &dyn Backend,
    command: Command,
    out: &mut Printer,
    no_refresh: bool,
    non_interactive: bool,
    auto_agree_with_licenses: bool,
    auto_agree_with_product_licenses: bool,
) -> Result<ExitCode> {
    if backend.name() == "mock"
        && !matches!(
            &command,
            Command::Repos { .. }
                | Command::Search { .. }
                | Command::Info { .. }
                | Command::WhatProvides { .. }
                | Command::Packages { .. }
                | Command::ListPatches { .. }
                | Command::Locks
                | Command::Licenses
                | Command::Locales { .. }
                | Command::Services { .. }
                | Command::SourceDownload { .. }
                | Command::Ps { .. }
                | Command::NeedsRebooting
        )
    {
        out.note(
            "warning: mock backend (limited catalog, no real system changes); \
             rebuild with --features zypp for real packages",
        );
    }

    let mut ctx = Ctx {
        backend,
        out,
        no_refresh,
        non_interactive,
        auto_agree_with_licenses,
        auto_agree_with_product_licenses,
    };

    let exit_code = match command {
        Command::Repos { .. } => repo::dispatch(&mut ctx, command)?,
        Command::Addrepo { .. } => repo::dispatch(&mut ctx, command)?,
        Command::Modifyrepo { .. } => repo::dispatch(&mut ctx, command)?,
        Command::Rmrepo { .. } => repo::dispatch(&mut ctx, command)?,
        Command::RenameRepo { .. } => repo::dispatch(&mut ctx, command)?,
        Command::Refresh { .. } => repo::dispatch(&mut ctx, command)?,
        Command::Clean { .. } => repo::dispatch(&mut ctx, command)?,
        Command::Search { .. } => query::dispatch(&mut ctx, command)?,
        Command::Info { .. } => query::dispatch(&mut ctx, command)?,
        Command::PatchInfo { .. } => query::dispatch(&mut ctx, command)?,
        Command::PatternInfo { .. } => query::dispatch(&mut ctx, command)?,
        Command::ProductInfo { .. } => query::dispatch(&mut ctx, command)?,
        Command::WhatProvides { .. } => query::dispatch(&mut ctx, command)?,
        Command::Packages { .. } => query::dispatch(&mut ctx, command)?,
        Command::ListUpdates { .. } => query::dispatch(&mut ctx, command)?,
        Command::Patterns { .. } => query::dispatch(&mut ctx, command)?,
        Command::Products { .. } => query::dispatch(&mut ctx, command)?,
        Command::Patches { .. } => query::dispatch(&mut ctx, command)?,
        Command::PatchCheck { .. } => query::dispatch(&mut ctx, command)?,
        Command::ListPatches { .. } => query::dispatch(&mut ctx, command)?,
        Command::Install { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::Remove { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::Reinstall { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::Update { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::Patch { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::Dup { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::Verify { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::SourceInstall { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::InstallNewRecommends { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::RemovePtf { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::PurgeKernels { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::Download { .. } => transaction::dispatch(&mut ctx, command)?,
        Command::SourceDownload { .. } => source_download::dispatch(&mut ctx, command)?,
        Command::Locales { .. } => locale::dispatch(&mut ctx, command)?,
        Command::AddLocale { .. } => locale::dispatch(&mut ctx, command)?,
        Command::RemoveLocale { .. } => locale::dispatch(&mut ctx, command)?,
        Command::Locks => lock::dispatch(&mut ctx, command)?,
        Command::Addlock { .. } => lock::dispatch(&mut ctx, command)?,
        Command::Removelock { .. } => lock::dispatch(&mut ctx, command)?,
        Command::CleanLocks { .. } => lock::dispatch(&mut ctx, command)?,
        Command::Services { .. } => service::dispatch(&mut ctx, command)?,
        Command::AddService { .. } => service::dispatch(&mut ctx, command)?,
        Command::ModifyService { .. } => service::dispatch(&mut ctx, command)?,
        Command::RemoveService { .. } => service::dispatch(&mut ctx, command)?,
        Command::RefreshServices { .. } => service::dispatch(&mut ctx, command)?,
        Command::Ps { .. } => system::dispatch(&mut ctx, command)?,
        Command::NeedsRebooting => system::dispatch(&mut ctx, command)?,
        Command::VersionCmp { .. } => system::dispatch(&mut ctx, command)?,
        Command::TargetOs => system::dispatch(&mut ctx, command)?,
        Command::SystemArchitecture => system::dispatch(&mut ctx, command)?,
        Command::Licenses => system::dispatch(&mut ctx, command)?,
        Command::Shell
        | Command::SelfUpdate { .. }
        | Command::Completions { .. }
        | Command::Man
        | Command::Subcommand => unreachable!("handled before backend creation"),
    };

    Ok(exit_code)
}
