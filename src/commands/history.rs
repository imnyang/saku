use serde::Serialize;

use crate::backend::Backend;
use crate::error::{Error, Result};
use crate::output::Printer;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct HistoryEntry {
    pub timestamp: String,
    pub action: String,
    pub name: String,
    pub version: String,
    pub arch: String,
    pub user: String,
    pub repo: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub checksum: String,
}

#[derive(Serialize)]
struct HistoryOut<'a> {
    history: &'a [HistoryEntry],
}

/// Parses libzypp's pipe-delimited `/var/log/zypp/history` content.
pub(crate) fn parse_history(content: &str) -> Vec<HistoryEntry> {
    let mut entries = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() < 3 {
            continue;
        }
        let timestamp = parts[0].trim();
        let action = parts[1].trim();
        if timestamp.is_empty() || action.is_empty() {
            continue;
        }
        entries.push(HistoryEntry {
            timestamp: timestamp.to_string(),
            action: action.to_string(),
            name: parts.get(2).map(|s| s.trim()).unwrap_or("").to_string(),
            version: parts.get(3).map(|s| s.trim()).unwrap_or("").to_string(),
            arch: parts.get(4).map(|s| s.trim()).unwrap_or("").to_string(),
            user: parts.get(5).map(|s| s.trim()).unwrap_or("").to_string(),
            repo: parts.get(6).map(|s| s.trim()).unwrap_or("").to_string(),
            checksum: parts.get(7).map(|s| s.trim()).unwrap_or("").to_string(),
        });
    }
    entries
}

pub(crate) fn filter_history(
    mut entries: Vec<HistoryEntry>,
    limit: usize,
    action: Option<&str>,
    package: Option<&str>,
    reverse: bool,
) -> Vec<HistoryEntry> {
    if let Some(wanted_action) = action {
        let wanted = wanted_action.trim();
        if !wanted.is_empty() {
            entries.retain(|entry| entry.action.eq_ignore_ascii_case(wanted));
        }
    }
    if let Some(wanted_pkg) = package {
        let needle = wanted_pkg.trim().to_lowercase();
        if !needle.is_empty() {
            entries.retain(|entry| entry.name.to_lowercase().contains(&needle));
        }
    }
    if !reverse {
        entries.reverse();
    }
    if limit > 0 && entries.len() > limit {
        entries.truncate(limit);
    }
    entries
}

pub(crate) fn run_history(
    backend: &dyn Backend,
    out: &mut Printer,
    limit: usize,
    action: Option<&str>,
    package: Option<&str>,
    reverse: bool,
) -> Result<()> {
    let path = backend.root().join("var/log/zypp/history");
    let content = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(Error::Privileges(format!(
                "Insufficient privileges to read '{}': {err}",
                path.display()
            )));
        }
        Err(err) => {
            return Err(Error::Backend(format!(
                "Failed to read '{}': {err}",
                path.display()
            )));
        }
    };

    let entries = filter_history(parse_history(&content), limit, action, package, reverse);
    if out.json_mode() {
        out.emit_json(&HistoryOut { history: &entries });
        return Ok(());
    }
    if entries.is_empty() {
        out.line("No matching history entries found.");
        return Ok(());
    }

    let headers = ["Date", "Action", "Package", "Version", "Repo"];
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| {
            vec![
                entry.timestamp.clone(),
                entry.action.clone(),
                entry.name.clone(),
                entry.version.clone(),
                entry.repo.clone(),
            ]
        })
        .collect();
    out.table(&headers, &rows);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# comment line

2026-12-25 10:00:00|install|ripgrep|16.0.0-1.1|x86_64|root@host|repo-oss|abc123
2026-12-25 10:01:00|remove|sl|5.02-1.1|x86_64|root@host||
2026-12-26 09:00:00|install|saku|0.6.4-0|x86_64|root@host|saku|def456
malformed-line
";

    #[test]
    fn parses_zypp_history_and_skips_comments_and_malformed_lines() {
        let entries = parse_history(SAMPLE);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].action, "install");
        assert_eq!(entries[0].name, "ripgrep");
        assert_eq!(entries[0].repo, "repo-oss");
        assert_eq!(entries[1].action, "remove");
        assert_eq!(entries[2].name, "saku");
    }

    #[test]
    fn filters_and_orders_history_entries() {
        let entries = parse_history(SAMPLE);

        let newest = filter_history(entries.clone(), 2, None, None, false);
        assert_eq!(newest.len(), 2);
        assert_eq!(newest[0].name, "saku");
        assert_eq!(newest[1].name, "sl");

        let oldest = filter_history(entries.clone(), 2, None, None, true);
        assert_eq!(oldest[0].name, "ripgrep");
        assert_eq!(oldest[1].name, "sl");

        let installs = filter_history(entries.clone(), 0, Some("install"), Some("rip"), false);
        assert_eq!(installs.len(), 1);
        assert_eq!(installs[0].name, "ripgrep");
    }
}
