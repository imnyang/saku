use std::process::ExitCode;

use serde_json::json;

use super::Ctx;
use crate::backend::{AddRepoRequest, Backend, CleanRequest, ModifyRepoRequest, Repo};
use crate::cli::Command;
use crate::error::{Error, Result};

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
            return Err(Error::InvalidArgs(format!(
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

pub(super) fn resolve_from_repos(backend: &dyn Backend, specs: &[String]) -> Result<Vec<String>> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    resolve_repo_specs(&backend.repos()?, specs)
}

fn normalize_priority(priority: Option<i32>) -> Result<Option<i32>> {
    match priority {
        Some(value) if value < 1 => Err(Error::InvalidArgs(format!(
            "invalid repository priority {value}: must be 1 or greater"
        ))),
        other => Ok(other),
    }
}

pub(super) fn apply_repo_filter(backend: &dyn Backend, specs: &[String]) -> Result<()> {
    if specs.is_empty() {
        return Ok(());
    }
    let repos = backend.repos()?;
    let aliases = resolve_repo_specs(&repos, specs)?;
    backend.set_repo_filter(&aliases)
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
    let priority = normalize_priority(priority)?;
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
        return Err(Error::InvalidArgs(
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

pub(super) fn dispatch(ctx: &mut Ctx<'_>, command: Command) -> Result<ExitCode> {
    match command {
        Command::Repos { export } => {
            let repos = ctx.backend.repos()?;
            match export {
                Some(path) => {
                    let path = crate::repo_file::export_path(&path)?;
                    std::fs::write(&path, crate::repo_file::to_ini(&repos))?;
                    if ctx.out.json_mode() {
                        ctx.out.emit_json(&json!({
                            "exported": repos.len(),
                            "path": path.display().to_string(),
                        }));
                    } else if ctx.out.xml_mode() {
                        ctx.out
                            .xml_repo_export(repos.len(), &path.display().to_string());
                    } else {
                        ctx.out.note(format!(
                            "{} repositories exported to {}",
                            repos.len(),
                            path.display()
                        ));
                    }
                }
                None => ctx.out.repos(&repos),
            }
            if repos.is_empty() {
                return Ok(ExitCode::from(6));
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
                match ctx.backend.add_repo(request) {
                    Ok(repo) => repos.push(repo),
                    Err(err) => {
                        for repo in &repos {
                            let _ = ctx.backend.remove_repo(&repo.alias);
                        }
                        return Err(err);
                    }
                }
            }
            if ctx.out.json_mode() {
                if repos.len() == 1 {
                    ctx.out.emit_json(&json!({ "repo": &repos[0] }));
                } else {
                    ctx.out.emit_json(&json!({ "repos": &repos }));
                }
            } else {
                if ctx.out.xml_mode() {
                    ctx.out.repos(&repos);
                }
                for repo in &repos {
                    ctx.out.note(format!("Repository '{}' added.", repo.alias));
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
                return Err(Error::InvalidArgs(
                    "cannot use --enable and --disable together".into(),
                ));
            }
            if check && no_check {
                return Err(Error::InvalidArgs(
                    "cannot use --check and --no-check together".into(),
                ));
            }
            let disable_refresh = no_autorefresh || (ctx.no_refresh && !refresh);
            if refresh && disable_refresh {
                return Err(Error::InvalidArgs(
                    "cannot enable and disable automatic refresh together".into(),
                ));
            }
            if keep_packages && no_keep_packages {
                return Err(Error::InvalidArgs(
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
            let priority = normalize_priority(priority)?;

            if name.is_none()
                && enabled.is_none()
                && gpg_check.is_none()
                && priority.is_none()
                && autorefresh.is_none()
                && keeppackages.is_none()
            {
                return Err(Error::InvalidArgs("no repository changes requested".into()));
            }

            let known = ctx.backend.repos()?;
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
                modified.push(ctx.backend.modify_repo(&request)?);
            }

            if ctx.out.json_mode() {
                if modified.len() == 1 {
                    ctx.out.emit_json(&json!({ "repo": &modified[0] }));
                } else {
                    ctx.out.emit_json(&json!({ "repos": &modified }));
                }
            } else {
                if ctx.out.xml_mode() {
                    ctx.out.repos(&modified);
                }
                for repo in &modified {
                    ctx.out
                        .note(format!("Repository '{}' modified.", repo.alias));
                }
            }
        }

        Command::Rmrepo { alias } => {
            ctx.backend.remove_repo(&alias)?;
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({ "removed": alias }));
            } else {
                ctx.out
                    .xml_message("info", format!("Repository '{alias}' removed."));
                ctx.out.note(format!("Repository '{alias}' removed."));
            }
        }

        Command::RenameRepo { repo, new_alias } => {
            let repos = ctx.backend.repos()?;
            let old_alias =
                resolve_repo_specs_impl(&repos, std::slice::from_ref(&repo), false)?[0].clone();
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
            ctx.backend.add_repo(&request)?;
            if let Err(err) = ctx.backend.remove_repo(&old_alias) {
                let _ = ctx.backend.remove_repo(&new_alias);
                return Err(err);
            }
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({
                    "renamed": { "from": old_alias, "to": new_alias }
                }));
            } else {
                ctx.out.xml_message(
                    "info",
                    format!("Repository '{old_alias}' renamed to '{new_alias}'."),
                );
                ctx.out.note(format!(
                    "Repository '{old_alias}' renamed to '{new_alias}'."
                ));
            }
        }

        Command::Refresh { repos, force } => {
            if repos.is_empty() {
                let configured = ctx.backend.repos()?;
                if configured.is_empty() {
                    return Err(Error::NoRepos("no enabled repositories defined".into()));
                }
            }
            let report = ctx.backend.refresh(&repos, force, ctx.out)?;
            if repos.is_empty() && report.repos.is_empty() {
                return Err(Error::NoRepos("no enabled repositories defined".into()));
            }
            ctx.out.refresh(&report);
            let failed = report
                .repos
                .iter()
                .filter(|repo| repo.error.is_some())
                .count();
            if failed > 0 {
                return Err(Error::Zypp(format!(
                    "{failed} of {} repositories could not be refreshed",
                    report.repos.len()
                )));
            }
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
            let report = ctx.backend.clean(&request)?;
            ctx.out.clean(&report);
        }

        _ => unreachable!("repo dispatch received unexpected command"),
    }
    Ok(ExitCode::SUCCESS)
}
