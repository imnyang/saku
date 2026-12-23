use std::process::ExitCode;

use serde_json::json;

use super::Ctx;
use super::transaction::{ApplyOptions, ApplyStatus, apply};
use crate::backend::{DownloadMode, PackageKind, PlanActionGroup, PlanRequest};
use crate::cli::Command;
use crate::error::{Error, Result};
use crate::output::LocaleRow;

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

pub(super) fn dispatch(ctx: &mut Ctx<'_>, command: Command) -> Result<ExitCode> {
    match command {
        Command::Locales {
            packages,
            all,
            locales: patterns,
        } => {
            let requested = ctx.backend.requested_locales()?;
            let codes = selected_locale_codes(
                &requested,
                all || !patterns.is_empty(),
                || ctx.backend.available_locales(),
                &patterns,
            )?;
            let locale_packages = if packages && !codes.is_empty() {
                ctx.backend.locale_packages(&codes)?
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
            ctx.out.locales(&rows);
        }

        Command::AddLocale {
            locales,
            no_packages,
            yes,
        } => {
            let mut requested = ctx.backend.requested_locales()?;
            let before = requested.clone();
            for locale in &locales {
                let locale = locale.trim();
                if locale.is_empty() {
                    return Err(Error::InvalidArgs("locale must not be empty".into()));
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
            let mut refresh_skipped = false;
            if !no_packages && !added.is_empty() {
                let locale_packages = ctx.backend.locale_packages(&added)?;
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
                        ctx.backend,
                        ctx.out,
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
                            oldpackage: false,
                            replace_files: false,
                            allow_vendor_change: false,
                        },
                        ApplyOptions {
                            dry_run: false,
                            download_only: false,
                            download_mode: DownloadMode::Default,
                            yes,
                            non_interactive: ctx.non_interactive,
                            no_refresh: ctx.no_refresh,
                            auto_agree_with_licenses: ctx.auto_agree_with_licenses,
                            auto_agree_with_product_licenses: ctx.auto_agree_with_product_licenses,
                        },
                    )?;
                    if outcome.status == ApplyStatus::Aborted {
                        return Ok(ExitCode::SUCCESS);
                    }
                    refresh_skipped = outcome.refresh_skipped;
                }
            }
            ctx.backend.set_requested_locales(&requested)?;
            if ctx.out.json_mode() {
                if !transaction_ran {
                    ctx.out
                        .emit_json(&json!({ "added": added, "locales": requested }));
                }
            } else if ctx.out.xml_mode() {
                if added.is_empty() {
                    ctx.out.xml_message("info", "No locales added.");
                } else {
                    ctx.out
                        .xml_message("info", format!("Added locale(s): {}", added.join(", ")));
                }
            } else if !added.is_empty() {
                ctx.out
                    .line(format!("Added locale(s): {}", added.join(", ")));
            }
            if refresh_skipped {
                return Ok(ExitCode::from(106));
            }
        }

        Command::RemoveLocale {
            locales,
            dry_run,
            no_packages,
            yes,
        } => {
            let requested = ctx.backend.requested_locales()?;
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
                    ctx.out.note("Dry run: no changes made.");
                } else {
                    ctx.backend.set_requested_locales(&remaining)?;
                }
                if ctx.out.json_mode() {
                    ctx.out
                        .emit_json(&json!({ "removed": removed, "locales": remaining }));
                } else if ctx.out.xml_mode() {
                    if dry_run {
                        ctx.out.xml_message("info", "Dry run: no changes made.");
                    } else if removed.is_empty() {
                        ctx.out.xml_message("info", "No locales removed.");
                    } else {
                        ctx.out.xml_message(
                            "info",
                            format!("Removed locale(s): {}", removed.join(", ")),
                        );
                    }
                } else if !removed.is_empty() && !dry_run {
                    ctx.out
                        .line(format!("Removed locale(s): {}", removed.join(", ")));
                }
                return Ok(ExitCode::SUCCESS);
            }

            let specs = if removed.is_empty() {
                Vec::new()
            } else {
                ctx.backend.locale_removal_packages(&removed, &remaining)?
            };
            if !specs.is_empty() || dry_run {
                let outcome = apply(
                    ctx.backend,
                    ctx.out,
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
                        oldpackage: false,
                        replace_files: false,
                        allow_vendor_change: false,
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
                if dry_run || outcome.status == ApplyStatus::Aborted {
                    return Ok(ExitCode::SUCCESS);
                }
                ctx.backend.set_requested_locales(&remaining)?;
                if !ctx.out.json_mode() && !removed.is_empty() {
                    ctx.out
                        .line(format!("Removed locale(s): {}", removed.join(", ")));
                }
                if outcome.refresh_skipped {
                    return Ok(ExitCode::from(106));
                }
                return Ok(ExitCode::SUCCESS);
            }

            ctx.backend.set_requested_locales(&remaining)?;
            if ctx.out.json_mode() {
                ctx.out
                    .emit_json(&json!({ "removed": removed, "locales": remaining }));
            } else if ctx.out.xml_mode() {
                if removed.is_empty() {
                    ctx.out.xml_message("info", "No locales removed.");
                } else {
                    ctx.out
                        .xml_message("info", format!("Removed locale(s): {}", removed.join(", ")));
                }
            } else if !removed.is_empty() {
                ctx.out
                    .line(format!("Removed locale(s): {}", removed.join(", ")));
            }
        }

        _ => unreachable!("locale dispatch received unexpected command"),
    }
    Ok(ExitCode::SUCCESS)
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
