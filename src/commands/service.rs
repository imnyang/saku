use std::process::ExitCode;

use serde_json::json;

use super::Ctx;
use crate::backend::{AddServiceRequest, ModifyServiceRequest, Repo, Service};
use crate::cli::Command;
use crate::error::{Error, Result};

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
            return Err(Error::InvalidArgs(format!("service not found: {spec}")));
        };
        if !aliases.contains(&service.alias) {
            aliases.push(service.alias.clone());
        }
    }
    Ok(aliases)
}

pub(super) fn dispatch(ctx: &mut Ctx<'_>, command: Command) -> Result<ExitCode> {
    match command {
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
            let all_services = ctx.backend.services()?;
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
                services.sort_by(|a, b| a.priority.cmp(&b.priority).then(a.alias.cmp(&b.alias)));
            } else {
                services.sort_by(|a, b| a.alias.cmp(&b.alias));
            }
            if with_repos {
                let selected: std::collections::HashSet<&str> = services
                    .iter()
                    .map(|service| service.alias.as_str())
                    .collect();
                let repos: Vec<Repo> = ctx
                    .backend
                    .repos()?
                    .into_iter()
                    .filter(|repo| {
                        repo.service
                            .as_deref()
                            .is_some_and(|service| selected.contains(service))
                    })
                    .collect();
                if ctx.out.json_mode() {
                    ctx.out
                        .emit_json(&json!({ "services": services, "repos": repos }));
                } else if ctx.out.xml_mode() {
                    ctx.out.services_with_repos(&services, &repos);
                } else {
                    ctx.out.services(&services, uri, priority, show_details);
                    if !repos.is_empty() {
                        ctx.out.line("");
                        ctx.out.repos(&repos);
                    }
                }
            } else if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({ "services": services }));
            } else {
                ctx.out.services(&services, uri, priority, show_details);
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
                return Err(Error::InvalidArgs(
                    "cannot use --enable and --disable together".into(),
                ));
            }
            if refresh && no_service_refresh {
                return Err(Error::InvalidArgs(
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
            let service = ctx.backend.add_service(&request)?;
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({ "service": service }));
            } else {
                ctx.out
                    .xml_message("info", format!("Service '{}' added.", service.alias));
                ctx.out.line(format!("Service '{}' added.", service.alias));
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
                return Err(Error::InvalidArgs(
                    "cannot use --enable and --disable together".into(),
                ));
            }
            let disable_refresh = no_refresh_service || (ctx.no_refresh && !refresh);
            if refresh && disable_refresh {
                return Err(Error::InvalidArgs(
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
                return Err(Error::InvalidArgs("no service changes requested".into()));
            }
            let all_services = ctx.backend.services()?;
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
                let candidates: Vec<String> = all_services
                    .iter()
                    .filter(|service| filter(service))
                    .map(|service| service.alias.clone())
                    .collect();
                if specs.is_empty() {
                    candidates
                } else {
                    let selected = resolve_service_specs(&all_services, &specs)?;
                    selected
                        .into_iter()
                        .filter(|alias| candidates.contains(alias))
                        .collect()
                }
            } else {
                if specs.is_empty() {
                    return Err(Error::InvalidArgs("no service specified".into()));
                }
                resolve_service_specs(&all_services, &specs)?
            };
            if aliases.is_empty() {
                return Err(Error::InvalidArgs("no matching services found".into()));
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
                modified.push(ctx.backend.modify_service(&request)?);
            }
            if ctx.out.json_mode() {
                if modified.len() == 1 {
                    ctx.out.emit_json(&json!({ "service": &modified[0] }));
                } else {
                    ctx.out.emit_json(&json!({ "services": &modified }));
                }
            } else {
                for service in &modified {
                    ctx.out
                        .xml_message("info", format!("Service '{}' modified.", service.alias));
                    ctx.out
                        .line(format!("Service '{}' modified.", service.alias));
                }
            }
        }

        Command::RemoveService {
            service,
            loose_auth: _,
            loose_query: _,
        } => {
            let services = ctx.backend.services()?;
            let alias =
                resolve_service_specs(&services, std::slice::from_ref(&service))?[0].clone();
            ctx.backend.remove_service(&alias)?;
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({ "removed": alias }));
            } else {
                ctx.out
                    .xml_message("info", format!("Service '{alias}' removed."));
                ctx.out.line(format!("Service '{alias}' removed."));
            }
        }

        Command::RefreshServices {
            force,
            with_repos,
            restore_status,
        } => {
            ctx.backend.refresh_services(force, restore_status)?;
            if with_repos {
                let repos = ctx.backend.repos()?;
                let aliases: Vec<String> = repos
                    .iter()
                    .filter(|repo| repo.enabled)
                    .map(|repo| repo.alias.clone())
                    .collect();
                let report = ctx.backend.refresh(&aliases, force, ctx.out)?;
                if ctx.out.json_mode() {
                    ctx.out.emit_json(&json!({
                        "refreshed": true,
                        "refresh": report,
                    }));
                } else {
                    ctx.out.refresh(&report);
                    ctx.out.xml_message("info", "Services refreshed.");
                    ctx.out.line("Services refreshed.");
                }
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
            } else if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({ "refreshed": true }));
            } else {
                ctx.out.xml_message("info", "Services refreshed.");
                ctx.out.line("Services refreshed.");
            }
        }

        _ => unreachable!("service dispatch received unexpected command"),
    }
    Ok(ExitCode::SUCCESS)
}
