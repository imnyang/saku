use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

use reqwest::Url;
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
/// planning continues with the cached metadata. Returns whether any
/// repository was skipped due to a refresh error (zypper's informational exit
/// code 106).
pub(super) fn auto_refresh(backend: &dyn Backend, out: &mut Printer) -> Result<bool> {
    let repos = backend.repos()?;
    let aliases: Vec<String> = repos.into_iter().map(|repo| repo.alias).collect();
    if aliases.is_empty() {
        return Ok(false);
    }
    match backend.auto_refresh(&aliases, out) {
        Ok(report) => {
            let skipped = report.repos.iter().any(|repo| repo.error.is_some());
            out.auto_refresh(&report);
            Ok(skipped)
        }
        Err(err) => {
            out.note(format!(
                "warning: automatic repository refresh failed: {err}; continuing"
            ));
            Ok(true)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ApplyStatus {
    Committed,
    Unchanged,
    Aborted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ApplyOutcome {
    pub(super) status: ApplyStatus,
    pub(super) refresh_skipped: bool,
}

impl ApplyOutcome {
    fn new(status: ApplyStatus, refresh_skipped: bool) -> Self {
        Self {
            status,
            refresh_skipped,
        }
    }

    pub(super) fn exit_code(self) -> ExitCode {
        if self.status != ApplyStatus::Aborted && self.refresh_skipped {
            ExitCode::from(106)
        } else {
            ExitCode::SUCCESS
        }
    }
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

/// Parse a command-line RPM URI. Local paths and non-RPM URLs are left alone.
fn rpm_uri(spec: &str) -> Result<Option<Url>> {
    if !(spec.contains("://") || spec.starts_with("file:")) {
        return Ok(None);
    }
    let url = Url::parse(spec)
        .map_err(|err| Error::InvalidArgs(format!("invalid RPM URL '{spec}': {err}")))?;
    if !url.path().ends_with(".rpm") {
        return Ok(None);
    }
    Ok(Some(url))
}

fn rpm_uri_filename(url: &Url) -> Result<String> {
    let filename = url.path().rsplit('/').next().unwrap_or_default();
    if filename.is_empty() || filename == "." || filename == ".." || !filename.ends_with(".rpm") {
        return Err(Error::InvalidArgs(format!("invalid RPM URL: {url}")));
    }
    Ok(filename.to_string())
}

/// Prefer /var/tmp so downloads share a filesystem with the bridge's RPM
/// staging directory and large files are not limited by a small /tmp.
fn rpm_download_dir() -> Result<tempfile::TempDir> {
    match tempfile::Builder::new()
        .prefix("saku-rpm-")
        .tempdir_in("/var/tmp")
    {
        Ok(directory) => Ok(directory),
        Err(_) => Ok(tempfile::Builder::new().prefix("saku-rpm-").tempdir()?),
    }
}

/// Download remote RPM URIs into a temporary directory and replace them with
/// local paths, so the libzypp bridge stages them like local rpm files.
fn prepare_remote_rpms(
    out: &mut Printer,
    specs: &mut [String],
) -> Result<Option<tempfile::TempDir>> {
    let mut downloads: Option<tempfile::TempDir> = None;
    let mut fetched: HashMap<String, String> = HashMap::new();
    for spec in specs.iter_mut() {
        let original = spec.clone();
        let Some(url) = rpm_uri(&original)? else {
            continue;
        };
        match url.scheme() {
            "file" => {
                let path = url
                    .to_file_path()
                    .map_err(|_| Error::InvalidArgs(format!("invalid RPM file URL: {original}")))?;
                *spec = path.to_string_lossy().into_owned();
            }
            "http" | "https" => {
                if let Some(local) = fetched.get(&original) {
                    *spec = local.clone();
                    continue;
                }
                if downloads.is_none() {
                    downloads = Some(rpm_download_dir()?);
                }
                let directory = downloads.as_ref().expect("download directory created");
                let filename = rpm_uri_filename(&url)?;
                let target = directory.path().join(&filename);
                out.note(format!("Retrieving: {filename}"));
                let result = crate::download::fetch_url(&url, &target, out);
                out.finish_progress();
                result.map_err(|err| {
                    Error::Backend(format!("failed to download '{original}': {err}"))
                })?;
                let local = target.to_string_lossy().into_owned();
                fetched.insert(original, local.clone());
                *spec = local;
            }
            scheme => {
                return Err(Error::InvalidArgs(format!(
                    "unsupported RPM URL scheme '{scheme}': {original}"
                )));
            }
        }
    }
    Ok(downloads)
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
    let mut refresh_skipped = false;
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
        refresh_skipped = auto_refresh(backend, out)?;
    }

    let mut remote_rpms = None;
    if matches!(
        request.action,
        PlanActionGroup::Install | PlanActionGroup::SourceInstall
    ) {
        remote_rpms = prepare_remote_rpms(out, &mut request.specs)?;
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
    drop(remote_rpms);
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
            return Ok(ApplyOutcome::new(ApplyStatus::Unchanged, refresh_skipped));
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
        return Ok(ApplyOutcome::new(ApplyStatus::Committed, refresh_skipped));
    }

    if out.xml_mode() {
        out.plan(&plan, false);
        if plan.is_empty() || dry_run {
            return Ok(ApplyOutcome::new(ApplyStatus::Unchanged, refresh_skipped));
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
        out.commit_started(plan.actions.len());
        let report = backend.commit(&plan.id, download_only, download_mode, out)?;
        out.commit(&report);
        return Ok(ApplyOutcome::new(ApplyStatus::Committed, refresh_skipped));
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
        return Ok(ApplyOutcome::new(ApplyStatus::Unchanged, refresh_skipped));
    }

    out.plan(&plan, interactive_prompt);

    if plan.is_empty() {
        return Ok(ApplyOutcome::new(ApplyStatus::Unchanged, refresh_skipped));
    }

    if dry_run {
        out.note("Dry run: no changes made.");
        return Ok(ApplyOutcome::new(ApplyStatus::Unchanged, refresh_skipped));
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
        return Ok(ApplyOutcome::new(ApplyStatus::Aborted, refresh_skipped));
    }

    if !download_only && !yes && !out.confirm_plan(&plan)? {
        out.note("Aborted.");
        return Ok(ApplyOutcome::new(ApplyStatus::Aborted, refresh_skipped));
    }

    if interactive
        && !out.confirm_licenses(
            &plan.licenses,
            auto_agree_with_licenses,
            auto_agree_with_product_licenses,
        )?
    {
        out.note("Aborted.");
        return Ok(ApplyOutcome::new(ApplyStatus::Aborted, refresh_skipped));
    }

    if download_only {
        out.note(format!("Downloading {} package(s)...", plan.actions.len()));
    } else {
        out.note(format!("Committing {} action(s)...", plan.actions.len()));
    }
    out.commit_started(plan.actions.len());
    let report = backend.commit(&plan.id, download_only, download_mode, out)?;
    out.commit(&report);
    if download_only {
        out.note("Download only: packages cached; system unchanged.");
    }
    Ok(ApplyOutcome::new(ApplyStatus::Committed, refresh_skipped))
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

/// Strip zypper's `+`/`~` install modifiers from package specs and validate
/// `-`/`!` removal modifiers, which stay prefixed for the bridge.
fn normalize_install_specs(specs: Vec<String>) -> Result<Vec<String>> {
    specs
        .into_iter()
        .map(|spec| {
            if let Some(rest) = spec
                .strip_prefix('+')
                .or_else(|| spec.strip_prefix('~'))
            {
                if rest.is_empty() {
                    return Err(Error::InvalidArgs(format!(
                        "'{spec}' install modifier must not be used without a package name or capability."
                    )));
                }
                Ok(rest.to_string())
            } else if let Some(rest) = spec
                .strip_prefix('-')
                .or_else(|| spec.strip_prefix('!'))
            {
                if rest.is_empty() {
                    return Err(Error::InvalidArgs(format!(
                        "'{spec}' remove modifier must not be used without a package name or capability."
                    )));
                }
                Ok(spec)
            } else {
                Ok(spec)
            }
        })
        .collect()
}

/// `removeptf` behaves like `install` with the remove modifier applied to its
/// plain arguments; explicit `+`/`~` or `-`/`!` modifiers override that.
fn normalize_removeptf_specs(specs: Vec<String>) -> Result<Vec<String>> {
    specs
        .into_iter()
        .map(|spec| {
            if let Some(rest) = spec
                .strip_prefix('+')
                .or_else(|| spec.strip_prefix('~'))
            {
                if rest.is_empty() {
                    return Err(Error::InvalidArgs(format!(
                        "'{spec}' install modifier must not be used without a package name or capability."
                    )));
                }
                Ok(rest.to_string())
            } else if let Some(rest) = spec
                .strip_prefix('-')
                .or_else(|| spec.strip_prefix('!'))
            {
                if rest.is_empty() {
                    return Err(Error::InvalidArgs(format!(
                        "'{spec}' remove modifier must not be used without a package name or capability."
                    )));
                }
                Ok(spec)
            } else {
                Ok(format!("-{spec}"))
            }
        })
        .collect()
}

fn base_plan(action: PlanActionGroup, specs: Vec<String>) -> PlanRequest {
    PlanRequest {
        action,
        specs,
        force: false,
        kind: PackageKind::Package,
        no_recommends: false,
        clean_deps: false,
        force_resolution: None,
        from_repos: Vec::new(),
        plan_only: false,
        build_deps_only: false,
        no_build_deps: false,
        oldpackage: false,
        replace_files: false,
        allow_vendor_change: false,
    }
}

fn apply_options(
    ctx: &Ctx<'_>,
    dry_run: bool,
    download_only: bool,
    download_mode: DownloadMode,
    yes: bool,
) -> ApplyOptions {
    ApplyOptions {
        dry_run,
        download_only,
        download_mode,
        yes,
        non_interactive: ctx.non_interactive,
        no_refresh: ctx.no_refresh,
        auto_agree_with_licenses: ctx.auto_agree_with_licenses,
        auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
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
            oldpackage,
            force_resolution,
            replace_files,
            allow_vendor_change,
            yes,
            ..
        } => {
            let specs = normalize_install_specs(specs)?;
            let from_repos = resolve_from_repos(ctx.backend, &from)?;
            let options = apply_options(ctx, dry_run, download_only, download_mode, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    force,
                    kind,
                    no_recommends,
                    force_resolution: force_resolution.then_some(true),
                    from_repos,
                    oldpackage,
                    replace_files,
                    allow_vendor_change,
                    ..base_plan(PlanActionGroup::Install, specs)
                },
                options,
            )?
            .exit_code());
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
            let options = apply_options(ctx, dry_run, false, DownloadMode::Default, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    kind,
                    clean_deps,
                    force_resolution,
                    ..base_plan(PlanActionGroup::Remove, specs)
                },
                options,
            )?
            .exit_code());
        }

        Command::Reinstall {
            specs,
            from,
            dry_run,
            download_only,
            download_mode,
            kind,
            no_recommends,
            oldpackage,
            force_resolution,
            replace_files,
            allow_vendor_change,
            yes,
            ..
        } => {
            let from_repos = resolve_from_repos(ctx.backend, &from)?;
            let options = apply_options(ctx, dry_run, download_only, download_mode, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    force: true,
                    kind,
                    no_recommends,
                    force_resolution: force_resolution.then_some(true),
                    from_repos,
                    oldpackage,
                    replace_files,
                    allow_vendor_change,
                    ..base_plan(PlanActionGroup::Install, specs)
                },
                options,
            )?
            .exit_code());
        }

        Command::Update {
            specs,
            from,
            dry_run,
            download_only,
            download_mode,
            kind,
            no_recommends,
            force,
            oldpackage,
            force_resolution,
            replace_files,
            allow_vendor_change,
            yes,
            ..
        } => {
            let from_repos = resolve_from_repos(ctx.backend, &from)?;
            let options = apply_options(ctx, dry_run, download_only, download_mode, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    force,
                    kind,
                    no_recommends,
                    force_resolution: force_resolution.then_some(true),
                    from_repos,
                    oldpackage,
                    replace_files,
                    allow_vendor_change,
                    ..base_plan(PlanActionGroup::Update, specs)
                },
                options,
            )?
            .exit_code());
        }

        Command::Patch {
            dry_run,
            download_only,
            download_mode,
            no_recommends,
            force,
            oldpackage,
            force_resolution,
            replace_files,
            allow_vendor_change,
            yes,
            ..
        } => {
            let options = apply_options(ctx, dry_run, download_only, download_mode, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    force,
                    kind: PackageKind::Patch,
                    no_recommends,
                    force_resolution: force_resolution.then_some(true),
                    oldpackage,
                    replace_files,
                    allow_vendor_change,
                    ..base_plan(PlanActionGroup::Patch, Vec::new())
                },
                options,
            )?
            .exit_code());
        }

        Command::Dup {
            from,
            dry_run,
            download_only,
            download_mode,
            no_recommends,
            force,
            oldpackage,
            force_resolution,
            replace_files,
            allow_vendor_change,
            yes,
            ..
        } => {
            let from_repos = resolve_from_repos(ctx.backend, &from)?;
            let options = apply_options(ctx, dry_run, download_only, download_mode, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    force,
                    no_recommends,
                    force_resolution: force_resolution.then_some(true),
                    from_repos,
                    oldpackage,
                    replace_files,
                    allow_vendor_change,
                    ..base_plan(PlanActionGroup::Dup, Vec::new())
                },
                options,
            )?
            .exit_code());
        }

        Command::Verify {
            dry_run,
            download_only,
            download_mode,
            no_recommends,
            yes,
        } => {
            let options = apply_options(ctx, dry_run, download_only, download_mode, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    no_recommends,
                    ..base_plan(PlanActionGroup::Verify, Vec::new())
                },
                options,
            )?
            .exit_code());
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
            let options = apply_options(ctx, dry_run, download_only, download_mode, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    no_recommends,
                    build_deps_only,
                    no_build_deps,
                    ..base_plan(PlanActionGroup::SourceInstall, specs)
                },
                options,
            )?
            .exit_code());
        }

        Command::InstallNewRecommends {
            dry_run,
            download_only,
            download_mode,
            no_recommends,
            yes,
        } => {
            let options = apply_options(ctx, dry_run, download_only, download_mode, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    no_recommends,
                    ..base_plan(PlanActionGroup::InstallNewRecommends, Vec::new())
                },
                options,
            )?
            .exit_code());
        }

        Command::RemovePtf {
            specs,
            from,
            dry_run,
            force,
            download_only,
            download_mode,
            kind,
            no_recommends,
            oldpackage,
            force_resolution,
            replace_files,
            allow_vendor_change,
            yes,
            ..
        } => {
            let specs = normalize_removeptf_specs(specs)?;
            let from_repos = resolve_from_repos(ctx.backend, &from)?;
            let options = apply_options(ctx, dry_run, download_only, download_mode, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                PlanRequest {
                    force,
                    kind,
                    no_recommends,
                    force_resolution: force_resolution.then_some(true),
                    from_repos,
                    oldpackage,
                    replace_files,
                    allow_vendor_change,
                    ..base_plan(PlanActionGroup::Install, specs)
                },
                options,
            )?
            .exit_code());
        }

        Command::PurgeKernels { dry_run, yes } => {
            let options = apply_options(ctx, dry_run, false, DownloadMode::Default, yes);
            return Ok(apply(
                ctx.backend,
                ctx.out,
                base_plan(PlanActionGroup::PurgeKernels, Vec::new()),
                options,
            )?
            .exit_code());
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
            let refresh_skipped = if !ctx.no_refresh {
                auto_refresh(ctx.backend, ctx.out)?
            } else {
                false
            };
            let specs = if all_matches {
                expand_download_matches(ctx.backend, &specs, kind, &from_repos)?
            } else {
                specs
            };
            let request = PlanRequest {
                // Downloading an installed package should still fetch its rpm.
                force: true,
                kind,
                no_recommends,
                from_repos,
                ..base_plan(PlanActionGroup::Install, specs)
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
                return Ok(if refresh_skipped {
                    ExitCode::from(106)
                } else {
                    ExitCode::SUCCESS
                });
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
                return Ok(if refresh_skipped {
                    ExitCode::from(106)
                } else {
                    ExitCode::SUCCESS
                });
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
            if refresh_skipped {
                return Ok(ExitCode::from(106));
            }
        }

        _ => unreachable!("transaction dispatch received unexpected command"),
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::{normalize_install_specs, normalize_removeptf_specs, rpm_uri};

    #[test]
    fn normalizes_install_and_removeptf_modifiers() {
        assert_eq!(
            normalize_install_specs(vec![
                "+vim".into(),
                "~git".into(),
                "-foo".into(),
                "!bar".into()
            ])
            .unwrap(),
            vec!["vim", "git", "-foo", "!bar"]
        );
        assert!(normalize_install_specs(vec!["-".into()]).is_err());
        assert!(normalize_install_specs(vec!["!".into()]).is_err());
        assert_eq!(
            normalize_removeptf_specs(vec![
                "foo".into(),
                "+bar".into(),
                "~baz".into(),
                "-qux".into(),
                "!quux".into()
            ])
            .unwrap(),
            vec!["-foo", "bar", "baz", "-qux", "!quux"]
        );
        assert!(normalize_removeptf_specs(vec!["-".into()]).is_err());
    }

    #[test]
    fn recognizes_rpm_urls_and_leaves_local_paths_alone() {
        assert_eq!(
            rpm_uri("https://example.test/pkg-1.0.rpm")
                .unwrap()
                .unwrap()
                .as_str(),
            "https://example.test/pkg-1.0.rpm"
        );
        assert_eq!(
            rpm_uri("http://example.test/pkg-1.0.rpm?token=abc")
                .unwrap()
                .unwrap()
                .path(),
            "/pkg-1.0.rpm"
        );
        assert_eq!(
            rpm_uri("file:///tmp/pkg-1.0.rpm")
                .unwrap()
                .unwrap()
                .scheme(),
            "file"
        );
        assert!(rpm_uri("./pkg-1.0.rpm").unwrap().is_none());
        assert!(rpm_uri("/tmp/pkg-1.0.rpm").unwrap().is_none());
        assert!(
            rpm_uri("https://example.test/pkg-1.0.tar.gz")
                .unwrap()
                .is_none()
        );
    }
}
