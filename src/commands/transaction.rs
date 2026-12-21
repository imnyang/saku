use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

use serde_json::json;

use super::Ctx;
use super::repo::resolve_from_repos;
use crate::backend::{
    Backend, ConflictResolver, DownloadMode, PackageKind, PlanActionGroup, PlanRequest,
    ResolverProblem, SearchOptions,
};
use crate::cli::Command;
use crate::error::{Error, Result};
use crate::output::Printer;

fn expand_download_matches(
    backend: &dyn Backend,
    specs: &[String],
    kind: PackageKind,
    from_repos: &[String],
) -> Result<Vec<String>> {
    let mut expanded = Vec::new();
    for spec in specs {
        let matches = if spec.contains('*') || spec.contains('?') {
            backend.search(
                spec,
                kind,
                &SearchOptions {
                    descriptions: false,
                    installed_only: false,
                    match_exact: false,
                    case_sensitive: false,
                    file_list: false,
                },
            )?
        } else {
            backend.what_provides(std::slice::from_ref(spec), kind)?
        };
        let matches: Vec<_> = matches
            .into_iter()
            .filter(|package| from_repos.is_empty() || from_repos.contains(&package.repo))
            .collect();
        if matches.is_empty() {
            if backend.ignore_unknown() {
                continue;
            }
            return Err(Error::PackageNotFound(spec.clone()));
        }
        for package in matches {
            if !expanded.contains(&package.name) {
                expanded.push(package.name);
            }
        }
    }
    Ok(expanded)
}

/// Refresh repositories with autorefresh before a transaction, including
/// disabled ones selected by `--plus-content`. Backends apply the enabled,
/// autorefresh and content-keyword checks themselves. Failures are warnings;
/// planning continues with the cached metadata.
pub(super) fn auto_refresh(backend: &dyn Backend, out: &mut Printer) -> Result<()> {
    let repos = backend.repos()?;
    let aliases: Vec<String> = repos.into_iter().map(|repo| repo.alias).collect();
    if aliases.is_empty() {
        return Ok(());
    }
    match backend.auto_refresh(&aliases, out) {
        Ok(report) => out.auto_refresh(&report),
        Err(err) => out.note(format!(
            "warning: automatic repository refresh failed: {err}; continuing"
        )),
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ApplyOutcome {
    Committed,
    Unchanged,
    Aborted,
}

pub(super) struct ApplyOptions {
    pub(super) dry_run: bool,
    pub(super) download_only: bool,
    pub(super) download_mode: DownloadMode,
    pub(super) yes: bool,
    pub(super) non_interactive: bool,
    pub(super) no_refresh: bool,
    pub(super) auto_agree_with_licenses: bool,
    pub(super) auto_agree_with_product_licenses: bool,
}

pub(super) fn apply(
    backend: &dyn Backend,
    out: &mut Printer,
    request: PlanRequest,
    options: ApplyOptions,
) -> Result<ApplyOutcome> {
    let ApplyOptions {
        dry_run,
        download_only,
        download_mode,
        yes,
        non_interactive,
        no_refresh,
        auto_agree_with_licenses,
        auto_agree_with_product_licenses,
    } = options;
    let yes = yes || non_interactive;
    let mut request = request;
    request.plan_only = dry_run;
    if !no_refresh
        && matches!(
            request.action,
            PlanActionGroup::Install
                | PlanActionGroup::Update
                | PlanActionGroup::Dup
                | PlanActionGroup::Patch
                | PlanActionGroup::Verify
                | PlanActionGroup::InstallNewRecommends
                | PlanActionGroup::SourceInstall
                | PlanActionGroup::RemovePtf
                | PlanActionGroup::PurgeKernels
        )
    {
        auto_refresh(backend, out)?;
    }

    let allow_prompt =
        !out.json_mode() && !out.xml_mode() && !yes && std::io::stdin().is_terminal();
    let plan = {
        let mut conflicts = PromptResolver {
            out: &mut *out,
            allowed: allow_prompt,
        };
        backend.resolve(&request, &mut conflicts)?
    };
    let download_mode = if download_only {
        DownloadMode::Only
    } else {
        download_mode
    };
    let download_only = download_mode == DownloadMode::Only;

    if out.json_mode() {
        if plan.is_empty() || dry_run {
            out.emit_json(&json!({
                "plan": plan,
                "result": null,
                "dry_run": dry_run,
                "download_only": download_only,
                "download_mode": download_mode,
            }));
            return Ok(ApplyOutcome::Unchanged);
        }

        out.confirm_licenses(
            &plan.licenses,
            auto_agree_with_licenses,
            auto_agree_with_product_licenses,
        )?;

        if !yes && !download_only {
            return Err(Error::Backend(
                "refusing to commit in --json mode without --yes".into(),
            ));
        }

        let report = backend.commit(&plan.id, download_only, download_mode, out)?;
        out.emit_json(&json!({
            "plan": plan,
            "result": report,
            "dry_run": false,
            "download_only": download_only,
            "download_mode": download_mode,
        }));
        return Ok(ApplyOutcome::Committed);
    }

    if out.xml_mode() {
        out.plan(&plan, false);
        if plan.is_empty() || dry_run {
            return Ok(ApplyOutcome::Unchanged);
        }
        out.confirm_licenses(
            &plan.licenses,
            auto_agree_with_licenses,
            auto_agree_with_product_licenses,
        )?;
        if !yes && !download_only {
            return Err(Error::Backend(
                "refusing to commit in --xmlout mode without --yes".into(),
            ));
        }
        if download_only {
            out.note(format!("Downloading {} package(s)...", plan.actions.len()));
        } else {
            out.note(format!("Committing {} action(s)...", plan.actions.len()));
        }
        if backend.name() == "zypp" {
            out.commit_started(plan.actions.len());
        }
        let report = backend.commit(&plan.id, download_only, download_mode, out)?;
        out.commit(&report);
        return Ok(ApplyOutcome::Committed);
    }

    let interactive_prompt = !dry_run
        && !download_only
        && !yes
        && !non_interactive
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();
    if plan.is_empty() && request.action == PlanActionGroup::Verify {
        if !out.json_mode() {
            out.line("Dependencies of all installed packages are satisfied.");
        }
        return Ok(ApplyOutcome::Unchanged);
    }

    out.plan(&plan, interactive_prompt);

    if plan.is_empty() {
        return Ok(ApplyOutcome::Unchanged);
    }

    if dry_run {
        out.note("Dry run: no changes made.");
        return Ok(ApplyOutcome::Unchanged);
    }

    // Non-interactive runs check licenses before the plan prompt so they fail
    // with a clear license error rather than a generic missing --yes error.
    let interactive = !non_interactive && std::io::stdin().is_terminal();
    if !interactive
        && !out.confirm_licenses(
            &plan.licenses,
            auto_agree_with_licenses,
            auto_agree_with_product_licenses,
        )?
    {
        out.note("Aborted.");
        return Ok(ApplyOutcome::Aborted);
    }

    if !download_only && !yes && !out.confirm_plan(&plan)? {
        out.note("Aborted.");
        return Ok(ApplyOutcome::Aborted);
    }

    if interactive
        && !out.confirm_licenses(
            &plan.licenses,
            auto_agree_with_licenses,
            auto_agree_with_product_licenses,
        )?
    {
        out.note("Aborted.");
        return Ok(ApplyOutcome::Aborted);
    }

    if download_only {
        out.note(format!("Downloading {} package(s)...", plan.actions.len()));
    } else {
        out.note(format!("Committing {} action(s)...", plan.actions.len()));
    }
    if backend.name() == "zypp" {
        out.commit_started(plan.actions.len());
    }
    let report = backend.commit(&plan.id, download_only, download_mode, out)?;
    out.commit(&report);
    if download_only {
        out.note("Download only: packages cached; system unchanged.");
    }
    Ok(ApplyOutcome::Committed)
}

struct PromptResolver<'a> {
    out: &'a mut Printer,
    allowed: bool,
}

impl ConflictResolver for PromptResolver<'_> {
    fn choose(&mut self, problem: &ResolverProblem) -> Result<Option<usize>> {
        self.out.choose_solution(problem, self.allowed)
    }
}

pub(super) fn dispatch(ctx: &mut Ctx<'_>, command: Command) -> Result<ExitCode> {
    match command {
        Command::Install {
            specs,
            from,
            dry_run,
            force,
            download_only,
            download_mode,
            kind,
            no_recommends,
            yes,
        } => {
            let from_repos = resolve_from_repos(ctx.backend, &from)?;
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::Install,
                    specs,
                    force,
                    kind,
                    no_recommends,
                    clean_deps: false,
                    force_resolution: None,
                    from_repos,
                    plan_only: false,
                    build_deps_only: false,
                    no_build_deps: false,
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::Remove {
            specs,
            dry_run,
            kind,
            clean_deps,
            force_resolution,
            no_force_resolution,
            yes,
        } => {
            let force_resolution = if no_force_resolution {
                Some(false)
            } else if force_resolution {
                Some(true)
            } else {
                None
            };
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::Remove,
                    specs,
                    force: false,
                    kind,
                    no_recommends: false,
                    clean_deps,
                    force_resolution,
                    from_repos: Vec::new(),
                    plan_only: false,
                    build_deps_only: false,
                    no_build_deps: false,
                },
                ApplyOptions {
                    dry_run,
                    download_only: false,
                    download_mode: DownloadMode::Default,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::Reinstall {
            specs,
            from,
            dry_run,
            download_only,
            download_mode,
            kind,
            no_recommends,
            yes,
        } => {
            let from_repos = resolve_from_repos(ctx.backend, &from)?;
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::Install,
                    specs,
                    force: true,
                    kind,
                    no_recommends,
                    clean_deps: false,
                    force_resolution: None,
                    from_repos,
                    plan_only: false,
                    build_deps_only: false,
                    no_build_deps: false,
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::Update {
            specs,
            from,
            dry_run,
            download_only,
            download_mode,
            kind,
            no_recommends,
            yes,
        } => {
            let from_repos = resolve_from_repos(ctx.backend, &from)?;
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::Update,
                    specs,
                    force: false,
                    kind,
                    no_recommends,
                    clean_deps: false,
                    force_resolution: None,
                    from_repos,
                    plan_only: false,
                    build_deps_only: false,
                    no_build_deps: false,
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::Patch {
            dry_run,
            download_only,
            download_mode,
            no_recommends,
            yes,
        } => {
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::Patch,
                    specs: Vec::new(),
                    force: false,
                    kind: PackageKind::Patch,
                    no_recommends,
                    clean_deps: false,
                    force_resolution: None,
                    from_repos: Vec::new(),
                    plan_only: false,
                    build_deps_only: false,
                    no_build_deps: false,
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::Dup {
            from,
            dry_run,
            download_only,
            download_mode,
            no_recommends,
            yes,
        } => {
            let from_repos = resolve_from_repos(ctx.backend, &from)?;
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::Dup,
                    specs: Vec::new(),
                    force: false,
                    kind: PackageKind::Package,
                    no_recommends,
                    clean_deps: false,
                    force_resolution: None,
                    from_repos,
                    plan_only: false,
                    build_deps_only: false,
                    no_build_deps: false,
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::Verify {
            dry_run,
            download_only,
            download_mode,
            no_recommends,
            yes,
        } => {
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::Verify,
                    specs: Vec::new(),
                    force: false,
                    kind: PackageKind::Package,
                    no_recommends,
                    clean_deps: false,
                    force_resolution: None,
                    from_repos: Vec::new(),
                    plan_only: false,
                    build_deps_only: false,
                    no_build_deps: false,
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::SourceInstall {
            specs,
            build_deps_only,
            no_build_deps,
            dry_run,
            download_only,
            download_mode,
            no_recommends,
            yes,
        } => {
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::SourceInstall,
                    specs,
                    force: false,
                    kind: PackageKind::Package,
                    no_recommends,
                    clean_deps: false,
                    force_resolution: None,
                    from_repos: Vec::new(),
                    plan_only: false,
                    build_deps_only,
                    no_build_deps,
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::InstallNewRecommends {
            dry_run,
            download_only,
            download_mode,
            no_recommends,
            yes,
        } => {
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::InstallNewRecommends,
                    specs: Vec::new(),
                    force: false,
                    kind: PackageKind::Package,
                    no_recommends,
                    clean_deps: false,
                    force_resolution: None,
                    from_repos: Vec::new(),
                    plan_only: false,
                    build_deps_only: false,
                    no_build_deps: false,
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::RemovePtf {
            specs,
            dry_run,
            download_only,
            download_mode,
            kind,
            no_recommends,
            yes,
        } => {
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::RemovePtf,
                    specs,
                    force: false,
                    kind,
                    no_recommends,
                    clean_deps: false,
                    force_resolution: None,
                    from_repos: Vec::new(),
                    plan_only: false,
                    build_deps_only: false,
                    no_build_deps: false,
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::PurgeKernels { dry_run, yes } => {
            apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    action: PlanActionGroup::PurgeKernels,
                    specs: Vec::new(),
                    force: false,
                    kind: PackageKind::Package,
                    no_recommends: false,
                    clean_deps: false,
                    force_resolution: None,
                    from_repos: Vec::new(),
                    plan_only: false,
                    build_deps_only: false,
                    no_build_deps: false,
                },
                ApplyOptions {
                    dry_run,
                    download_only: false,
                    download_mode: DownloadMode::Default,
                    yes,
                    non_interactive: ctx.non_interactive,
                    no_refresh: ctx.no_refresh,
                    auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                    auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::Download {
            specs,
            from,
            directory,
            all_matches,
            dry_run,
            kind,
            no_recommends,
            yes,
        } => {
            let from_repos = resolve_from_repos(ctx.backend, &from)?;
            let specs = if all_matches {
                expand_download_matches(ctx.backend, &specs, kind, &from_repos)?
            } else {
                specs
            };
            let request = PlanRequest {
                action: PlanActionGroup::Install,
                specs,
                // Downloading an installed package should still fetch its rpm.
                force: true,
                kind,
                no_recommends,
                clean_deps: false,
                force_resolution: None,
                from_repos,
                plan_only: false,
                build_deps_only: false,
                no_build_deps: false,
            };
            let allow_prompt = !ctx.out.json_mode()
                && !ctx.out.xml_mode()
                && !yes
                && !ctx.non_interactive
                && std::io::stdin().is_terminal();
            let plan = {
                let mut conflicts = PromptResolver {
                    out: &mut *ctx.out,
                    allowed: allow_prompt,
                };
                ctx.backend.resolve(&request, &mut conflicts)?
            };
            let explicit_directory = directory.is_some();
            let directory = directory.unwrap_or_else(|| ctx.backend.package_cache_dir());
            let directory_label = directory.display().to_string();
            if dry_run {
                if ctx.out.json_mode() {
                    ctx.out.emit_json(&json!({
                        "plan": plan,
                        "dry_run": true,
                        "directory": directory_label,
                    }));
                } else {
                    ctx.out.plan(&plan, false);
                    if !plan.is_empty() {
                        ctx.out.note("Dry run: no changes made.");
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            if plan.is_empty() {
                if ctx.out.json_mode() {
                    ctx.out.emit_json(&json!({
                        "plan": plan,
                        "result": null,
                        "downloaded": [],
                        "directory": directory_label,
                    }));
                } else {
                    ctx.out.plan(&plan, false);
                }
                return Ok(ExitCode::SUCCESS);
            }
            let files = ctx.backend.plan_downloads(&plan.id)?;
            if !ctx.out.json_mode() {
                ctx.out.plan(&plan, false);
            }
            let report = ctx
                .backend
                .commit(&plan.id, true, DownloadMode::Only, ctx.out)?;
            if explicit_directory {
                std::fs::create_dir_all(&directory)?;
            }
            let mut downloaded = Vec::new();
            for file in files {
                let source = if file.cached.is_file() {
                    file.cached
                } else if file.target.is_file() {
                    file.target
                } else {
                    return Err(Error::Backend(format!(
                        "downloaded package not found: {}",
                        file.name
                    )));
                };
                // The default destination is the package cache itself, where
                // libzypp already placed the file; only copy when the caller
                // asked for an explicit directory.
                let destination = if explicit_directory {
                    let name = Path::new(&file.name)
                        .file_name()
                        .map(|name| name.to_os_string())
                        .unwrap_or_else(|| "package.rpm".into());
                    let destination = directory.join(name);
                    if destination != source {
                        std::fs::copy(&source, &destination)?;
                    }
                    destination
                } else {
                    source
                };
                downloaded.push(destination.display().to_string());
            }
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({
                    "plan": plan,
                    "result": report,
                    "downloaded": downloaded,
                    "directory": directory_label,
                }));
            } else {
                for path in &downloaded {
                    ctx.out.xml_download_result(path);
                    ctx.out.line(format!("Downloaded {path}"));
                }
            }
        }

        _ => unreachable!("transaction dispatch received unexpected command"),
    }
    Ok(ExitCode::SUCCESS)
}
