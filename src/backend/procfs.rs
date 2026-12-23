//! Scan `/proc` for running processes that still use deleted files.
//!
//! libzypp's `CheckAccessDeleted` helper is not exposed through the C++
//! bridge, so `ps` inspects `/proc/<pid>/{maps,fd,exe}` directly. Package
//! ownership is resolved against the target root's RPM database when `rpm`
//! is available; a missing `rpm` or an unowned file is not fatal.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::backend::{ProcessFile, ProcessInfo};
use crate::error::Result;

/// List processes with at least one deleted mapped or open file, sorted by PID.
pub fn scan_processes(root: &Path) -> Result<Vec<ProcessInfo>> {
    let mut processes = Vec::new();
    let users = Users::load(root);

    for entry in fs::read_dir("/proc")?.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if let Some(process) = scan_process(pid, &users)
            && !process.files.is_empty()
        {
            processes.push(process);
        }
    }

    processes.sort_by_key(|process| process.pid);
    resolve_packages(&mut processes, root);
    Ok(processes)
}

fn scan_process(pid: u32, users: &Users) -> Option<ProcessInfo> {
    let dir = Path::new("/proc").join(pid.to_string());
    let status = fs::read_to_string(dir.join("status")).ok()?;
    let (ppid, uid) = parse_status(&status)?;

    let command = fs::read_to_string(dir.join("comm"))
        .map(|value| value.trim().to_string())
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| status_field(&status, "Name:"))
        .unwrap_or_default();

    let service = fs::read_to_string(dir.join("cgroup"))
        .ok()
        .and_then(|content| service_from_cgroup(&content))
        .unwrap_or_default();

    let mut files: BTreeMap<String, ProcessFile> = BTreeMap::new();

    if let Ok(maps) = fs::read_to_string(dir.join("maps")) {
        for line in maps.lines() {
            if let Some((path, deleted)) = parse_maps_line(line)
                && deleted
            {
                files.entry(path.clone()).or_insert(ProcessFile {
                    path,
                    deleted: true,
                    package: None,
                });
            }
        }
    }

    if let Ok(target) = fs::read_link(dir.join("exe"))
        && let Some((path, deleted)) = split_deleted_target(&target.to_string_lossy())
        && deleted
    {
        files.entry(path.clone()).or_insert(ProcessFile {
            path,
            deleted: true,
            package: None,
        });
    }

    if let Ok(entries) = fs::read_dir(dir.join("fd")) {
        for entry in entries.flatten() {
            let Ok(target) = fs::read_link(entry.path()) else {
                continue;
            };
            if let Some((path, deleted)) = split_deleted_target(&target.to_string_lossy())
                && deleted
            {
                files.entry(path.clone()).or_insert(ProcessFile {
                    path,
                    deleted: true,
                    package: None,
                });
            }
        }
    }

    Some(ProcessInfo {
        pid,
        ppid,
        uid,
        user: users.name(uid),
        command,
        service,
        files: files.into_values().collect(),
        packages: Vec::new(),
    })
}

fn parse_status(status: &str) -> Option<(u32, u32)> {
    let mut ppid = None;
    let mut uid = None;
    for line in status.lines() {
        if let Some(value) = line.strip_prefix("PPid:") {
            ppid = value.trim().parse::<u32>().ok();
        } else if let Some(value) = line.strip_prefix("Uid:") {
            uid = value
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<u32>().ok());
        }
    }
    Some((ppid?, uid?))
}

fn status_field(status: &str, name: &str) -> Option<String> {
    status.lines().find_map(|line| {
        line.strip_prefix(name)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

/// Extract the path from a `/proc/<pid>/maps` line and whether it is deleted.
fn parse_maps_line(line: &str) -> Option<(String, bool)> {
    let mut rest = line;
    // address perms offset dev inode
    for _ in 0..5 {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        rest = &rest[end..];
    }
    let raw = rest.trim();
    if raw.is_empty() {
        return None;
    }
    let (path, deleted) = match raw.strip_suffix(" (deleted)") {
        Some(path) => (path, true),
        None => (raw, false),
    };
    if !path.starts_with('/') {
        return None;
    }
    Some((path.to_string(), deleted))
}

fn split_deleted_target(target: &str) -> Option<(String, bool)> {
    let (path, deleted) = match target.strip_suffix(" (deleted)") {
        Some(path) => (path, true),
        None => (target, false),
    };
    if !path.starts_with('/') {
        return None;
    }
    Some((path.to_string(), deleted))
}

fn service_from_cgroup(content: &str) -> Option<String> {
    for line in content.lines() {
        let is_systemd =
            line.starts_with("0::/system.slice/") || line.contains(":name=systemd:/system.slice/");
        if !is_systemd {
            continue;
        }
        let Some((_, rest)) = line.split_once("/system.slice/") else {
            continue;
        };
        for segment in rest.split('/') {
            if let Some(unit) = segment.strip_suffix(".service")
                && !unit.is_empty()
            {
                return Some(unit.to_string());
            }
        }
    }
    None
}

struct Users {
    names: HashMap<u32, String>,
}

impl Users {
    fn load(root: &Path) -> Self {
        let mut names = HashMap::new();
        if let Ok(content) = fs::read_to_string(root.join("etc/passwd")) {
            parse_passwd(&content, &mut names);
        }
        if let Ok(content) = fs::read_to_string("/etc/passwd") {
            parse_passwd(&content, &mut names);
        }
        Self { names }
    }

    fn name(&self, uid: u32) -> String {
        self.names
            .get(&uid)
            .cloned()
            .unwrap_or_else(|| uid.to_string())
    }
}

fn parse_passwd(content: &str, names: &mut HashMap<u32, String>) {
    for line in content.lines() {
        let mut fields = line.split(':');
        let Some(name) = fields.next() else {
            continue;
        };
        let _password = fields.next();
        let Some(uid) = fields.next().and_then(|value| value.parse::<u32>().ok()) else {
            continue;
        };
        names.entry(uid).or_insert_with(|| name.to_string());
    }
}

fn resolve_packages(processes: &mut [ProcessInfo], root: &Path) {
    let mut paths = Vec::new();
    let mut seen = BTreeSet::new();
    for process in processes.iter() {
        for file in &process.files {
            if seen.insert(file.path.clone()) {
                paths.push(file.path.clone());
            }
        }
    }
    if paths.is_empty() {
        return;
    }

    let owners = rpm_owners(root, &paths);
    for process in processes.iter_mut() {
        let mut packages = BTreeSet::new();
        for file in &mut process.files {
            file.package = owners.get(&file.path).cloned();
            if let Some(package) = &file.package {
                packages.insert(package.clone());
            }
        }
        process.packages = packages.into_iter().collect();
    }
}

/// Resolve file paths to package names using the target root's RPM database.
/// Failures (missing `rpm`, no database, unowned path) simply yield no owner.
///
/// Paths are queried in batches because starting `rpm` once per deleted file
/// dominates the runtime of `saku ps`. A batch whose output cannot be mapped
/// one-to-one (for example because one path is unowned) is split recursively.
fn rpm_owners(root: &Path, paths: &[String]) -> HashMap<String, String> {
    let mut owners = HashMap::new();
    for chunk in paths.chunks(256) {
        if !collect_rpm_owners(root, chunk, &mut owners) {
            break;
        }
    }
    owners
}

/// Returns false only when `rpm` could not be spawned at all.
fn collect_rpm_owners(root: &Path, paths: &[String], owners: &mut HashMap<String, String>) -> bool {
    let mut command = Command::new("rpm");
    if root != Path::new("/") {
        command.arg("--root").arg(root);
    }
    command
        .args(["-qf", "--qf", "%{NAME}\n", "--"])
        .args(paths)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let output = match command.output() {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::ArgumentListTooLong => {
            if paths.len() <= 1 {
                return true;
            }
            let middle = paths.len() / 2;
            return collect_rpm_owners(root, &paths[..middle], owners)
                && collect_rpm_owners(root, &paths[middle..], owners);
        }
        Err(_) => return false,
    };
    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        if lines.len() == paths.len() {
            for (path, name) in paths.iter().zip(lines) {
                owners.insert(path.clone(), name.to_string());
            }
            return true;
        }
    }
    if paths.len() <= 1 {
        return true;
    }
    let middle = paths.len() / 2;
    collect_rpm_owners(root, &paths[..middle], owners)
        && collect_rpm_owners(root, &paths[middle..], owners)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_map_lines_and_deleted_suffix() {
        let normal = "7f00-7f01 r-xp 00000000 08:01 1234 /usr/lib64/libfoo.so.1";
        assert_eq!(
            parse_maps_line(normal),
            Some(("/usr/lib64/libfoo.so.1".to_string(), false))
        );

        let deleted = "7f00-7f01 r-xp 00000000 08:01 1234 /usr/lib64/libfoo.so.1 (deleted)";
        assert_eq!(
            parse_maps_line(deleted),
            Some(("/usr/lib64/libfoo.so.1".to_string(), true))
        );
        assert_eq!(
            parse_maps_line("7f00-7f01 rw-p 00000000 00:00 0 [heap]"),
            None
        );
    }

    #[test]
    fn splits_deleted_symlink_targets() {
        assert_eq!(
            split_deleted_target("/usr/bin/foo (deleted)"),
            Some(("/usr/bin/foo".to_string(), true))
        );
        assert_eq!(
            split_deleted_target("/usr/bin/foo"),
            Some(("/usr/bin/foo".to_string(), false))
        );
        assert_eq!(split_deleted_target("socket:[123]"), None);
    }

    #[test]
    fn extracts_service_from_systemd_cgroup() {
        let cgroup = "0::/system.slice/systemd-udevd.service\n";
        assert_eq!(
            service_from_cgroup(cgroup),
            Some("systemd-udevd".to_string())
        );

        let nested = "0::/system.slice/foo.slice/bar.service/baz\n";
        assert_eq!(service_from_cgroup(nested), Some("bar".to_string()));
        assert_eq!(
            service_from_cgroup("0::/user.slice/user-1000.slice\n"),
            None
        );
    }
}
