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
use crate::error::{Error, Result};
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

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

fn command_requires_root(command: &Command) -> bool {
    matches!(
        command,
        Command::Addrepo { .. }
            | Command::Modifyrepo { .. }
            | Command::Rmrepo { .. }
            | Command::RenameRepo { .. }
            | Command::Refresh { .. }
            | Command::Clean { .. }
            | Command::Install { .. }
            | Command::Remove { .. }
            | Command::Reinstall { .. }
            | Command::Update { .. }
            | Command::Patch { .. }
            | Command::Dup { .. }
            | Command::Verify { .. }
            | Command::SourceInstall { .. }
            | Command::InstallNewRecommends { .. }
            | Command::RemovePtf { .. }
            | Command::PurgeKernels { .. }
            | Command::AddLocale { .. }
            | Command::RemoveLocale { .. }
            | Command::Addlock { .. }
            | Command::Removelock { .. }
            | Command::CleanLocks { .. }
            | Command::AddService { .. }
            | Command::ModifyService { .. }
            | Command::RemoveService { .. }
            | Command::RefreshServices { .. }
    )
}

fn command_is_dry_run(command: &Command) -> bool {
    matches!(
        command,
        Command::Install { dry_run: true, .. }
            | Command::Remove { dry_run: true, .. }
            | Command::Reinstall { dry_run: true, .. }
            | Command::Update { dry_run: true, .. }
            | Command::Patch { dry_run: true, .. }
            | Command::Dup { dry_run: true, .. }
            | Command::Verify { dry_run: true, .. }
            | Command::SourceInstall { dry_run: true, .. }
            | Command::InstallNewRecommends { dry_run: true, .. }
            | Command::RemovePtf { dry_run: true, .. }
            | Command::PurgeKernels { dry_run: true, .. }
            | Command::RemoveLocale { dry_run: true, .. }
    )
}

fn require_root(backend: &dyn Backend, command: &Command) -> Result<()> {
    // The mock backend never changes the system. With --root zypper also
    // exempts chroot operations, and read-only dry-runs stay usable non-root.
    if backend.name() != "zypp"
        || backend.root() != std::path::Path::new("/")
        || command_is_dry_run(command)
        || !command_requires_root(command)
        || is_root()
    {
        return Ok(());
    }
    Err(Error::Privileges(
        "Root privileges are required to run this command.".into(),
    ))
}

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

    require_root(backend, &command)?;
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
