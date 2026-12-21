use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::json;

use crate::backend::{
    AddRepoRequest, AddServiceRequest, Backend, CleanRequest, ConflictResolver, DownloadMode,
    ModifyRepoRequest, ModifyServiceRequest, PackageFilter, PackageKind, Patch, PlanActionGroup,
    PlanRequest, Repo, ResolverProblem, SearchOptions, Service, SourcePackage,
};
use crate::cli::Command;
use crate::error::{Error, Result};
use crate::output::{LocaleRow, Printer};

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

fn service_matches(service: &Service, number: usize, spec: &str) -> bool {
    let spec = spec.trim();
    if spec.is_empty() {
        return false;
    }
    if spec == service.alias || (!service.name.is_empty() && spec == service.name) {
        return true;
    }
    let number_spec = spec.strip_prefix('#').unwrap_or(spec);
    if number_spec
        .parse::<usize>()
        .is_ok_and(|value| value == number)
    {
        return true;
    }
    !service.url.is_empty() && spec.trim_end_matches('/') == service.url.trim_end_matches('/')
}

fn resolve_service_specs(services: &[Service], specs: &[String]) -> Result<Vec<String>> {
    let mut aliases = Vec::new();
    for spec in specs {
        let Some(service) = services
            .iter()
            .enumerate()
            .find(|(index, service)| service_matches(service, index + 1, spec))
            .map(|(_, service)| service)
        else {
            return Err(Error::Backend(format!("service not found: {spec}")));
        };
        if !aliases.contains(&service.alias) {
            aliases.push(service.alias.clone());
        }
    }
    Ok(aliases)
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(star_index) = star {
            pi = star_index + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn locale_matches(pattern: &str, code: &str) -> bool {
    if pattern.contains('*') || pattern.contains('?') {
        wildcard_match(pattern, code)
    } else if pattern.ends_with('_') {
        code.starts_with(pattern)
    } else {
        code == pattern
    }
}

fn selected_locale_codes(
    requested: &[String],
    include_available: bool,
    available: impl FnOnce() -> Result<Vec<String>>,
    patterns: &[String],
) -> Result<Vec<String>> {
    let mut codes = requested.to_vec();
    if include_available {
        for code in available()? {
            if !codes.contains(&code) {
                codes.push(code);
            }
        }
        if !patterns.is_empty() {
            codes.retain(|code| patterns.iter().any(|pattern| locale_matches(pattern, code)));
        }
    }
    codes.sort();
    codes.dedup();
    Ok(codes)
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
        out.packages_json_for_kind(&raw, filter.kind)?;
        return Ok(());
    }
    let packages = backend.packages(filter)?;
    out.packages_for_kind(&packages, filter.kind);
    Ok(())
}

fn show_info(
    backend: &dyn Backend,
    out: &Printer,
    specs: &[String],
    kind: PackageKind,
    match_substrings: bool,
) -> Result<()> {
    if let Some(raw) = backend.info_json(specs, kind, match_substrings)? {
        out.package_details_json(&raw)?;
        if backend.ignore_unknown() {
            let value: serde_json::Value = serde_json::from_str(&raw)?;
            if value["packages"].as_array().is_some_and(Vec::is_empty) {
                out.line("No matching items found.");
            }
        }
        return Ok(());
    }
    let packages = backend.info(specs, kind, match_substrings)?;
    if packages.is_empty() && backend.ignore_unknown() {
        out.line("No matching items found.");
        return Ok(());
    }
    out.package_details(&packages);
    Ok(())
}

fn filter_patches(patches: &mut Vec<Patch>, category: Option<&str>, bugzilla: Option<&str>) {
    if let Some(category) = category {
        patches.retain(|patch| patch.category.eq_ignore_ascii_case(category));
    }
    if let Some(issue) = bugzilla {
        let wanted: Vec<&str> = issue
            .split(',')
            .map(str::trim)
            .map(|value| value.trim_start_matches('#'))
            .filter(|value| !value.is_empty())
            .collect();
        patches.retain(|patch| {
            patch.references.iter().any(|reference| {
                reference.kind.eq_ignore_ascii_case("bugzilla")
                    && (wanted.is_empty()
                        || wanted
                            .iter()
                            .any(|id| *id == reference.id.trim_start_matches('#')))
            })
        });
    }
}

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
                    } else if out.xml_mode() {
                        out.xml_repo_export(repos.len(), &path.display().to_string());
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
                if out.xml_mode() {
                    out.repos(&repos);
                }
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
                if out.xml_mode() {
                    out.repos(&modified);
                }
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
                out.xml_message("info", format!("Repository '{alias}' removed."));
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
                out.xml_message(
                    "info",
                    format!("Repository '{old_alias}' renamed to '{new_alias}'."),
                );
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
            match_exact,
            match_substrings: _,
            case_sensitive,
            file_list,
            kind,
        } => {
            let query = query.join(" ");
            let options = SearchOptions {
                descriptions: search_descriptions,
                installed_only,
                match_exact,
                case_sensitive,
                file_list,
            };
            if !not_installed_only && let Some(raw) = backend.search_json(&query, kind, &options)? {
                out.packages_json(&raw)?;
                return Ok(ExitCode::SUCCESS);
            }
            let mut packages = backend.search(&query, kind, &options)?;
            if not_installed_only {
                packages.retain(|package| !package.is_installed());
            }
            out.packages(&packages);
        }

        Command::Info {
            specs,
            match_substrings,
            kind,
        } => {
            show_info(backend, out, &specs, kind, match_substrings)?;
        }

        Command::PatchInfo { specs } => {
            show_info(backend, out, &specs, PackageKind::Patch, false)?;
        }

        Command::PatternInfo { specs } => {
            show_info(backend, out, &specs, PackageKind::Pattern, false)?;
        }

        Command::ProductInfo { specs } => {
            show_info(backend, out, &specs, PackageKind::Product, false)?;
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
            if let Some(raw) = backend.packages_json(&filter)? {
                out.list_updates_json(&raw)?;
            } else {
                let packages = backend.packages(&filter)?;
                out.list_updates(&packages);
            }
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
                    build_deps_only: false,
                    no_build_deps: false,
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
                    build_deps_only: false,
                    no_build_deps: false,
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
                    build_deps_only: false,
                    no_build_deps: false,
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
                    build_deps_only: false,
                    no_build_deps: false,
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
                    build_deps_only: false,
                    no_build_deps: false,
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

        Command::Patches {
            repos,
            category,
            bugzilla,
        } => {
            apply_repo_filter(backend, &repos)?;
            if category.is_none()
                && bugzilla.is_none()
                && out.json_mode()
                && let Some(raw) = backend.patches_json()?
            {
                out.emit_raw_json(&raw)?;
                return Ok(ExitCode::SUCCESS);
            }
            let mut patches = backend.patches()?;
            filter_patches(&mut patches, category.as_deref(), bugzilla.as_deref());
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
                out.xml_patch_check(needed.len(), security);
                out.line(format!(
                    "{} patches needed ({} security patches)",
                    needed.len(),
                    security
                ));
            }
            if security > 0 {
                return Ok(ExitCode::from(101));
            }
            if !needed.is_empty() {
                return Ok(ExitCode::from(100));
            }
        }

        Command::ListPatches {
            all,
            category,
            bugzilla,
        } => {
            if all
                && category.is_none()
                && bugzilla.is_none()
                && out.json_mode()
                && let Some(raw) = backend.patches_json()?
            {
                out.emit_raw_json(&raw)?;
                return Ok(ExitCode::SUCCESS);
            }
            let mut patches = backend.patches()?;
            filter_patches(&mut patches, category.as_deref(), bugzilla.as_deref());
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
                    build_deps_only: false,
                    no_build_deps: false,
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
            let result = match order {
                Ordering::Less => "older",
                Ordering::Equal => "same",
                Ordering::Greater => "newer",
            };
            if out.json_mode() {
                out.emit_json(&json!({
                    "versioncmp": {
                        "version1": version1,
                        "version2": version2,
                        "result": result,
                    }
                }));
            } else {
                out.xml_versioncmp(&version1, &version2, result);
                match order {
                    Ordering::Less => out.line(format!("{version1} is older than {version2}")),
                    Ordering::Equal => out.line(format!("{version1} matches {version2}")),
                    Ordering::Greater => out.line(format!("{version1} is newer than {version2}")),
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
                out.xml_key_value("target-os", &target_os);
                out.line(target_os);
            }
        }

        Command::SystemArchitecture => {
            let architecture = backend.system_architecture()?;
            if out.json_mode() {
                out.emit_json(&json!({ "architecture": architecture }));
            } else {
                out.xml_key_value("system-architecture", &architecture);
                out.line(architecture);
            }
        }

        Command::Addlock { spec, kind } => {
            backend.add_lock(&spec, kind)?;
            if out.json_mode() {
                out.emit_json(&json!({ "added": spec, "kind": kind }));
            } else {
                out.xml_message("info", format!("Lock added: {} ({})", spec, kind));
                out.note(format!("Lock added: {} ({})", spec, kind));
            }
        }

        Command::Removelock { spec, kind } => {
            backend.remove_lock(&spec, kind)?;
            if out.json_mode() {
                out.emit_json(&json!({ "removed": spec, "kind": kind }));
            } else {
                out.xml_message("info", format!("Lock removed: {} ({})", spec, kind));
                out.note(format!("Lock removed: {} ({})", spec, kind));
            }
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
            let from_repos = resolve_from_repos(backend, &from)?;
            let specs = if all_matches {
                expand_download_matches(backend, &specs, kind, &from_repos)?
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
            let allow_prompt = !out.json_mode()
                && !out.xml_mode()
                && !yes
                && !non_interactive
                && std::io::stdin().is_terminal();
            let plan = {
                let mut conflicts = PromptResolver {
                    out: &mut *out,
                    allowed: allow_prompt,
                };
                backend.resolve(&request, &mut conflicts)?
            };
            let directory_label = directory.display().to_string();
            if dry_run {
                if out.json_mode() {
                    out.emit_json(&json!({
                        "plan": plan,
                        "dry_run": true,
                        "directory": directory_label,
                    }));
                } else {
                    out.plan(&plan, false);
                    if !plan.is_empty() {
                        out.note("Dry run: no changes made.");
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            if plan.is_empty() {
                if out.json_mode() {
                    out.emit_json(&json!({
                        "plan": plan,
                        "result": null,
                        "downloaded": [],
                        "directory": directory_label,
                    }));
                } else {
                    out.plan(&plan, false);
                }
                return Ok(ExitCode::SUCCESS);
            }
            let files = backend.plan_downloads(&plan.id)?;
            if !out.json_mode() {
                out.plan(&plan, false);
            }
            let report = backend.commit(&plan.id, true, DownloadMode::Only, out)?;
            std::fs::create_dir_all(&directory)?;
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
                let name = Path::new(&file.name)
                    .file_name()
                    .map(|name| name.to_os_string())
                    .unwrap_or_else(|| "package.rpm".into());
                let destination = directory.join(name);
                std::fs::copy(&source, &destination)?;
                downloaded.push(destination.display().to_string());
            }
            if out.json_mode() {
                out.emit_json(&json!({
                    "plan": plan,
                    "result": report,
                    "downloaded": downloaded,
                    "directory": directory_label,
                }));
            } else {
                for path in &downloaded {
                    out.xml_download_result(path);
                    out.line(format!("Downloaded {path}"));
                }
            }
        }

        Command::SourceDownload {
            directory,
            delete,
            no_delete,
            status,
        } => {
            if !status && !no_refresh {
                auto_refresh(backend, out)?;
            }
            run_source_download(backend, out, &directory, !no_delete || delete, status)?;
        }

        Command::Licenses => {
            let licenses = backend.licenses()?;
            out.licenses(&licenses);
        }

        Command::Locales {
            packages,
            all,
            locales: patterns,
        } => {
            let requested = backend.requested_locales()?;
            let codes = selected_locale_codes(
                &requested,
                all || !patterns.is_empty(),
                || backend.available_locales(),
                &patterns,
            )?;
            let locale_packages = if packages && !codes.is_empty() {
                backend.locale_packages(&codes)?
            } else {
                Default::default()
            };
            let mut rows = Vec::with_capacity(codes.len());
            for code in codes {
                let mut packages_for_locale: Vec<String> = locale_packages
                    .get(&code)
                    .into_iter()
                    .flatten()
                    .map(|package| package.name.clone())
                    .collect();
                packages_for_locale.sort();
                packages_for_locale.dedup();
                rows.push(LocaleRow {
                    requested: requested.contains(&code),
                    code,
                    packages: packages_for_locale,
                });
            }
            out.locales(&rows);
        }

        Command::AddLocale {
            locales,
            no_packages,
            yes,
        } => {
            let mut requested = backend.requested_locales()?;
            let before = requested.clone();
            for locale in &locales {
                let locale = locale.trim();
                if locale.is_empty() {
                    return Err(Error::Backend("locale must not be empty".into()));
                }
                if !requested.iter().any(|existing| existing == locale) {
                    requested.push(locale.to_string());
                }
            }
            let added: Vec<String> = requested
                .iter()
                .filter(|locale| !before.contains(locale))
                .cloned()
                .collect();
            let mut transaction_ran = false;
            if !no_packages && !added.is_empty() {
                let locale_packages = backend.locale_packages(&added)?;
                let mut specs = Vec::new();
                for locale in &added {
                    for package in locale_packages.get(locale).into_iter().flatten() {
                        if !package.is_installed() && !specs.contains(&package.name) {
                            specs.push(package.name.clone());
                        }
                    }
                }
                if !specs.is_empty() {
                    transaction_ran = true;
                    let outcome = apply(
                        backend,
                        out,
                        PlanRequest {
                            action: PlanActionGroup::Install,
                            specs,
                            force: false,
                            kind: PackageKind::Package,
                            no_recommends: true,
                            clean_deps: false,
                            force_resolution: None,
                            from_repos: Vec::new(),
                            plan_only: false,
                            build_deps_only: false,
                            no_build_deps: false,
                        },
                        ApplyOptions {
                            dry_run: false,
                            download_only: false,
                            download_mode: DownloadMode::Default,
                            yes,
                            non_interactive,
                            no_refresh,
                            auto_agree_with_licenses,
                            auto_agree_with_product_licenses,
                        },
                    )?;
                    if outcome == ApplyOutcome::Aborted {
                        return Ok(ExitCode::SUCCESS);
                    }
                }
            }
            backend.set_requested_locales(&requested)?;
            if out.json_mode() {
                if !transaction_ran {
                    out.emit_json(&json!({ "added": added, "locales": requested }));
                }
            } else if out.xml_mode() {
                if added.is_empty() {
                    out.xml_message("info", "No locales added.");
                } else {
                    out.xml_message("info", format!("Added locale(s): {}", added.join(", ")));
                }
            } else if !added.is_empty() {
                out.line(format!("Added locale(s): {}", added.join(", ")));
            }
        }

        Command::RemoveLocale {
            locales,
            dry_run,
            no_packages,
            yes,
        } => {
            let requested = backend.requested_locales()?;
            let removed: Vec<String> = locales
                .iter()
                .map(|locale| locale.trim().to_string())
                .filter(|locale| !locale.is_empty() && requested.contains(locale))
                .collect();
            let remaining: Vec<String> = requested
                .into_iter()
                .filter(|locale| !removed.contains(locale))
                .collect();

            if no_packages {
                if dry_run {
                    out.note("Dry run: no changes made.");
                } else {
                    backend.set_requested_locales(&remaining)?;
                }
                if out.json_mode() {
                    out.emit_json(&json!({ "removed": removed, "locales": remaining }));
                } else if !removed.is_empty() && !dry_run {
                    out.line(format!("Removed locale(s): {}", removed.join(", ")));
                }
                return Ok(ExitCode::SUCCESS);
            }

            let specs = if removed.is_empty() {
                Vec::new()
            } else {
                backend.locale_removal_packages(&removed, &remaining)?
            };
            if !specs.is_empty() || dry_run {
                let outcome = apply(
                    backend,
                    out,
                    PlanRequest {
                        action: PlanActionGroup::Remove,
                        specs,
                        force: false,
                        kind: PackageKind::Package,
                        no_recommends: false,
                        clean_deps: true,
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
                        non_interactive,
                        no_refresh,
                        auto_agree_with_licenses,
                        auto_agree_with_product_licenses,
                    },
                )?;
                if dry_run || outcome == ApplyOutcome::Aborted {
                    return Ok(ExitCode::SUCCESS);
                }
                backend.set_requested_locales(&remaining)?;
                if !out.json_mode() && !removed.is_empty() {
                    out.line(format!("Removed locale(s): {}", removed.join(", ")));
                }
                return Ok(ExitCode::SUCCESS);
            }

            backend.set_requested_locales(&remaining)?;
            if out.json_mode() {
                out.emit_json(&json!({ "removed": removed, "locales": remaining }));
            } else if out.xml_mode() {
                if removed.is_empty() {
                    out.xml_message("info", "No locales removed.");
                } else {
                    out.xml_message("info", format!("Removed locale(s): {}", removed.join(", ")));
                }
            } else if !removed.is_empty() {
                out.line(format!("Removed locale(s): {}", removed.join(", ")));
            }
        }

        Command::CleanLocks {
            only_duplicates,
            only_empty,
        } => {
            let removed = backend.clean_locks(only_duplicates, only_empty)?;
            if out.json_mode() {
                out.emit_json(&json!({ "cleanlocks": { "removed": removed } }));
            } else {
                out.xml_cleanlocks(removed);
                out.line(format!("Removed {removed} locks."));
            }
        }

        Command::Verify {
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
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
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
                backend,
                out,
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
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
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
                backend,
                out,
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
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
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
                backend,
                out,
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
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::PurgeKernels { dry_run, yes } => {
            apply(
                backend,
                out,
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
                    non_interactive,
                    no_refresh,
                    auto_agree_with_licenses,
                    auto_agree_with_product_licenses,
                },
            )?;
        }

        Command::Shell => unreachable!("handled before backend creation"),

        Command::Services {
            services: specs,
            uri,
            priority,
            show_details,
            with_repos,
            enabled_only,
            sort_by_uri,
            sort_by_name,
            sort_by_priority,
        } => {
            let all_services = backend.services()?;
            let mut services = if specs.is_empty() {
                all_services.clone()
            } else {
                let aliases = resolve_service_specs(&all_services, &specs)?;
                all_services
                    .into_iter()
                    .filter(|service| aliases.contains(&service.alias))
                    .collect()
            };
            if enabled_only {
                services.retain(|service| service.enabled);
            }
            if sort_by_uri {
                services.sort_by(|a, b| a.url.cmp(&b.url));
            } else if sort_by_name {
                services.sort_by(|a, b| a.name.cmp(&b.name));
            } else if sort_by_priority {
                services.sort_by(|a, b| a.alias.cmp(&b.alias));
            } else {
                services.sort_by(|a, b| a.alias.cmp(&b.alias));
            }
            if with_repos {
                let selected: std::collections::HashSet<&str> = services
                    .iter()
                    .map(|service| service.alias.as_str())
                    .collect();
                let repos: Vec<Repo> = backend
                    .repos()?
                    .into_iter()
                    .filter(|repo| {
                        repo.service
                            .as_deref()
                            .is_some_and(|service| selected.contains(service))
                    })
                    .collect();
                if out.json_mode() {
                    out.emit_json(&json!({ "services": services, "repos": repos }));
                } else if out.xml_mode() {
                    out.services_with_repos(&services, &repos);
                } else {
                    out.services(&services, uri, priority, show_details);
                    if !repos.is_empty() {
                        println!();
                        out.repos(&repos);
                    }
                }
            } else if out.json_mode() {
                out.emit_json(&json!({ "services": services }));
            } else {
                out.services(&services, uri, priority, show_details);
            }
        }

        Command::AddService {
            url,
            alias,
            name,
            enable,
            disable,
            refresh,
            no_refresh: no_service_refresh,
            service_type: _,
        } => {
            if enable && disable {
                return Err(Error::Backend(
                    "cannot use --enable and --disable together".into(),
                ));
            }
            if refresh && no_service_refresh {
                return Err(Error::Backend(
                    "cannot use --refresh and --no-refresh together".into(),
                ));
            }
            let request = AddServiceRequest {
                alias,
                url,
                name,
                enabled: !disable,
                autorefresh: refresh && !no_service_refresh,
            };
            let service = backend.add_service(&request)?;
            if out.json_mode() {
                out.emit_json(&json!({ "service": service }));
            } else {
                out.xml_message("info", format!("Service '{}' added.", service.alias));
                out.line(format!("Service '{}' added.", service.alias));
            }
        }

        Command::ModifyService {
            services: specs,
            all,
            name,
            enable,
            disable,
            refresh,
            no_refresh: no_refresh_service,
            local,
            remote,
            medium_type,
            ar_to_enable,
            ar_to_disable,
            rr_to_enable,
            rr_to_disable,
            cl_to_enable,
            cl_to_disable,
        } => {
            if enable && disable {
                return Err(Error::Backend(
                    "cannot use --enable and --disable together".into(),
                ));
            }
            let disable_refresh = no_refresh_service || (no_refresh && !refresh);
            if refresh && disable_refresh {
                return Err(Error::Backend(
                    "cannot use --refresh and --no-refresh together".into(),
                ));
            }
            let enabled = if enable {
                Some(true)
            } else if disable {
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
            let has_ris_changes = !ar_to_enable.is_empty()
                || !ar_to_disable.is_empty()
                || !rr_to_enable.is_empty()
                || !rr_to_disable.is_empty()
                || cl_to_enable
                || cl_to_disable;
            if name.is_none() && enabled.is_none() && autorefresh.is_none() && !has_ris_changes {
                return Err(Error::Backend("no service changes requested".into()));
            }
            let all_services = backend.services()?;
            let filter = |service: &Service| -> bool {
                if let Some(service_type) = &medium_type
                    && !service.service_type.eq_ignore_ascii_case(service_type)
                {
                    return false;
                }
                let is_remote = service.url.starts_with("http://")
                    || service.url.starts_with("https://")
                    || service.url.starts_with("ftp://");
                if remote && !is_remote {
                    return false;
                }
                if local && is_remote {
                    return false;
                }
                true
            };
            let aliases: Vec<String> = if all || local || remote || medium_type.is_some() {
                all_services
                    .iter()
                    .filter(|service| filter(service))
                    .map(|service| service.alias.clone())
                    .collect()
            } else {
                if specs.is_empty() {
                    return Err(Error::Backend("no service specified".into()));
                }
                resolve_service_specs(&all_services, &specs)?
            };
            if aliases.is_empty() {
                return Err(Error::Backend("no matching services found".into()));
            }
            let mut modified = Vec::new();
            for alias in aliases {
                let request = ModifyServiceRequest {
                    alias,
                    name: name.clone(),
                    enabled,
                    autorefresh,
                    ar_to_enable: ar_to_enable.clone(),
                    ar_to_disable: ar_to_disable.clone(),
                    rr_to_enable: rr_to_enable.clone(),
                    rr_to_disable: rr_to_disable.clone(),
                    cl_to_enable,
                    cl_to_disable,
                };
                modified.push(backend.modify_service(&request)?);
            }
            if out.json_mode() {
                if modified.len() == 1 {
                    out.emit_json(&json!({ "service": &modified[0] }));
                } else {
                    out.emit_json(&json!({ "services": &modified }));
                }
            } else {
                for service in &modified {
                    out.xml_message("info", format!("Service '{}' modified.", service.alias));
                    out.line(format!("Service '{}' modified.", service.alias));
                }
            }
        }

        Command::RemoveService {
            service,
            loose_auth: _,
            loose_query: _,
        } => {
            let services = backend.services()?;
            let alias =
                resolve_service_specs(&services, std::slice::from_ref(&service))?[0].clone();
            backend.remove_service(&alias)?;
            if out.json_mode() {
                out.emit_json(&json!({ "removed": alias }));
            } else {
                out.xml_message("info", format!("Service '{alias}' removed."));
                out.line(format!("Service '{alias}' removed."));
            }
        }

        Command::RefreshServices {
            force,
            with_repos,
            restore_status,
        } => {
            backend.refresh_services(force, restore_status)?;
            if with_repos {
                let repos = backend.repos()?;
                let aliases: Vec<String> = repos
                    .iter()
                    .filter(|repo| repo.enabled)
                    .map(|repo| repo.alias.clone())
                    .collect();
                let report = backend.refresh(&aliases, force, out)?;
                if out.json_mode() {
                    out.emit_json(&json!({
                        "refreshed": true,
                        "refresh": report,
                    }));
                } else {
                    out.refresh(&report);
                    out.xml_message("info", "Services refreshed.");
                    out.line("Services refreshed.");
                }
            } else if out.json_mode() {
                out.emit_json(&json!({ "refreshed": true }));
            } else {
                out.xml_message("info", "Services refreshed.");
                out.line("Services refreshed.");
            }
        }

        Command::SelfUpdate { .. }
        | Command::Completions { .. }
        | Command::Man
        | Command::Subcommand => {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApplyOutcome {
    Committed,
    Unchanged,
    Aborted,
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

#[derive(Debug, Clone, serde::Serialize)]
struct SourceDownloadSummary {
    installed_packages: usize,
    required_source_packages: usize,
    available: usize,
    missing: usize,
    superfluous: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
struct SourceDownloadEntry {
    source_package: String,
    name: String,
    version: String,
    arch: String,
    status: String,
    installed_packages: Vec<String>,
    local_file: Option<String>,
    #[serde(skip)]
    source: Option<SourcePackage>,
}

#[derive(Debug, Clone, serde::Serialize)]
struct SourceDownloadReport {
    directory: String,
    status: bool,
    dry_run: bool,
    summary: SourceDownloadSummary,
    packages: Vec<SourceDownloadEntry>,
    downloaded: Vec<String>,
    deleted: Vec<String>,
}

fn source_download_dir(backend: &dyn Backend, directory: &Path) -> PathBuf {
    let root = backend.root();
    if root == Path::new("/") {
        if directory.is_absolute() {
            directory.to_path_buf()
        } else {
            root.join(directory)
        }
    } else {
        let relative = directory.strip_prefix("/").unwrap_or(directory);
        root.join(relative)
    }
}

fn parse_source_longname(longname: &str) -> (String, String, String) {
    let (rest, arch) = if let Some(rest) = longname.strip_suffix(".nosrc") {
        (rest, "nosrc")
    } else if let Some(rest) = longname.strip_suffix(".src") {
        (rest, "src")
    } else {
        (longname, "src")
    };
    match rest.rsplit_once('-') {
        Some((nv, release)) => match nv.rsplit_once('-') {
            Some((name, version)) => (
                name.to_string(),
                format!("{version}-{release}"),
                arch.to_string(),
            ),
            None => (nv.to_string(), release.to_string(), arch.to_string()),
        },
        None => (rest.to_string(), String::new(), arch.to_string()),
    }
}

fn run_source_download(
    backend: &dyn Backend,
    out: &mut Printer,
    directory: &Path,
    delete: bool,
    status_only: bool,
) -> Result<()> {
    let directory = source_download_dir(backend, directory);
    if let Err(err) = std::fs::create_dir_all(&directory) {
        return Err(Error::Backend(format!(
            "Can't create or access download directory '{}': {err}",
            directory.display()
        )));
    }
    if !directory.is_dir() {
        return Err(Error::Backend(format!(
            "Can't create or access download directory '{}'.",
            directory.display()
        )));
    }

    let mut local_files: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(&directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let filename = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = filename.strip_suffix(".rpm") else {
            continue;
        };
        if !(stem.ends_with(".src") || stem.ends_with(".nosrc")) {
            continue;
        }
        local_files.insert(stem.to_string(), filename);
    }

    let required: Vec<SourcePackage> = backend.source_packages()?;
    let installed_packages: usize = required
        .iter()
        .map(|package| package.installed_packages.len())
        .sum();
    let mut entries = Vec::new();
    let mut missing_indices = Vec::new();
    let mut superfluous_indices = Vec::new();

    for source in required {
        let local_file = local_files.remove(&source.longname);
        let status = if local_file.is_some() {
            "ok"
        } else {
            "missing"
        };
        if status == "missing" {
            missing_indices.push(entries.len());
        }
        entries.push(SourceDownloadEntry {
            source_package: source.longname.clone(),
            name: source.name.clone(),
            version: source.version.clone(),
            arch: source.arch.clone(),
            status: status.to_string(),
            installed_packages: source.installed_packages.clone(),
            local_file,
            source: Some(source),
        });
    }
    for (longname, filename) in local_files {
        let (name, version, arch) = parse_source_longname(&longname);
        superfluous_indices.push(entries.len());
        entries.push(SourceDownloadEntry {
            source_package: longname,
            name,
            version,
            arch,
            status: "superfluous".to_string(),
            installed_packages: Vec::new(),
            local_file: Some(filename),
            source: None,
        });
    }

    let summary = SourceDownloadSummary {
        installed_packages,
        required_source_packages: entries
            .iter()
            .filter(|entry| entry.source.is_some())
            .count(),
        available: entries.iter().filter(|entry| entry.status == "ok").count(),
        missing: entries
            .iter()
            .filter(|entry| entry.status == "missing")
            .count(),
        superfluous: entries
            .iter()
            .filter(|entry| entry.status == "superfluous")
            .count(),
    };

    let print_summary = || {
        out.line(format!(
            "Using download directory at '{}'.",
            directory.display()
        ));
        out.line(format!(
            "{:<56}{:>5}",
            "Installed packages:", summary.installed_packages
        ));
        out.line(format!(
            "{:<56}{:>5}",
            "Required source packages:", summary.required_source_packages
        ));
        out.line(format!(
            "[ ] {:<52}{:>5}",
            "Required source packages available in download directory:", summary.available
        ));
        out.line(format!(
            "[-] {:<52}{:>5}",
            "Required source packages to be downloaded:", summary.missing
        ));
        out.line(format!(
            "[+] {:<52}{:>5}",
            "Superfluous source packages in download directory:", summary.superfluous
        ));
    };
    print_summary();

    let mut report = SourceDownloadReport {
        directory: directory.display().to_string(),
        status: status_only,
        dry_run: status_only,
        summary,
        packages: entries,
        downloaded: Vec::new(),
        deleted: Vec::new(),
    };

    if status_only {
        if out.verbose() > 0 {
            let headers = ["#", "Source package", "Installed package"];
            let rows: Vec<Vec<String>> = report
                .packages
                .iter()
                .map(|entry| {
                    let marker = match entry.status.as_str() {
                        "ok" => " ",
                        "missing" => "-",
                        "superfluous" => "+",
                        _ => "?",
                    };
                    let installed = if entry.installed_packages.is_empty() {
                        "-----".to_string()
                    } else {
                        entry.installed_packages.join(", ")
                    };
                    vec![marker.to_string(), entry.source_package.clone(), installed]
                })
                .collect();
            out.table(&headers, &rows);
        } else {
            out.line("Use '--verbose' option for a full list of required source packages.");
        }
        if out.json_mode() {
            out.emit_json(&report);
        }
        return Ok(());
    }

    if delete {
        for index in &superfluous_indices {
            let entry = &report.packages[*index];
            let Some(filename) = &entry.local_file else {
                continue;
            };
            let path = directory.join(filename);
            std::fs::remove_file(&path).map_err(|err| {
                Error::Backend(format!(
                    "Failed to remove source package '{}': {err}",
                    path.display()
                ))
            })?;
            report.deleted.push(path.display().to_string());
        }
    } else if !superfluous_indices.is_empty() {
        out.line("No superfluous source packages to delete. (--no-delete)");
    } else {
        out.line("No superfluous source packages to delete.");
    }

    if missing_indices.is_empty() {
        out.line("No source packages to download.");
    } else {
        out.note("Downloading required source packages...");
        let mut first_error: Option<Error> = None;
        for index in missing_indices {
            let entry = &report.packages[index];
            let Some(source) = &entry.source else {
                continue;
            };
            let destination = directory.join(format!("{}.rpm", source.longname));
            match backend.download_source_package(source, &destination) {
                Ok(()) => {
                    out.line(format!("Downloaded {}", destination.display()));
                    report.downloaded.push(destination.display().to_string());
                }
                Err(err) => {
                    out.note(format!(
                        "warning: Error downloading source package '{}': {err}",
                        source.longname
                    ));
                    if first_error.is_none() {
                        first_error = Some(Error::Backend(format!(
                            "Error downloading source package '{}': {err}",
                            source.longname
                        )));
                    }
                }
            }
        }
        if let Some(err) = first_error {
            return Err(err);
        }
    }

    if out.json_mode() {
        out.emit_json(&report);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn plain_locale_listing_does_not_load_available_locales() {
        let called = Cell::new(false);
        let requested = vec!["de".to_string()];
        let codes = selected_locale_codes(
            &requested,
            false,
            || {
                called.set(true);
                Ok(vec!["en".to_string()])
            },
            &[],
        )
        .unwrap();
        assert_eq!(codes, ["de"]);
        assert!(!called.get());
    }

    #[test]
    fn available_locale_patterns_filter_the_union() {
        let requested = vec!["de".to_string(), "fr".to_string()];
        let codes = selected_locale_codes(
            &requested,
            true,
            || Ok(vec!["en".into(), "en_US".into(), "ja".into()]),
            &["en*".into()],
        )
        .unwrap();
        assert_eq!(codes, ["en", "en_US"]);
    }
}
