//! zypper-style XML output helpers.
//!
//! XML mode writes a single `<stream>` document to stdout. Progress, colors
//! and prose diagnostics are suppressed (diagnostics go to stderr), and every
//! dynamic value is escaped before it is placed in an attribute or element.

use std::borrow::Cow;
use std::fmt::Write as _;

use crate::backend::{
    CleanReport, CommitReport, Package, PackageKind, PackageLicense, Patch, PlanAction,
    PlanActionKind, ProcessInfo, RefreshReport, Repo, Service, TransactionPlan,
};
use crate::output::LocaleRow;

/// Escape text for use in XML attributes and element content.
///
/// The escaping matches libzypp's `xml::escape`: quotes and markup characters
/// are escaped, non-ASCII UTF-8 is preserved, and XML 1.0-invalid control
/// characters are replaced with `?`.
pub fn escape(value: &str) -> Cow<'_, str> {
    if value
        .chars()
        .all(|ch| !matches!(ch, '<' | '>' | '&' | '"' | '\'' | '\r') && valid_xml_char(ch))
    {
        return Cow::Borrowed(value);
    }

    let mut out = String::with_capacity(value.len() + 16);
    for ch in value.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' | '\r' | '\t' => out.push(ch),
            ch if valid_xml_char(ch) => out.push(ch),
            _ => out.push('?'),
        }
    }
    Cow::Owned(out)
}

fn valid_xml_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

struct Xml {
    buf: String,
}

impl Xml {
    fn new() -> Self {
        Self { buf: String::new() }
    }

    fn open(&mut self, name: &str) {
        self.buf.push('<');
        self.buf.push_str(name);
    }

    fn attr(&mut self, name: &str, value: &str) {
        let _ = write!(self.buf, " {}=\"{}\"", name, escape(value));
    }

    fn attr_number(&mut self, name: &str, value: impl std::fmt::Display) {
        self.attr(name, &value.to_string());
    }

    fn attr_bool(&mut self, name: &str, value: bool) {
        self.attr(name, if value { "1" } else { "0" });
    }

    fn open_end(&mut self) {
        self.buf.push_str(">\n");
    }

    fn empty(&mut self) {
        self.buf.push_str("/>\n");
    }

    fn close(&mut self, name: &str) {
        let _ = writeln!(self.buf, "</{name}>");
    }

    fn text(&mut self, value: &str) {
        self.buf.push_str(&escape(value));
    }

    fn element(&mut self, name: &str, value: &str) {
        self.open(name);
        if value.is_empty() {
            self.empty();
        } else {
            self.buf.push('>');
            self.text(value);
            let _ = writeln!(self.buf, "</{name}>");
        }
    }

    fn message(&mut self, kind: &str, value: &str) {
        self.open("message");
        self.attr("type", kind);
        self.open_end();
        self.text(value);
        self.buf.push('\n');
        self.close("message");
    }

    fn into_string(self) -> String {
        self.buf
    }
}

fn split_edition(edition: &str) -> (&str, &str, &str) {
    let (epoch, rest) = match edition.split_once(':') {
        Some((epoch, rest)) if !epoch.is_empty() && epoch.chars().all(|ch| ch.is_ascii_digit()) => {
            (epoch, rest)
        }
        _ => ("0", edition),
    };
    match rest.rsplit_once('-') {
        Some((version, release)) if !version.is_empty() && !release.is_empty() => {
            (epoch, version, release)
        }
        _ => (epoch, rest, ""),
    }
}

fn package_status(package: &Package) -> &'static str {
    match &package.installed_version {
        None => "not-installed",
        Some(version) if version == &package.version => "installed",
        Some(_) => "other-version",
    }
}

fn write_solvable(x: &mut Xml, package: &Package, include_old: bool) {
    x.open("solvable");
    x.attr("status", package_status(package));
    x.attr("kind", package.kind.as_str());
    x.attr("name", &package.name);
    x.attr("edition", &package.version);
    if include_old
        && let Some(installed) = &package.installed_version
        && installed != &package.version
    {
        x.attr("edition-old", installed);
    }
    x.attr("arch", &package.arch);
    x.attr("repository", &package.repo);
    if !package.summary.is_empty() {
        x.attr("summary", &package.summary);
    }
    x.empty();
}

pub fn repos(repos: &[Repo]) -> String {
    let mut x = Xml::new();
    x.open("repo-list");
    x.open_end();
    for repo in repos {
        write_repo(&mut x, repo);
    }
    x.close("repo-list");
    x.into_string()
}

fn write_repo(x: &mut Xml, repo: &Repo) {
    x.open("repo");
    x.attr("alias", &repo.alias);
    x.attr("name", &repo.name);
    x.attr_number("priority", repo.priority);
    x.attr_bool("enabled", repo.enabled);
    x.attr_bool("autorefresh", repo.autorefresh);
    x.attr_bool("gpgcheck", repo.gpg_check);
    x.attr_bool("repo_gpgcheck", false);
    x.attr_bool("pkg_gpgcheck", repo.gpg_check);
    if let Some(gpgkey) = &repo.gpgkey {
        x.attr("gpgkey", gpgkey);
    }
    if repo.url.is_empty() {
        x.empty();
        return;
    }
    x.open_end();
    x.element("url", &repo.url);
    x.close("repo");
}

pub fn search_result(packages: &[Package]) -> String {
    let mut x = Xml::new();
    x.open("search-result");
    x.attr("version", "0.0");
    x.open_end();
    x.open("solvable-list");
    x.open_end();
    for package in packages {
        write_solvable(&mut x, package, false);
    }
    x.close("solvable-list");
    x.close("search-result");
    x.into_string()
}

pub fn patterns(packages: &[Package]) -> String {
    let mut x = Xml::new();
    x.open("pattern-list");
    x.open_end();
    for package in packages {
        write_named_resource(&mut x, "pattern", package, true);
    }
    x.close("pattern-list");
    x.into_string()
}

pub fn products(packages: &[Package]) -> String {
    let mut x = Xml::new();
    x.open("product-list");
    x.open_end();
    for package in packages {
        write_named_resource(&mut x, "product", package, false);
    }
    x.close("product-list");
    x.into_string()
}

fn write_named_resource(x: &mut Xml, tag: &str, package: &Package, pattern: bool) {
    let (epoch, version, release) = split_edition(&package.version);
    x.open(tag);
    x.attr("name", &package.name);
    x.attr("version", version);
    x.attr("release", release);
    x.attr("epoch", epoch);
    x.attr("arch", &package.arch);
    x.attr("summary", &package.summary);
    x.attr("repo", &package.repo);
    x.attr_bool("installed", package.is_installed());
    if pattern {
        x.attr_bool("uservisible", true);
    }
    x.empty();
}

pub fn details(packages: &[Package]) -> String {
    let mut x = Xml::new();
    for package in packages {
        if package.kind == PackageKind::Product {
            write_named_resource(&mut x, "product", package, false);
            continue;
        }
        let status = match &package.installed_version {
            None => "not-installed",
            Some(version) if version == &package.version => "up-to-date",
            Some(_) => "out-of-date",
        };
        x.open("selectable-info");
        x.attr_bool("installed", package.is_installed());
        x.attr("status", status);
        x.open_end();
        write_solvable(&mut x, package, true);
        x.close("selectable-info");
    }
    x.into_string()
}

pub fn updates(packages: &[Package]) -> String {
    let mut x = Xml::new();
    x.open("update-status");
    x.attr("version", "0.6");
    x.open_end();
    x.open("update-list");
    x.open_end();
    for package in packages {
        x.open("update");
        x.attr("kind", package.kind.as_str());
        x.attr("name", &package.name);
        x.attr("edition", &package.version);
        if let Some(installed) = &package.installed_version
            && installed != &package.version
        {
            x.attr("edition-old", installed);
        }
        x.attr("arch", &package.arch);
        x.open_end();
        x.element("summary", &package.summary);
        if !package.repo.is_empty() {
            x.open("source");
            x.attr("alias", &package.repo);
            x.empty();
        }
        x.close("update");
    }
    x.close("update-list");
    x.close("update-status");
    x.into_string()
}

pub fn patch_updates(patches: &[Patch]) -> String {
    let mut x = Xml::new();
    x.open("update-status");
    x.attr("version", "0.6");
    x.open_end();
    x.open("update-list");
    x.open_end();
    for patch in patches {
        let status = if patch.status.is_empty() {
            if patch.needed {
                "needed"
            } else if patch.installed {
                "applied"
            } else {
                "not-needed"
            }
        } else {
            &patch.status
        };
        x.open("update");
        x.attr("kind", "patch");
        x.attr("name", &patch.name);
        x.attr("edition", &patch.version);
        x.attr("arch", &patch.arch);
        x.attr("status", status);
        x.attr("category", &patch.category);
        x.attr("severity", &patch.severity);
        x.attr_bool("pkgmanager", false);
        x.attr_bool("restart", patch.reboot_required);
        x.attr_bool("interactive", patch.reboot_required);
        x.open_end();
        x.element("summary", &patch.summary);
        if !patch.repo.is_empty() {
            x.open("source");
            x.attr("alias", &patch.repo);
            x.empty();
        }
        if !patch.references.is_empty() {
            x.open("issue-list");
            x.open_end();
            for reference in &patch.references {
                x.open("issue");
                x.attr("type", &reference.kind);
                x.attr("id", &reference.id);
                x.open_end();
                x.element("title", &reference.title);
                x.element("href", &reference.href);
                x.close("issue");
            }
            x.close("issue-list");
        }
        x.close("update");
    }
    x.close("update-list");
    x.close("update-status");
    x.into_string()
}

pub fn refresh_report(report: &RefreshReport) -> String {
    let mut x = Xml::new();
    // zypper reports downloaded raw metadata through a `raw-refresh`
    // progress element; tools such as Ansible's zypper module use it to tell
    // whether `update_cache` changed anything.
    for repo in &report.repos {
        if repo.updated && repo.error.is_none() {
            let label = format!("Retrieving repository '{}' metadata", repo.alias);
            x.open("progress");
            x.attr("id", "raw-refresh");
            x.attr("name", &label);
            x.attr_number("value", 0);
            x.empty();
            x.open("progress");
            x.attr("id", "raw-refresh");
            x.attr("name", &label);
            x.attr("done", "1");
            x.empty();
        }
    }
    x.open("refresh-report");
    x.open_end();
    for repo in &report.repos {
        x.open("repo");
        x.attr("alias", &repo.alias);
        x.attr_number("packages", repo.packages);
        x.attr_number("updated-packages", repo.updated_packages);
        x.attr_bool("updated", repo.updated);
        if let Some(error) = &repo.error {
            x.attr("error", error);
        }
        x.empty();
    }
    x.close("refresh-report");
    x.into_string()
}

pub fn clean(report: &CleanReport) -> String {
    let mut x = Xml::new();
    x.open("clean");
    x.attr_number("freed-bytes", report.freed_bytes);
    x.empty();
    x.into_string()
}

pub fn locks(locks: &[String]) -> String {
    let mut x = Xml::new();
    x.open("locks");
    x.attr_number("size", locks.len());
    x.open_end();
    for (index, lock) in locks.iter().enumerate() {
        let (kind, name) = match lock.split_once(':') {
            Some((kind, name)) if matches!(kind, "package" | "patch" | "pattern" | "product") => {
                (Some(kind), name)
            }
            _ => (None, lock.as_str()),
        };
        x.open("lock");
        x.attr_number("number", index + 1);
        x.open_end();
        x.element("name", name.trim());
        if let Some(kind) = kind {
            x.element("type", kind);
        }
        x.close("lock");
    }
    x.close("locks");
    x.into_string()
}

pub fn licenses(licenses: &[PackageLicense]) -> String {
    let mut x = Xml::new();
    x.open("license-list");
    x.open_end();
    for license in licenses {
        x.open("license");
        x.attr("name", &license.name);
        x.attr("version", &license.version);
        if !license.arch.is_empty() {
            x.attr("arch", &license.arch);
        }
        x.open_end();
        x.element(
            "text",
            if license.license.is_empty() {
                "-"
            } else {
                &license.license
            },
        );
        x.element(
            "eula",
            if license.eula.is_empty() {
                "-"
            } else {
                &license.eula
            },
        );
        x.close("license");
    }
    x.close("license-list");
    x.into_string()
}

pub fn locales(locales: &[LocaleRow]) -> String {
    let mut x = Xml::new();
    x.open("locale-list");
    x.open_end();
    for locale in locales {
        x.open("locale");
        x.attr("code", &locale.code);
        x.attr_bool("requested", locale.requested);
        if locale.packages.is_empty() {
            x.empty();
            continue;
        }
        x.open_end();
        for package in &locale.packages {
            x.element("package", package);
        }
        x.close("locale");
    }
    x.close("locale-list");
    x.into_string()
}

pub fn services(services: &[Service], repos: &[Repo]) -> String {
    let mut x = Xml::new();
    x.open("service-list");
    x.open_end();
    let mut attached_repos = Vec::new();
    for service in services {
        let service_repos: Vec<&Repo> = repos
            .iter()
            .filter(|repo| repo.service.as_deref() == Some(service.alias.as_str()))
            .collect();
        x.open("service");
        x.attr("alias", &service.alias);
        x.attr("name", &service.name);
        x.attr_bool("enabled", service.enabled);
        x.attr_bool("autorefresh", service.autorefresh);
        x.attr("url", &service.url);
        x.attr("type", &service.service_type);
        x.attr_number("ttl_sec", 0);
        if service_repos.is_empty() {
            x.empty();
            continue;
        }
        x.open_end();
        for repo in service_repos {
            attached_repos.push(repo.alias.as_str());
            write_repo(&mut x, repo);
        }
        x.close("service");
    }
    for repo in repos {
        if !attached_repos.contains(&repo.alias.as_str()) {
            write_repo(&mut x, repo);
        }
    }
    x.close("service-list");
    x.into_string()
}

fn process_services(processes: &[ProcessInfo]) -> Vec<String> {
    let mut services: Vec<String> = processes
        .iter()
        .map(|process| process.service.trim())
        .filter(|service| !service.is_empty())
        .map(str::to_string)
        .collect();
    services.sort();
    services.dedup();
    services
}

pub fn ps(
    processes: &[ProcessInfo],
    short: u8,
    print_format: Option<&str>,
    reboot_required: bool,
) -> String {
    let mut x = Xml::new();
    if short >= 3 || print_format.is_some() {
        x.open("ps-services");
        x.attr_bool("reboot-required", reboot_required);
        x.open_end();
        for service in process_services(processes) {
            x.open("service");
            x.attr("name", &service);
            if let Some(format) = print_format {
                x.attr("print", &format.replace("%s", &service));
            }
            x.empty();
        }
        x.close("ps-services");
        return x.into_string();
    }

    let selected: Vec<&ProcessInfo> = if short >= 2 {
        processes
            .iter()
            .filter(|process| !process.service.is_empty())
            .collect()
    } else {
        processes.iter().collect()
    };

    x.open("process-list");
    x.attr_bool("reboot-required", reboot_required);
    if selected.is_empty() {
        x.empty();
        return x.into_string();
    }
    x.open_end();
    for process in selected {
        x.open("process");
        x.attr_number("pid", process.pid);
        x.attr_number("ppid", process.ppid);
        x.attr_number("uid", process.uid);
        x.attr("user", &process.user);
        x.attr("command", &process.command);
        x.attr("service", &process.service);
        if process.files.is_empty() && process.packages.is_empty() {
            x.empty();
            continue;
        }
        x.open_end();
        for file in &process.files {
            x.open("file");
            x.attr("path", &file.path);
            x.attr_bool("deleted", file.deleted);
            if let Some(package) = &file.package {
                x.attr("package", package);
            }
            x.empty();
        }
        for package in &process.packages {
            x.element("package", package);
        }
        x.close("process");
    }
    x.close("process-list");
    x.into_string()
}

pub fn needs_rebooting(reboot_required: bool) -> String {
    let mut x = Xml::new();
    x.open("needs-rebooting");
    x.attr_bool("reboot-required", reboot_required);
    x.empty();
    x.into_string()
}

pub fn patch_check(needed: usize, security: usize) -> String {
    let mut x = Xml::new();
    x.open("patch-check");
    x.attr_number("needed", needed);
    x.attr_number("security", security);
    x.empty();
    x.into_string()
}

pub fn cleanlocks(removed: usize) -> String {
    let mut x = Xml::new();
    x.open("cleanlocks");
    x.attr_number("removed", removed);
    x.empty();
    x.into_string()
}

pub fn message(kind: &str, text: &str) -> String {
    let mut x = Xml::new();
    x.message(kind, text);
    x.into_string()
}

pub fn repo_export(count: usize, path: &str) -> String {
    let mut x = Xml::new();
    x.open("repo-export");
    x.attr("path", path);
    x.attr_number("count", count);
    x.empty();
    x.into_string()
}

pub fn download_result(path: &str) -> String {
    let mut x = Xml::new();
    x.open("download-result");
    x.open_end();
    x.open("localfile");
    x.attr("path", path);
    x.empty();
    x.close("download-result");
    x.into_string()
}

pub fn install_summary(plan: &TransactionPlan) -> String {
    let mut x = Xml::new();
    x.open("install-summary");
    x.attr_number("download-size", plan.download_bytes);
    x.attr_number("space-usage-diff", plan.install_bytes);
    x.attr_number("space-usage-installed", plan.install_bytes.max(0) as u64);
    x.attr_number(
        "space-usage-removed",
        plan.install_bytes.saturating_neg().max(0) as u64,
    );
    x.attr_number("packages-to-change", plan.actions.len());
    x.attr_bool("need-restart", false);
    x.attr_bool("need-reboot", false);
    if plan.actions.is_empty() {
        x.empty();
    } else {
        x.open_end();
        write_action_group(&mut x, "to-upgrade", plan, PlanActionKind::Upgrade);
        write_action_group(&mut x, "to-downgrade", plan, PlanActionKind::Downgrade);
        write_action_group(&mut x, "to-install", plan, PlanActionKind::Install);
        write_action_group(&mut x, "to-reinstall", plan, PlanActionKind::Reinstall);
        write_action_group(&mut x, "to-remove", plan, PlanActionKind::Remove);
        x.close("install-summary");
    }
    for warning in &plan.warnings {
        x.message("warning", warning);
    }
    x.into_string()
}

fn write_action_group(x: &mut Xml, tag: &str, plan: &TransactionPlan, kind: PlanActionKind) {
    let actions: Vec<&PlanAction> = plan
        .actions
        .iter()
        .filter(|action| action.kind == kind)
        .collect();
    if actions.is_empty() {
        return;
    }
    x.open(tag);
    x.open_end();
    for action in actions {
        write_plan_action(x, action);
    }
    x.close(tag);
}

fn write_plan_action(x: &mut Xml, action: &PlanAction) {
    x.open("solvable");
    x.attr("type", "package");
    x.attr("name", &action.name);
    let edition = action
        .version_after
        .as_deref()
        .or(action.version_before.as_deref())
        .unwrap_or("");
    x.attr("edition", edition);
    if let Some(before) = &action.version_before
        && let Some(after) = action.version_after.as_deref()
        && after != before
    {
        x.attr("edition-old", before);
    }
    x.attr("arch", &action.arch);
    x.attr("repository", &action.repo);
    x.empty();
}

pub fn commit_summary(report: &CommitReport) -> String {
    let mut x = Xml::new();
    x.open("commit-summary");
    x.attr_number("actions", report.actions);
    x.attr_number("download-size", report.download_bytes);
    x.attr_number("space-usage-diff", report.install_bytes);
    x.attr_bool("need-reboot", report.reboot_required);
    x.empty();
    x.into_string()
}

pub fn versioncmp(version1: &str, version2: &str, result: &str) -> String {
    let mut x = Xml::new();
    x.open("versioncmp");
    x.attr("version1", version1);
    x.attr("version2", version2);
    x.attr("result", result);
    x.empty();
    x.into_string()
}

pub fn key_value(tag: &str, value: &str) -> String {
    let mut x = Xml::new();
    x.open(tag);
    x.attr("value", value);
    x.empty();
    x.into_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::RepoRefresh;

    #[test]
    fn escaping_preserves_unicode_and_filters_xml_invalid_characters() {
        let escaped = escape("a&b<c>d\"e'f é 中文 \u{1}");
        assert_eq!(escaped, "a&amp;b&lt;c&gt;d&quot;e&apos;f é 中文 ?");
        assert_eq!(escape("plain"), "plain");
    }

    #[test]
    fn refresh_report_emits_raw_refresh_progress_only_for_updated_repos() {
        let report = RefreshReport {
            repos: vec![
                RepoRefresh {
                    alias: "repo-oss".into(),
                    packages: 8,
                    updated_packages: 2,
                    updated: true,
                    error: None,
                },
                RepoRefresh {
                    alias: "repo-update".into(),
                    packages: 0,
                    updated_packages: 0,
                    updated: false,
                    error: None,
                },
            ],
        };
        let xml = refresh_report(&report);
        assert!(
            xml.starts_with(
                "<progress id=\"raw-refresh\" name=\"Retrieving repository &apos;repo-oss&apos; metadata\" value=\"0\"/>\n"
            ),
            "{xml}"
        );
        assert!(xml.contains(
            "<progress id=\"raw-refresh\" name=\"Retrieving repository &apos;repo-oss&apos; metadata\" done=\"1\"/>"
        ));
        assert_eq!(xml.matches("id=\"raw-refresh\"").count(), 2);
        assert!(!xml.contains("Retrieving repository &apos;repo-update&apos;"));
        assert!(xml.contains("<refresh-report>"));
        assert!(xml.contains(
            "<repo alias=\"repo-oss\" packages=\"8\" updated-packages=\"2\" updated=\"1\"/>"
        ));
        assert!(xml.contains(
            "<repo alias=\"repo-update\" packages=\"0\" updated-packages=\"0\" updated=\"0\"/>"
        ));
    }

    #[test]
    fn search_result_escapes_package_fields() {
        let package = Package {
            name: "vim&more<x>".into(),
            version: "1.0\"1-2".into(),
            installed_version: None,
            arch: "x86_64".into(),
            repo: "repo'&é".into(),
            summary: "A <b>\"quoted\"</summary> & café".into(),
            kind: PackageKind::Package,
        };
        let xml = search_result(&[package]);
        assert!(xml.contains("name=\"vim&amp;more&lt;x&gt;\""));
        assert!(xml.contains("edition=\"1.0&quot;1-2\""));
        assert!(xml.contains("repository=\"repo&apos;&amp;é\""));
        assert!(
            xml.contains("summary=\"A &lt;b&gt;&quot;quoted&quot;&lt;/summary&gt; &amp; café\"")
        );
    }
}
