use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use super::helpers::yes_no;
use super::printer::Printer;
use super::table::{Align, Cell};
use crate::backend::{Package, PackageKind, Patch, Repo};
use crate::error::Result;
use crate::xmlout;

/// Borrowed view of a package list returned by the backend as JSON. Avoids
/// allocating a `String` per field for large result sets.
#[derive(Deserialize)]
struct PackagesDoc<'a> {
    #[serde(borrow)]
    packages: Vec<PackageView<'a>>,
}

#[derive(Deserialize)]
struct PackageView<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(borrow)]
    version: Cow<'a, str>,
    #[serde(borrow)]
    installed_version: Option<Cow<'a, str>>,
    #[serde(borrow)]
    arch: Cow<'a, str>,
    #[serde(borrow)]
    repo: Cow<'a, str>,
    #[serde(borrow)]
    summary: Cow<'a, str>,
    #[serde(default)]
    kind: PackageKind,
}

impl PackageView<'_> {
    fn to_package(&self) -> Package {
        Package {
            name: self.name.to_string(),
            version: self.version.to_string(),
            installed_version: self.installed_version.as_ref().map(ToString::to_string),
            arch: self.arch.to_string(),
            repo: self.repo.to_string(),
            summary: self.summary.to_string(),
            kind: self.kind,
        }
    }
}

struct PackageRow<'a> {
    installed: bool,
    name: &'a str,
    version: &'a str,
    arch: &'a str,
    repo: &'a str,
    summary: &'a str,
}

struct UpdateRow<'a> {
    installed: bool,
    repo: &'a str,
    name: &'a str,
    current: &'a str,
    available: &'a str,
    arch: &'a str,
}

#[derive(Serialize)]
struct PackagesOut<'a> {
    packages: &'a [Package],
}

#[derive(Serialize)]
struct PatchesOut<'a> {
    patches: &'a [Patch],
}

#[derive(Serialize)]
struct ReposOut<'a> {
    repos: &'a [Repo],
}

impl Printer {
    pub fn repos(&self, repos: &[Repo]) {
        if self.xml {
            self.push_xml(xmlout::repos(repos));
            return;
        }
        if self.json {
            self.emit_json(&ReposOut { repos });
            return;
        }
        if self.quiet {
            return;
        }
        if self.terse {
            for repo in repos {
                println!(
                    "{}|{}|{}|{}|{}",
                    repo.alias,
                    yes_no(repo.enabled),
                    yes_no(repo.gpg_check),
                    repo.priority,
                    repo.url
                );
            }
            return;
        }

        let headers = ["Alias", "Enabled", "GPG", "Priority", "URL"];
        let rows: Vec<Vec<String>> = repos
            .iter()
            .map(|repo| {
                vec![
                    repo.alias.clone(),
                    yes_no(repo.enabled),
                    yes_no(repo.gpg_check),
                    repo.priority.to_string(),
                    repo.url.clone(),
                ]
            })
            .collect();
        self.print_table(&headers, &rows);
    }

    pub fn packages(&self, packages: &[Package]) {
        self.packages_with_highlight(packages, None);
    }

    pub fn packages_with_highlight(&self, packages: &[Package], highlight: Option<(&str, bool)>) {
        if self.xml {
            self.push_xml(xmlout::search_result(packages));
            return;
        }
        if self.json {
            self.emit_json(&PackagesOut { packages });
            return;
        }
        if self.quiet {
            return;
        }

        let rows: Vec<PackageRow<'_>> = packages
            .iter()
            .map(|package| PackageRow {
                installed: package.is_installed(),
                name: &package.name,
                version: &package.version,
                arch: &package.arch,
                repo: &package.repo,
                summary: &package.summary,
            })
            .collect();
        self.print_package_rows(&rows, highlight);
    }

    pub fn packages_for_kind(&self, packages: &[Package], kind: PackageKind) {
        if self.xml {
            self.push_xml(match kind {
                PackageKind::Pattern => xmlout::patterns(packages),
                PackageKind::Product => xmlout::products(packages),
                PackageKind::Patch => xmlout::search_result(packages),
                PackageKind::Package => xmlout::search_result(packages),
            });
            return;
        }
        self.packages(packages);
    }

    pub fn packages_for_kind_with_highlight(
        &self,
        packages: &[Package],
        kind: PackageKind,
        highlight: Option<(&str, bool)>,
    ) {
        if self.xml {
            self.push_xml(match kind {
                PackageKind::Pattern => xmlout::patterns(packages),
                PackageKind::Product => xmlout::products(packages),
                PackageKind::Patch => xmlout::search_result(packages),
                PackageKind::Package => xmlout::search_result(packages),
            });
            return;
        }
        self.packages_with_highlight(packages, highlight);
    }

    pub fn list_updates(&self, packages: &[Package]) {
        if self.xml {
            self.push_xml(xmlout::updates(packages));
            return;
        }
        if self.json {
            self.emit_json(&PackagesOut { packages });
            return;
        }
        if self.quiet {
            return;
        }
        let rows: Vec<UpdateRow<'_>> = packages
            .iter()
            .map(|package| UpdateRow {
                installed: package.is_installed(),
                repo: &package.repo,
                name: &package.name,
                current: package.installed_version.as_deref().unwrap_or("-"),
                available: &package.version,
                arch: &package.arch,
            })
            .collect();
        self.print_update_rows(&rows);
    }

    /// Print a `list-updates` table from the backend's JSON response.
    pub fn list_updates_json(&self, raw: &str) -> Result<()> {
        if self.json {
            return self.emit_raw_json(raw);
        }
        if self.xml {
            let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
            let packages: Vec<Package> = doc.packages.iter().map(PackageView::to_package).collect();
            self.push_xml(xmlout::updates(&packages));
            return Ok(());
        }
        if self.quiet {
            return Ok(());
        }
        let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
        let rows: Vec<UpdateRow<'_>> = doc
            .packages
            .iter()
            .map(|package| UpdateRow {
                installed: package.installed_version.is_some(),
                repo: package.repo.as_ref(),
                name: package.name.as_ref(),
                current: package.installed_version.as_deref().unwrap_or("-"),
                available: package.version.as_ref(),
                arch: package.arch.as_ref(),
            })
            .collect();
        self.print_update_rows(&rows);
        Ok(())
    }

    fn print_update_rows(&self, packages: &[UpdateRow<'_>]) {
        if self.quiet {
            return;
        }
        if packages.is_empty() {
            println!("No updates found.");
            return;
        }
        if self.terse {
            for package in packages {
                let status = if package.installed { "v" } else { "-" };
                println!(
                    "{status}|{}|{}|{}|{}|{}",
                    package.repo, package.name, package.current, package.available, package.arch
                );
            }
            return;
        }

        let headers = [
            "S",
            "Repository",
            "Name",
            "Current Version",
            "Available Version",
            "Arch",
        ];
        let header_cells: Vec<Cell> = headers
            .iter()
            .map(|header| Cell::styled(*header, self.bold(header)))
            .collect();
        let mut rows = Vec::with_capacity(packages.len());
        for package in packages {
            let status_plain = if package.installed { "v" } else { " " };
            let status_styled = if package.installed {
                self.yellow(status_plain)
            } else {
                status_plain.to_string()
            };
            rows.push(vec![
                Cell::styled(status_plain, status_styled),
                Cell::styled(package.repo, self.dim(package.repo)),
                Cell::new(package.name),
                Cell::styled(package.current, self.dim(package.current)),
                Cell::styled(package.available, self.green(package.available)),
                Cell::new(package.arch),
            ]);
        }
        let aligns = vec![Align::Left; headers.len()];
        self.print_cells(&header_cells, &rows, &aligns);
    }

    /// Print a package list from the backend's JSON response without
    /// allocating owned strings for every field.
    pub fn packages_json(&self, raw: &str) -> Result<()> {
        self.packages_json_for_kind(raw, PackageKind::Package)
    }

    pub fn packages_json_with_highlight(
        &self,
        raw: &str,
        highlight: Option<(&str, bool)>,
    ) -> Result<()> {
        self.packages_json_for_kind_with_highlight(raw, PackageKind::Package, highlight)
    }

    pub fn packages_json_for_kind(&self, raw: &str, kind: PackageKind) -> Result<()> {
        self.packages_json_for_kind_with_highlight(raw, kind, None)
    }

    pub fn packages_json_for_kind_with_highlight(
        &self,
        raw: &str,
        kind: PackageKind,
        highlight: Option<(&str, bool)>,
    ) -> Result<()> {
        if self.json {
            return self.emit_raw_json(raw);
        }
        if self.xml {
            let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
            let packages: Vec<Package> = doc.packages.iter().map(PackageView::to_package).collect();
            self.push_xml(match kind {
                PackageKind::Pattern => xmlout::patterns(&packages),
                PackageKind::Product => xmlout::products(&packages),
                PackageKind::Patch | PackageKind::Package => xmlout::search_result(&packages),
            });
            return Ok(());
        }
        if self.quiet {
            return Ok(());
        }
        let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
        let rows: Vec<PackageRow<'_>> = doc
            .packages
            .iter()
            .map(|package| PackageRow {
                installed: package.installed_version.is_some(),
                name: package.name.as_ref(),
                version: package.version.as_ref(),
                arch: package.arch.as_ref(),
                repo: package.repo.as_ref(),
                summary: package.summary.as_ref(),
            })
            .collect();
        self.print_package_rows(&rows, highlight);
        Ok(())
    }

    fn print_package_rows(&self, packages: &[PackageRow<'_>], highlight: Option<(&str, bool)>) {
        if self.quiet {
            return;
        }
        if packages.is_empty() {
            println!("No packages found.");
            return;
        }
        if self.terse {
            for package in packages {
                let status = if package.installed { "i" } else { "-" };
                println!(
                    "{status}|{}|{}|{}|{}|{}",
                    package.name, package.version, package.arch, package.repo, package.summary
                );
            }
            return;
        }

        let headers = ["S", "Name", "Version", "Arch", "Repo", "Summary"];
        let header_cells: Vec<Cell> = headers
            .iter()
            .map(|header| Cell::styled(*header, self.bold(header)))
            .collect();
        let mut rows = Vec::with_capacity(packages.len());
        for package in packages {
            let status_plain = if package.installed { "i" } else { " " };
            let status_styled = if package.installed {
                self.green(status_plain)
            } else {
                status_plain.to_string()
            };
            let name = self.highlight_cell(package.name, highlight, Some("1"));
            let repo = self.dim(package.repo);
            let summary = self.highlight_cell(package.summary, highlight, None);
            rows.push(vec![
                Cell::styled(status_plain, status_styled),
                Cell::styled(package.name, name),
                Cell::new(package.version),
                Cell::new(package.arch),
                Cell::styled(package.repo, repo),
                Cell::styled(package.summary, summary),
            ]);
        }
        let aligns = vec![Align::Left; headers.len()];
        self.print_cells(&header_cells, &rows, &aligns);
    }

    fn highlight_cell(
        &self,
        text: &str,
        highlight: Option<(&str, bool)>,
        base: Option<&str>,
    ) -> String {
        let Some((query, case_sensitive)) = highlight.filter(|(query, _)| !query.is_empty()) else {
            return base
                .map(|code| self.paint(code, text))
                .unwrap_or_else(|| text.to_string());
        };
        if !self.color {
            return text.to_string();
        }
        let (haystack, needle) = if case_sensitive {
            (text.to_string(), query.to_string())
        } else {
            (text.to_lowercase(), query.to_lowercase())
        };
        if haystack.len() != text.len() || needle.is_empty() {
            return base
                .map(|code| self.paint(code, text))
                .unwrap_or_else(|| text.to_string());
        }
        let mut out = String::new();
        let mut last = 0usize;
        for (index, matched) in haystack.match_indices(&needle) {
            if index < last {
                continue;
            }
            if !text.is_char_boundary(index) || !text.is_char_boundary(index + matched.len()) {
                return base
                    .map(|code| self.paint(code, text))
                    .unwrap_or_else(|| text.to_string());
            }
            if index > last {
                let segment = &text[last..index];
                out.push_str(&match base {
                    Some(code) => self.paint(code, segment),
                    None => segment.to_string(),
                });
            }
            out.push_str(&self.bold_cyan(&text[index..index + matched.len()]));
            last = index + matched.len();
        }
        if last == 0 {
            return base
                .map(|code| self.paint(code, text))
                .unwrap_or_else(|| text.to_string());
        }
        if last < text.len() {
            let segment = &text[last..];
            out.push_str(&match base {
                Some(code) => self.paint(code, segment),
                None => segment.to_string(),
            });
        }
        out
    }

    pub fn patches(&self, patches: &[Patch]) {
        if self.xml {
            self.push_xml(xmlout::patch_updates(patches));
            return;
        }
        if self.json {
            self.emit_json(&PatchesOut { patches });
            return;
        }
        if self.quiet {
            return;
        }

        if patches.is_empty() {
            println!("No patches found.");
            return;
        }
        if self.terse {
            for patch in patches {
                println!(
                    "{}|{}|{}|{}|{}|{}|{}",
                    patch.repo,
                    patch.name,
                    patch.category,
                    patch.severity,
                    patch.status,
                    patch.version,
                    patch.summary
                );
            }
            return;
        }

        let headers = [
            "Repository",
            "Name",
            "Category",
            "Severity",
            "Status",
            "Version",
            "Summary",
        ];
        let rows: Vec<Vec<String>> = patches
            .iter()
            .map(|patch| {
                vec![
                    patch.repo.clone(),
                    patch.name.clone(),
                    patch.category.clone(),
                    patch.severity.clone(),
                    patch.status.clone(),
                    patch.version.clone(),
                    patch.summary.clone(),
                ]
            })
            .collect();
        self.print_table(&headers, &rows);
    }

    pub fn package_details(&self, packages: &[Package]) {
        if self.xml {
            self.push_xml(xmlout::details(packages));
            return;
        }
        if self.json {
            self.emit_json(&PackagesOut { packages });
            return;
        }
        if self.quiet {
            return;
        }
        if self.terse {
            for package in packages {
                println!(
                    "{}|{}|{}|{}|{}|{}",
                    package.name,
                    package.version,
                    package.arch,
                    package.repo,
                    package.installed_version.is_some(),
                    package.summary
                );
            }
            return;
        }

        for (index, package) in packages.iter().enumerate() {
            if index > 0 {
                println!();
            }
            println!("Information for {}:", package.kind);
            println!("Name:        {}", package.name);
            println!("Version:     {}", package.version);
            println!("Arch:        {}", package.arch);
            println!("Repository:  {}", package.repo);
            match &package.installed_version {
                Some(version) if version == &package.version => {
                    println!("Installed:   Yes");
                }
                Some(version) => {
                    println!("Installed:   Yes ({version})");
                }
                None => println!("Installed:   No"),
            }
            println!("Summary:     {}", package.summary);
        }
    }

    pub fn package_details_json(&self, raw: &str) -> Result<()> {
        if self.json {
            return self.emit_raw_json(raw);
        }
        if self.xml {
            let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
            let packages: Vec<Package> = doc.packages.iter().map(PackageView::to_package).collect();
            self.push_xml(xmlout::details(&packages));
            return Ok(());
        }
        if self.quiet {
            return Ok(());
        }
        if self.terse {
            let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
            for package in &doc.packages {
                println!(
                    "{}|{}|{}|{}|{}|{}",
                    package.name,
                    package.version,
                    package.arch,
                    package.repo,
                    package.installed_version.is_some(),
                    package.summary
                );
            }
            return Ok(());
        }
        let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
        for (index, package) in doc.packages.iter().enumerate() {
            if index > 0 {
                println!();
            }
            println!("Information for {}:", package.kind);
            println!("Name:        {}", package.name);
            println!("Version:     {}", package.version);
            println!("Arch:        {}", package.arch);
            println!("Repository:  {}", package.repo);
            match package.installed_version.as_deref() {
                Some(version) if version == package.version.as_ref() => {
                    println!("Installed:   Yes");
                }
                Some(version) => {
                    println!("Installed:   Yes ({version})");
                }
                None => println!("Installed:   No"),
            }
            println!("Summary:     {}", package.summary);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::OutputOptions;

    fn colored_printer() -> Printer {
        Printer::with_options(
            false,
            0,
            false,
            OutputOptions {
                color: Some(true),
                ..OutputOptions::default()
            },
        )
    }

    #[test]
    fn highlights_search_matches_case_insensitively() {
        let printer = colored_printer();
        let highlighted = printer.highlight_cell("Vim IMproved", Some(("vim", false)), None);
        assert!(
            highlighted.contains("\x1b[1;36mVim\x1b[0m"),
            "{highlighted:?}"
        );
        let highlighted = printer.highlight_cell("Vim IMproved", Some(("IMPROVED", true)), None);
        assert!(highlighted.contains("IMproved"), "{highlighted:?}");
        assert!(!highlighted.contains("\x1b[1;36m"), "{highlighted:?}");

        let plain = printer.highlight_cell("htop", Some(("vim", false)), None);
        assert_eq!(plain, "htop");
        let bold = printer.highlight_cell("htop", None, Some("1"));
        assert_eq!(bold, "\x1b[1mhtop\x1b[0m");
    }
}
