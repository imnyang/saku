use std::io::IsTerminal;
use std::process::ExitCode;

use serde_json::json;

use crate::backend::{
    AddRepoRequest, Backend, CleanRequest, ConflictResolver, DownloadMode, ModifyRepoRequest,
    PackageFilter, PackageKind, PlanActionGroup, PlanRequest, Repo, ResolverProblem,
};
use crate::cli::Command;
use crate::error::{Error, Result};
use crate::output::Printer;

/// Resolve repository specs (alias, name, number or URI) to aliases.
pub fn resolve_repo_specs(repos: &[Repo], specs: &[String]) -> Result<Vec<String>> {
    resolve_repo_specs_impl(repos, specs, true)
}

fn resolve_repo_specs_impl(
    repos: &[Repo],
    specs: &[String],
    require_enabled: bool,
) -> Result<Vec<String>> {
    let mut aliases: Vec<String> = Vec::new();
    for spec in specs {
        let Some(repo) = repos
            .iter()
            .enumerate()
            .find(|(index, repo)| repo_matches(repo, index + 1, spec))
            .map(|(_, repo)| repo)
        else {
            return Err(Error::RepoNotFound(spec.clone()));
        };
        if require_enabled && !repo.enabled {
            return Err(Error::Backend(format!(
                "repository '{}' is disabled",
                repo.alias
            )));
        }
        if !aliases.contains(&repo.alias) {
            aliases.push(repo.alias.clone());
        }
    }
    Ok(aliases)
}

fn repo_matches(repo: &Repo, number: usize, spec: &str) -> bool {
    let spec = spec.trim();
    if spec.is_empty() {
        return false;
    }
    if spec == repo.alias || spec == repo.name {
        return true;
    }
    let number_spec = spec.strip_prefix('#').unwrap_or(spec);
    if number_spec
        .parse::<usize>()
        .is_ok_and(|value| value == number)
    {
        return true;
    }
    !repo.url.is_empty() && spec.trim_end_matches('/') == repo.url.trim_end_matches('/')
}

fn resolve_from_repos(backend: &dyn Backend, specs: &[String]) -> Result<Vec<String>> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    resolve_repo_specs(&backend.repos()?, specs)
}

fn normalize_priority(priority: Option<i32>) -> Option<i32> {
    priority.map(|value| {
        if value >= 1 {
            value
        } else {
            crate::repo_file::DEFAULT_PRIORITY
        }
    })
}

fn apply_repo_filter(backend: &dyn Backend, specs: &[String]) -> Result<()> {
    if specs.is_empty() {
        return Ok(());
    }
    let repos = backend.repos()?;
    let aliases = resolve_repo_specs(&repos, specs)?;
    backend.set_repo_filter(&aliases)
}

fn show_packages(backend: &dyn Backend, out: &Printer, filter: &PackageFilter) -> Result<()> {
    if let Some(raw) = backend.packages_json(filter)? {
        out.packages_json(&raw)?;
        return Ok(());
    }
    let packages = backend.packages(filter)?;
    out.packages(&packages);
    Ok(())
}

fn show_info(
    backend: &dyn Backend,
    out: &Printer,
    specs: &[String],
    kind: PackageKind,
) -> Result<()> {
    if let Some(raw) = backend.info_json(specs, kind)? {
        out.package_details_json(&raw)?;
        return Ok(());
    }
    let packages = backend.info(specs, kind)?;
    out.package_details(&packages);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn add_repo_requests(
    url: String,
    alias: Option<String>,
    name: Option<String>,
    disabled: bool,
    no_gpgcheck: bool,
    priority: Option<i32>,
    refresh: bool,
    keeppackages: bool,
) -> Result<Vec<AddRepoRequest>> {
    let priority = normalize_priority(priority);
    let Some(entries) = crate::repo_file::load_source(&url)? else {
        return Ok(vec![AddRepoRequest {
            url,
            alias,
            name,
            enabled: !disabled,
            gpg_check: !no_gpgcheck,
            gpgkey: None,
            priority,
            autorefresh: refresh,
            keeppackages,
        }]);
    };

    if entries.len() > 1 && (alias.is_some() || name.is_some()) {
        return Err(Error::Backend(
            "cannot override alias or name when a .repo file contains multiple repositories".into(),
        ));
    }

    Ok(entries
        .into_iter()
        .map(|mut entry| {
            if let Some(alias) = &alias {
                entry.alias = alias.clone();
            }
            if let Some(name) = &name {
                entry.name = name.clone();
            }
            AddRepoRequest {
                url: entry.url,
                alias: Some(entry.alias),
                name: Some(entry.name),
                enabled: if disabled { false } else { entry.enabled },
                gpg_check: if no_gpgcheck { false } else { entry.gpg_check },
                gpgkey: entry.gpgkey,
                priority: priority.or(Some(entry.priority)),
                autorefresh: if refresh { true } else { entry.autorefresh },
                keeppackages: if keeppackages {
                    true
                } else {
                    entry.keeppackages
                },
            }
        })
        .collect())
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
                | Command::Ps { .. }
                | Command::NeedsRebooting
        )
    {
        out.note(
            "warning: mock backend (limited catalog, no real system changes); \
             rebuild with --features zypp for real packages",
        );
    }

    match command {
        Command::Repos { export } => {
            let repos = backend.repos()?;
            match export {
                Some(path) => {
                    let path = crate::repo_file::export_path(&path)?;
                    std::fs::write(&path, crate::repo_file::to_ini(&repos))?;
                    if out.json_mode() {
                        out.emit_json(&json!({
                            "exported": repos.len(),
                            "path": path.display().to_string(),
                        }));
                    } else {
                        out.note(format!(
                            "{} repositories exported to {}",
                            repos.len(),
                            path.display()
                        ));
                    }
                }
                None => out.repos(&repos),
            }
        }

        Command::Addrepo {
            url,
            alias,
            name,
            disabled,
            no_gpgcheck,
            priority,
            refresh,
            keeppackages,
        } => {
            let requests = add_repo_requests(
                url,
                alias,
                name,
                disabled,
                no_gpgcheck,
                priority,
                refresh,
                keeppackages,
            )?;
            let mut repos = Vec::new();
            for request in &requests {
                match backend.add_repo(request) {
                    Ok(repo) => repos.push(repo),
                    Err(err) => {
                        for repo in &repos {
                            let _ = backend.remove_repo(&repo.alias);
                        }
                        return Err(err);
                    }
                }
            }
            if out.json_mode() {
                if repos.len() == 1 {
                    out.emit_json(&json!({ "repo": &repos[0] }));
                } else {
                    out.emit_json(&json!({ "repos": &repos }));
                }
            } else {
                for repo in &repos {
                    out.note(format!("Repository '{}' added.", repo.alias));
                }
            }
        }

        Command::Modifyrepo {
            repos: repo_specs,
            all,
            name,
            enable,
            disable,
            check,
            no_check,
            priority,
            refresh,
            no_autorefresh,
            keep_packages,
            no_keep_packages,
        } => {
            if enable && disable {
                return Err(Error::Backend(
                    "cannot use --enable and --disable together".into(),
                ));
            }
            if check && no_check {
                return Err(Error::Backend(
                    "cannot use --check and --no-check together".into(),
                ));
            }
            let disable_refresh = no_autorefresh || (no_refresh && !refresh);
            if refresh && disable_refresh {
                return Err(Error::Backend(
                    "cannot enable and disable automatic refresh together".into(),
                ));
            }
            if keep_packages && no_keep_packages {
                return Err(Error::Backend(
                    "cannot use --keep-packages and --no-keep-packages together".into(),
                ));
            }

            let enabled = if enable {
                Some(true)
            } else if disable {
                Some(false)
            } else {
                None
            };
            let gpg_check = if check {
                Some(true)
            } else if no_check {
                Some(false)
            } else {
                None
            };
            let autorefresh = if refresh {
                Some(true)
            } else if disable_refresh {
                Some(false)
            } else {
                None
            };
            let keeppackages = if keep_packages {
                Some(true)
            } else if no_keep_packages {
                Some(false)
            } else {
                None
            };
            let priority = normalize_priority(priority);

            if name.is_none()
                && enabled.is_none()
                && gpg_check.is_none()
                && priority.is_none()
                && autorefresh.is_none()
                && keeppackages.is_none()
            {
                return Err(Error::Backend("no repository changes requested".into()));
            }

            let known = backend.repos()?;
            let aliases: Vec<String> = if all {
                known.iter().map(|repo| repo.alias.clone()).collect()
            } else {
                resolve_repo_specs_impl(&known, &repo_specs, false)?
            };

            let mut modified = Vec::new();
            for alias in aliases {
                let request = ModifyRepoRequest {
                    alias,
                    name: name.clone(),
                    enabled,
                    gpg_check,
                    priority,
                    autorefresh,
                    keeppackages,
                };
                modified.push(backend.modify_repo(&request)?);
            }

            if out.json_mode() {
                if modified.len() == 1 {
                    out.emit_json(&json!({ "repo": &modified[0] }));
                } else {
                    out.emit_json(&json!({ "repos": &modified }));
                }
            } else {
                for repo in &modified {
                    out.note(format!("Repository '{}' modified.", repo.alias));
                }
            }
        }

        Command::Rmrepo { alias } => {
            backend.remove_repo(&alias)?;
            if out.json_mode() {
                out.emit_json(&json!({ "removed": alias }));
            } else {
                out.note(format!("Repository '{alias}' removed."));
            }
        }

        Command::RenameRepo { repo, new_alias } => {
            let repos = backend.repos()?;
            let old_alias = resolve_repo_specs(&repos, std::slice::from_ref(&repo))?[0].clone();
            if repos.iter().any(|known| known.alias == new_alias) {
                return Err(Error::RepoAlreadyExists(new_alias));
            }
            let Some(old) = repos.into_iter().find(|known| known.alias == old_alias) else {
                return Err(Error::RepoNotFound(old_alias));
            };
            let request = AddRepoRequest {
                url: old.url,
                alias: Some(new_alias.clone()),
                name: Some(old.name),
                enabled: old.enabled,
                gpg_check: old.gpg_check,
                gpgkey: old.gpgkey,
                priority: Some(old.priority),
                autorefresh: old.autorefresh,
                keeppackages: old.keeppackages,
            };
            backend.add_repo(&request)?;
            if let Err(err) = backend.remove_repo(&old_alias) {
                let _ = backend.remove_repo(&new_alias);
                return Err(err);
            }
            if out.json_mode() {
                out.emit_json(&json!({
                    "renamed": { "from": old_alias, "to": new_alias }
                }));
            } else {
                out.note(format!(
                    "Repository '{old_alias}' renamed to '{new_alias}'."
                ));
            }
        }

        Command::Refresh { repos, force } => {
            let report = backend.refresh(&repos, force, out)?;
            out.refresh(&report);
            let failed = report
                .repos
                .iter()
                .filter(|repo| repo.error.is_some())
                .count();
            if failed > 0 {
                return Err(Error::Backend(format!(
                    "{failed} of {} repositories could not be refreshed",
                    report.repos.len()
                )));
            }
        }

        Command::Search {
            query,
            installed_only,
            not_installed_only,
            search_descriptions,
            kind,
        } => {
            let query = query.join(" ");
            if !not_installed_only
                && let Some(raw) =
                    backend.search_json(&query, search_descriptions, kind, installed_only)?
            {
                out.packages_json(&raw)?;
                return Ok(ExitCode::SUCCESS);
            }
            let mut packages = backend.search(&query, search_descriptions, kind, installed_only)?;
            if not_installed_only {
                packages.retain(|package| !package.is_installed());
            }
            out.packages(&packages);
        }

        Command::Info { specs, kind } => {
            show_info(backend, out, &specs, kind)?;
        }

        Command::PatchInfo { specs } => {
            show_info(backend, out, &specs, PackageKind::Patch)?;
        }

        Command::PatternInfo { specs } => {
            show_info(backend, out, &specs, PackageKind::Pattern)?;
        }

        Command::ProductInfo { specs } => {
            show_info(backend, out, &specs, PackageKind::Product)?;
        }

        Command::WhatProvides { capabilities, kind } => {
            if let Some(raw) = backend.what_provides_json(&capabilities, kind)? {
                out.packages_json(&raw)?;
                return Ok(ExitCode::SUCCESS);
            }
            let packages = backend.what_provides(&capabilities, kind)?;
            out.packages(&packages);
        }

        Command::Packages {
            installed,
            available,
            updates,
            kind,
        } => {
            let filter = PackageFilter {
                installed_only: installed,
                available_only: available,
                updates_only: updates,
                all_updates: false,
                kind,
            };
            show_packages(backend, out, &filter)?;
        }

        Command::ListUpdates { all, kind } => {
            let filter = PackageFilter {
                installed_only: false,
                available_only: false,
                updates_only: true,
                all_updates: all,
                kind,
            };
            show_packages(backend, out, &filter)?;
        }

        Command::Patterns {
            installed_only,
            not_installed_only,
            repos,
        } => {
            apply_repo_filter(backend, &repos)?;
            let filter = PackageFilter {
                installed_only,
                available_only: not_installed_only,
                updates_only: false,
                all_updates: false,
                kind: PackageKind::Pattern,
            };
            show_packages(backend, out, &filter)?;
        }

        Command::Products {
            installed_only,
            not_installed_only,
            repos,
        } => {
            apply_repo_filter(backend, &repos)?;
            let filter = PackageFilter {
                installed_only,
                available_only: not_installed_only,
                updates_only: false,
                all_updates: false,
                kind: PackageKind::Product,
            };
            show_packages(backend, out, &filter)?;
        }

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
            let from_repos = resolve_from_repos(backend, &from)?;
            apply(
                backend,
                out,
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
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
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
                backend,
                out,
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
                },
                ApplyOptions {
                    dry_run,
                    download_only: false,
                    download_mode: DownloadMode::Default,
                    yes,
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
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
            let from_repos = resolve_from_repos(backend, &from)?;
            apply(
                backend,
                out,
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
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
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
            let from_repos = resolve_from_repos(backend, &from)?;
            apply(
                backend,
                out,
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
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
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
                backend,
                out,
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
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::Patches { repos } => {
            apply_repo_filter(backend, &repos)?;
            if out.json_mode()
                && let Some(raw) = backend.patches_json()?
            {
                out.emit_raw_json(&raw)?;
                return Ok(ExitCode::SUCCESS);
            }
            let patches = backend.patches()?;
            out.patches(&patches);
        }

        Command::PatchCheck { with_optional, .. } => {
            let patches = backend.patches()?;
            let needed: Vec<_> = patches
                .iter()
                .filter(|patch| patch.needed && (with_optional || patch.category != "optional"))
                .collect();
            let security = needed
                .iter()
                .filter(|patch| patch.category == "security")
                .count();
            if out.json_mode() {
                out.emit_json(&json!({
                    "patch_check": {
                        "needed": needed.len(),
                        "security": security,
                    }
                }));
            } else {
                println!(
                    "{} patches needed ({} security patches)",
                    needed.len(),
                    security
                );
            }
            if security > 0 {
                return Ok(ExitCode::from(101));
            }
            if !needed.is_empty() {
                return Ok(ExitCode::from(100));
            }
        }

        Command::ListPatches { all } => {
            if all
                && out.json_mode()
                && let Some(raw) = backend.patches_json()?
            {
                out.emit_raw_json(&raw)?;
                return Ok(ExitCode::SUCCESS);
            }
            let mut patches = backend.patches()?;
            if !all {
                patches.retain(|patch| patch.needed);
            }
            out.patches(&patches);
        }

        Command::Dup {
            from,
            dry_run,
            download_only,
            download_mode,
            no_recommends,
            yes,
        } => {
            let from_repos = resolve_from_repos(backend, &from)?;
            apply(
                backend,
                out,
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
                },
                ApplyOptions {
                    dry_run,
                    download_only,
                    download_mode,
                    yes,
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::Clean {
            repos,
            metadata,
            raw_metadata,
            all,
        } => {
            // Like zypper: -m and -M together mean everything.
            let all = all || (metadata && raw_metadata);
            let request = CleanRequest {
                aliases: repos,
                packages: all || !(metadata || raw_metadata),
                metadata: all || metadata,
                raw_metadata: all || raw_metadata,
            };
            let report = backend.clean(&request)?;
            out.clean(&report);
        }

        Command::Locks => {
            let locks = backend.locks()?;
            out.locks(&locks);
        }

        Command::Ps { short, print } => {
            let processes = backend.processes()?;
            let reboot_required = backend.needs_rebooting()?;
            out.ps(&processes, short, print.as_deref(), reboot_required);
            if reboot_required {
                return Ok(ExitCode::from(EXIT_REBOOT_NEEDED));
            }
        }

        Command::NeedsRebooting => {
            let reboot_required = backend.needs_rebooting()?;
            out.needs_rebooting(reboot_required);
            if reboot_required {
                return Ok(ExitCode::from(EXIT_REBOOT_NEEDED));
            }
        }

        Command::VersionCmp {
            match_release,
            version1,
            version2,
        } => {
            use std::cmp::Ordering;
            let order = crate::version::compare(&version1, &version2, match_release);
            if out.json_mode() {
                out.emit_json(&json!({
                    "versioncmp": {
                        "version1": version1,
                        "version2": version2,
                        "result": match order {
                            Ordering::Less => "older",
                            Ordering::Equal => "same",
                            Ordering::Greater => "newer",
                        },
                    }
                }));
            } else {
                match order {
                    Ordering::Less => println!("{version1} is older than {version2}"),
                    Ordering::Equal => println!("{version1} matches {version2}"),
                    Ordering::Greater => println!("{version1} is newer than {version2}"),
                }
            }
            return Ok(match order {
                Ordering::Less => ExitCode::from(12),
                Ordering::Equal => ExitCode::SUCCESS,
                Ordering::Greater => ExitCode::from(11),
            });
        }

        Command::TargetOs => {
            let target_os = backend.target_os()?;
            if out.json_mode() {
                out.emit_json(&json!({ "target_os": target_os }));
            } else {
                println!("{target_os}");
            }
        }

        Command::SystemArchitecture => {
            let architecture = backend.system_architecture()?;
            if out.json_mode() {
                out.emit_json(&json!({ "architecture": architecture }));
            } else {
                println!("{architecture}");
            }
        }

        Command::Addlock { spec, kind } => {
            backend.add_lock(&spec, kind)?;
            if out.json_mode() {
                out.emit_json(&json!({ "added": spec, "kind": kind }));
            } else {
                out.note(format!("Lock added: {} ({})", spec, kind));
            }
        }

        Command::Removelock { spec, kind } => {
            backend.remove_lock(&spec, kind)?;
            if out.json_mode() {
                out.emit_json(&json!({ "removed": spec, "kind": kind }));
            } else {
                out.note(format!("Lock removed: {} ({})", spec, kind));
            }
        }

        Command::SelfUpdate { .. } | Command::Completions { .. } | Command::Man => {
            unreachable!("handled before backend creation")
        }
    }

    Ok(ExitCode::SUCCESS)
}

/// Refresh enabled repositories with autorefresh before a transaction.
/// Failures are warnings; planning continues with the cached metadata.
fn auto_refresh(backend: &dyn Backend, out: &mut Printer) -> Result<()> {
    let repos = backend.repos()?;
    let aliases: Vec<String> = repos
        .into_iter()
        .filter(|repo| repo.enabled && repo.autorefresh)
        .map(|repo| repo.alias)
        .collect();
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

struct ApplyOptions {
    dry_run: bool,
    download_only: bool,
    download_mode: DownloadMode,
    yes: bool,
    non_interactive: bool,
    no_refresh: bool,
    auto_agree_with_licenses: bool,
    auto_agree_with_product_licenses: bool,
}

fn apply(
    backend: &dyn Backend,
    out: &mut Printer,
    request: PlanRequest,
    options: ApplyOptions,
) -> Result<()> {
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
        )
    {
        auto_refresh(backend, out)?;
    }

    let allow_prompt = !out.json_mode() && !yes && std::io::stdin().is_terminal();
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
            return Ok(());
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
        return Ok(());
    }

    let interactive_prompt = !dry_run
        && !download_only
        && !yes
        && !non_interactive
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();
    out.plan(&plan, interactive_prompt);

    if plan.is_empty() {
        return Ok(());
    }

    if dry_run {
        out.note("Dry run: no changes made.");
        return Ok(());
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
        return Ok(());
    }

    if !download_only && !yes && !out.confirm_plan(&plan)? {
        out.note("Aborted.");
        return Ok(());
    }

    if interactive
        && !out.confirm_licenses(
            &plan.licenses,
            auto_agree_with_licenses,
            auto_agree_with_product_licenses,
        )?
    {
        out.note("Aborted.");
        return Ok(());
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
    Ok(())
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
