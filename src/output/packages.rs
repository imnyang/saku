use std::borrow::Cow;
use std::io::{self, BufWriter, Write};

use serde::{Deserialize, Serialize};

use super::helpers::yes_no;
use super::printer::Printer;
use super::table::{display_cols, write_table_row, write_table_rule};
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
        self.print_package_rows(&rows);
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
        let rows: Vec<Vec<String>> = packages
            .iter()
            .map(|package| {
                vec![
                    if package.installed { "v" } else { " " }.to_string(),
                    package.repo.to_string(),
                    package.name.to_string(),
                    package.current.to_string(),
                    package.available.to_string(),
                    package.arch.to_string(),
                ]
            })
            .collect();
        self.print_table(&headers, &rows);
    }

    /// Print a package list from the backend's JSON response without
    /// allocating owned strings for every field.
    pub fn packages_json(&self, raw: &str) -> Result<()> {
        self.packages_json_for_kind(raw, PackageKind::Package)
    }

    pub fn packages_json_for_kind(&self, raw: &str, kind: PackageKind) -> Result<()> {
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
        self.print_package_rows(&rows);
        Ok(())
    }

    fn print_package_rows(&self, packages: &[PackageRow<'_>]) {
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
        let mut widths: [usize; 6] = [1, 4, 7, 4, 4, 7];
        for package in packages {
            widths[1] = widths[1].max(display_cols(package.name));
            widths[2] = widths[2].max(display_cols(package.version));
            widths[3] = widths[3].max(display_cols(package.arch));
            widths[4] = widths[4].max(display_cols(package.repo));
            widths[5] = widths[5].max(display_cols(package.summary));
        }

        let stdout = io::stdout();
        let mut out = BufWriter::with_capacity(64 * 1024, stdout.lock());
        let _ = write_table_row(&mut out, &headers, &widths, self.table_style);
        let _ = write_table_rule(&mut out, &widths, self.table_style);
        for package in packages {
            let status = if package.installed { "i" } else { " " };
            let cells: [&str; 6] = [
                status,
                package.name,
                package.version,
                package.arch,
                package.repo,
                package.summary,
            ];
            let _ = write_table_row(&mut out, &cells, &widths, self.table_style);
        }
        let _ = out.flush();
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
