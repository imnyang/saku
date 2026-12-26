use std::io::IsTerminal;
use std::process::ExitCode;

use serde_json::json;

use super::Ctx;
use super::repo::apply_repo_filter;
use super::suggest::{format_suggestions, suggest_similar};
use crate::backend::{Backend, DownloadMode, PackageFilter, PackageKind, Patch, SearchOptions};
use crate::cli::Command;
use crate::error::Result;
use crate::output::{Printer, SearchPick, pick_search_results};

fn suggest_packages_for_query(
    backend: &dyn Backend,
    out: &Printer,
    query: &str,
    kind: PackageKind,
) {
    if out.json_mode() || out.xml_mode() || out.quiet() || query.trim().len() < 2 {
        return;
    }
    let filter = PackageFilter {
        kind,
        ..PackageFilter::default()
    };
    let Ok(all_packages) = backend.packages(&filter) else {
        return;
    };
    let suggestions = suggest_similar(query, all_packages.iter().map(|pkg| pkg.name.as_str()), 3);
    if let Some(hint) = format_suggestions(&suggestions) {
        out.note(hint);
    }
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

fn json_packages_is_empty(raw: &str) -> bool {
    // The libzypp bridge uses a compact writer, so empty results have this
    // exact shape. Fall back to a full parse for any other formatting.
    if let Some(rest) = raw.trim().strip_prefix("{\"packages\":[") {
        return rest.starts_with(']');
    }
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|value| {
            value
                .get("packages")
                .and_then(serde_json::Value::as_array)
                .map(Vec::is_empty)
        })
        .unwrap_or(false)
}

fn show_info(
    backend: &dyn Backend,
    out: &Printer,
    specs: &[String],
    kind: PackageKind,
    match_substrings: bool,
) -> Result<ExitCode> {
    if let Some(raw) = backend.info_json(specs, kind, match_substrings)? {
        let empty = json_packages_is_empty(&raw);
        out.package_details_json(&raw)?;
        if empty {
            if backend.ignore_unknown() {
                out.line("No matching items found.");
                return Ok(ExitCode::SUCCESS);
            }
            return Ok(ExitCode::from(104));
        }
        return Ok(ExitCode::SUCCESS);
    }
    let packages = backend.info(specs, kind, match_substrings)?;
    if packages.is_empty() {
        if backend.ignore_unknown() {
            out.line("No matching items found.");
            return Ok(ExitCode::SUCCESS);
        }
        return Ok(ExitCode::from(104));
    }
    out.package_details(&packages);
    Ok(ExitCode::SUCCESS)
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

pub(super) fn dispatch(ctx: &mut Ctx<'_>, command: Command) -> Result<ExitCode> {
    match command {
        Command::Search {
            query,
            installed_only,
            not_installed_only,
            search_descriptions,
            match_exact,
            match_substrings: _,
            case_sensitive,
            file_list,
            interactive,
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
            if interactive
                && !ctx.out.json_mode()
                && !ctx.out.xml_mode()
                && std::io::stdin().is_terminal()
                && std::io::stderr().is_terminal()
            {
                let mut packages = ctx.backend.search(&query, kind, &options)?;
                if not_installed_only {
                    packages.retain(|package| !package.is_installed());
                }
                if packages.is_empty() {
                    suggest_packages_for_query(ctx.backend, ctx.out, &query, kind);
                    if !ctx.backend.ignore_unknown() {
                        return Ok(ExitCode::from(104));
                    }
                    return Ok(ExitCode::SUCCESS);
                }
                match pick_search_results(ctx.out, &packages)? {
                    SearchPick::Cancel => return Ok(ExitCode::SUCCESS),
                    SearchPick::Info(name) => {
                        return show_info(ctx.backend, ctx.out, &[name], kind, false);
                    }
                    SearchPick::Install(names) => {
                        return super::transaction::dispatch(
                            ctx,
                            Command::Install {
                                specs: names,
                                from: Vec::new(),
                                dry_run: false,
                                download_only: false,
                                download_mode: DownloadMode::Default,
                                force: false,
                                no_recommends: false,
                                recommends: false,
                                oldpackage: false,
                                force_resolution: false,
                                replace_files: false,
                                allow_vendor_change: false,
                                allow_unsigned_rpm: false,
                                yes: false,
                                kind,
                            },
                        );
                    }
                }
            }
            let empty;
            let highlight = Some((query.as_str(), case_sensitive));
            if !not_installed_only
                && let Some(raw) = ctx.backend.search_json(&query, kind, &options)?
            {
                empty = json_packages_is_empty(&raw);
                ctx.out.packages_json_with_highlight(&raw, highlight)?;
            } else {
                let mut packages = ctx.backend.search(&query, kind, &options)?;
                if not_installed_only {
                    packages.retain(|package| !package.is_installed());
                }
                empty = packages.is_empty();
                ctx.out.packages_with_highlight(&packages, highlight);
            }
            if empty {
                suggest_packages_for_query(ctx.backend, ctx.out, &query, kind);
                if !ctx.backend.ignore_unknown() {
                    return Ok(ExitCode::from(104));
                }
            }
        }

        Command::Info {
            specs,
            match_substrings,
            kind,
        } => {
            return show_info(ctx.backend, ctx.out, &specs, kind, match_substrings);
        }

        Command::PatchInfo { specs } => {
            return show_info(ctx.backend, ctx.out, &specs, PackageKind::Patch, false);
        }

        Command::PatternInfo { specs } => {
            return show_info(ctx.backend, ctx.out, &specs, PackageKind::Pattern, false);
        }

        Command::ProductInfo { specs } => {
            return show_info(ctx.backend, ctx.out, &specs, PackageKind::Product, false);
        }

        Command::WhatProvides { capabilities, kind } => {
            let empty;
            if let Some(raw) = ctx.backend.what_provides_json(&capabilities, kind)? {
                empty = json_packages_is_empty(&raw);
                ctx.out.packages_json(&raw)?;
            } else {
                let packages = ctx.backend.what_provides(&capabilities, kind)?;
                empty = packages.is_empty();
                ctx.out.packages(&packages);
            }
            if empty && !ctx.backend.ignore_unknown() {
                return Ok(ExitCode::from(104));
            }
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
            show_packages(ctx.backend, ctx.out, &filter)?;
        }

        Command::ListUpdates { all, kind } => {
            let filter = PackageFilter {
                installed_only: false,
                available_only: false,
                updates_only: true,
                all_updates: all,
                kind,
            };
            if let Some(raw) = ctx.backend.packages_json(&filter)? {
                ctx.out.list_updates_json(&raw)?;
            } else {
                let packages = ctx.backend.packages(&filter)?;
                ctx.out.list_updates(&packages);
            }
        }

        Command::Patterns {
            installed_only,
            not_installed_only,
            repos,
        } => {
            apply_repo_filter(ctx.backend, &repos)?;
            let filter = PackageFilter {
                installed_only,
                available_only: not_installed_only,
                updates_only: false,
                all_updates: false,
                kind: PackageKind::Pattern,
            };
            show_packages(ctx.backend, ctx.out, &filter)?;
        }

        Command::Products {
            installed_only,
            not_installed_only,
            repos,
        } => {
            apply_repo_filter(ctx.backend, &repos)?;
            let filter = PackageFilter {
                installed_only,
                available_only: not_installed_only,
                updates_only: false,
                all_updates: false,
                kind: PackageKind::Product,
            };
            show_packages(ctx.backend, ctx.out, &filter)?;
        }

        Command::Patches {
            repos,
            category,
            bugzilla,
        } => {
            apply_repo_filter(ctx.backend, &repos)?;
            if category.is_none()
                && bugzilla.is_none()
                && ctx.out.json_mode()
                && let Some(raw) = ctx.backend.patches_json()?
            {
                ctx.out.emit_raw_json(&raw)?;
                return Ok(ExitCode::SUCCESS);
            }
            let mut patches = ctx.backend.patches()?;
            filter_patches(&mut patches, category.as_deref(), bugzilla.as_deref());
            ctx.out.patches(&patches);
        }

        Command::PatchCheck { with_optional, .. } => {
            let patches = ctx.backend.patches()?;
            let needed: Vec<_> = patches
                .iter()
                .filter(|patch| patch.needed && (with_optional || patch.category != "optional"))
                .collect();
            let security = needed
                .iter()
                .filter(|patch| patch.category == "security")
                .count();
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({
                    "patch_check": {
                        "needed": needed.len(),
                        "security": security,
                    }
                }));
            } else {
                ctx.out.xml_patch_check(needed.len(), security);
                ctx.out.line(format!(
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
                && ctx.out.json_mode()
                && let Some(raw) = ctx.backend.patches_json()?
            {
                ctx.out.emit_raw_json(&raw)?;
                return Ok(ExitCode::SUCCESS);
            }
            let mut patches = ctx.backend.patches()?;
            filter_patches(&mut patches, category.as_deref(), bugzilla.as_deref());
            if !all {
                patches.retain(|patch| patch.needed);
            }
            ctx.out.patches(&patches);
        }

        _ => unreachable!("query dispatch received unexpected command"),
    }
    Ok(ExitCode::SUCCESS)
}
