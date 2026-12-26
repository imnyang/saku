use serde::Serialize;
use serde_json::json;

use super::helpers::{human_bytes, yes_no};
use super::printer::Printer;
use crate::backend::{CleanReport, PackageLicense, ProcessFile, ProcessInfo, Repo, Service};
use crate::xmlout;

#[derive(Serialize)]
struct LocksOut<'a> {
    locks: &'a [String],
}

#[derive(Debug, Clone, Serialize)]
pub struct LocaleRow {
    pub code: String,
    pub requested: bool,
    pub packages: Vec<String>,
}

impl Printer {
    pub fn clean(&self, report: &CleanReport) {
        if self.xml {
            self.push_xml(xmlout::clean(report));
            return;
        }
        if self.json {
            self.emit_json(&json!({ "clean": report }));
            return;
        }
        if self.quiet {
            return;
        }
        println!("Freed {}.", human_bytes(report.freed_bytes));
    }

    pub fn locks(&self, locks: &[String]) {
        if self.xml {
            self.push_xml(xmlout::locks(locks));
            return;
        }
        if self.json {
            self.emit_json(&LocksOut { locks });
            return;
        }
        if self.quiet {
            return;
        }
        if locks.is_empty() {
            println!("No locks.");
            return;
        }
        for lock in locks {
            println!("{}", lock.replace('\n', " ").trim());
        }
    }

    pub fn ps(
        &self,
        processes: &[ProcessInfo],
        short: u8,
        print_format: Option<&str>,
        reboot_required: bool,
    ) {
        if self.xml {
            self.push_xml(xmlout::ps(processes, short, print_format, reboot_required));
            return;
        }
        if short >= 3 || print_format.is_some() {
            let services = process_services(processes);
            if self.json {
                self.emit_json(&json!({
                    "services": services,
                    "reboot_required": reboot_required,
                }));
                return;
            }
            if self.quiet {
                return;
            }
            for service in &services {
                match print_format {
                    Some(format) => println!("{}", format.replace("%s", service)),
                    None => println!("{service}"),
                }
            }
            return;
        }

        let selected: Vec<&ProcessInfo> = if short >= 2 {
            processes
                .iter()
                .filter(|process| !process.service.is_empty())
                .collect()
        } else {
            processes.iter().collect()
        };

        if self.json {
            self.emit_json(&json!({
                "processes": selected,
                "reboot_required": reboot_required,
            }));
            return;
        }
        if self.quiet {
            return;
        }

        if selected.is_empty() {
            println!("No processes using deleted files found.");
            if reboot_required {
                println!();
                print_reboot_required();
            }
            return;
        }

        println!("The following running processes use deleted files:");
        println!();

        let show_files = short == 0;
        let headers: Vec<&str> = if show_files {
            vec!["PID", "PPID", "UID", "User", "Command", "Service", "Files"]
        } else {
            vec!["PID", "PPID", "UID", "User", "Command", "Service"]
        };

        let mut rows = Vec::new();
        for process in &selected {
            let base = vec![
                process.pid.to_string(),
                process.ppid.to_string(),
                process.uid.to_string(),
                process.user.clone(),
                process.command.clone(),
                process.service.clone(),
            ];
            if !show_files {
                rows.push(base);
                continue;
            }
            let files: Vec<String> = process.files.iter().map(file_label).collect();
            if files.is_empty() {
                let mut row = base;
                row.push(String::new());
                rows.push(row);
            } else {
                for (index, file) in files.into_iter().enumerate() {
                    let mut row = if index == 0 {
                        base.clone()
                    } else {
                        vec![String::new(); 6]
                    };
                    row.push(file);
                    rows.push(row);
                }
            }
        }

        self.print_table(&headers, &rows);
        println!();
        println!("You may wish to restart these processes.");
        println!(
            "See 'man zypper' for information about the meaning of values in the above table."
        );
        if let Some(hint) =
            format_restart_services_hint(selected.iter().map(|process| process.service.as_str()))
        {
            println!();
            println!("{hint}");
        }
        if reboot_required {
            println!();
            print_reboot_required();
        }
    }

    pub fn needs_rebooting(&self, reboot_required: bool) {
        if self.xml {
            self.push_xml(xmlout::needs_rebooting(reboot_required));
            return;
        }
        if self.json {
            self.emit_json(&json!({ "reboot_required": reboot_required }));
            return;
        }
        if self.quiet {
            return;
        }
        if reboot_required {
            print_reboot_required();
        } else {
            println!("No core libraries or services have been updated since the last system boot.");
            println!("Reboot is probably not necessary.");
        }
    }

    pub fn licenses(&self, licenses: &[PackageLicense]) {
        if self.xml {
            self.push_xml(xmlout::licenses(licenses));
            return;
        }
        if self.json {
            self.emit_json(&json!({ "packages": licenses }));
            return;
        }
        if self.quiet {
            return;
        }
        if licenses.is_empty() {
            println!("No installed packages with license information found.");
            return;
        }
        for license in licenses {
            println!("{}-{} (package)", license.name, license.version);
            let text = if license.license.is_empty() {
                "-"
            } else {
                &license.license
            };
            println!("License: {text}");
            if license.eula.is_empty() {
                println!("-");
            } else {
                println!("{}", license.eula);
            }
        }
    }

    pub fn locales(&self, locales: &[LocaleRow]) {
        if self.xml {
            self.push_xml(xmlout::locales(locales));
            return;
        }
        if self.json {
            self.emit_json(&json!({ "locales": locales }));
            return;
        }
        if self.quiet {
            return;
        }
        if locales.is_empty() {
            println!("No locales requested.");
            return;
        }
        let any_packages = locales.iter().any(|locale| !locale.packages.is_empty());
        let mut headers = vec!["Code", "Requested"];
        if any_packages {
            headers.push("Packages");
        }
        let rows: Vec<Vec<String>> = locales
            .iter()
            .map(|locale| {
                let mut row = vec![
                    locale.code.clone(),
                    if locale.requested { "Yes" } else { "No" }.to_string(),
                ];
                if any_packages {
                    row.push(locale.packages.join(", "));
                }
                row
            })
            .collect();
        if self.terse {
            for row in &rows {
                println!("{}", row.join("|"));
            }
            return;
        }
        self.print_table(&headers, &rows);
    }

    pub fn services(
        &self,
        services: &[Service],
        show_uri: bool,
        show_priority: bool,
        show_details: bool,
    ) {
        if self.xml {
            self.push_xml(xmlout::services(services, &[]));
            return;
        }
        if self.json {
            self.emit_json(&json!({ "services": services }));
            return;
        }
        if self.quiet {
            return;
        }
        if services.is_empty() {
            println!("No services defined.");
            return;
        }
        if self.terse {
            for service in services {
                println!(
                    "{}|{}|{}|{}|{}|{}",
                    service.alias,
                    service.name,
                    yes_no(service.enabled),
                    yes_no(service.autorefresh),
                    service.service_type,
                    service.url
                );
            }
            return;
        }
        let mut headers = vec!["#", "Alias", "Name", "Enabled", "Refresh", "Type"];
        if show_uri || show_details {
            headers.push("URI");
        }
        if show_priority {
            headers.push("Priority");
        }
        let rows: Vec<Vec<String>> = services
            .iter()
            .enumerate()
            .map(|(index, service)| {
                let mut row = vec![
                    (index + 1).to_string(),
                    service.alias.clone(),
                    service.name.clone(),
                    yes_no(service.enabled).to_string(),
                    yes_no(service.autorefresh).to_string(),
                    service.service_type.clone(),
                ];
                if show_uri || show_details {
                    row.push(service.url.clone());
                }
                if show_priority {
                    row.push(service.priority.to_string());
                }
                row
            })
            .collect();
        self.print_table(&headers, &rows);
    }

    pub fn services_with_repos(&self, services: &[Service], repos: &[Repo]) {
        if self.xml {
            self.push_xml(xmlout::services(services, repos));
        }
    }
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

fn file_label(file: &ProcessFile) -> String {
    let mut label = file.path.clone();
    if file.deleted {
        label.push_str(" (deleted)");
    }
    if let Some(package) = &file.package {
        label.push_str(&format!(" [{package}]"));
    }
    label
}

fn is_placeholder_service(service: &str) -> bool {
    let trimmed = service.trim();
    trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "-" | "?" | "n/a" | "none" | "unknown"
        )
}

fn format_restart_services_hint<'a>(services: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut names: Vec<String> = services
        .into_iter()
        .map(str::trim)
        .filter(|service| !is_placeholder_service(service))
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "To restart affected services:\n  sudo systemctl restart {}",
        names.join(" ")
    ))
}

fn print_reboot_required() {
    println!("Since the last system boot core libraries or services have been updated.");
    println!("Reboot is suggested to ensure that your system benefits from these updates.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_restart_services_hint_deduped_and_sorted() {
        let hint = format_restart_services_hint(["sshd", "nginx", "sshd", "", "-", "unknown"]);
        assert_eq!(
            hint.as_deref(),
            Some("To restart affected services:\n  sudo systemctl restart nginx sshd")
        );
        assert_eq!(format_restart_services_hint(["", "-", "N/A"]), None);
    }
}
