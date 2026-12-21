use std::path::{Path, PathBuf};
use std::process::ExitCode;

use super::Ctx;
use super::transaction::auto_refresh;
use crate::backend::{Backend, SourcePackage};
use crate::cli::Command;
use crate::error::{Error, Result};
use crate::output::Printer;

#[derive(Debug, Clone, serde::Serialize)]
struct SourceDownloadSummary {
    installed_packages: usize,
    required_source_packages: usize,
    available: usize,
    missing: usize,
    superfluous: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
struct SourceDownloadEntry {
    source_package: String,
    name: String,
    version: String,
    arch: String,
    status: String,
    installed_packages: Vec<String>,
    local_file: Option<String>,
    #[serde(skip)]
    source: Option<SourcePackage>,
}

#[derive(Debug, Clone, serde::Serialize)]
struct SourceDownloadReport {
    directory: String,
    status: bool,
    dry_run: bool,
    summary: SourceDownloadSummary,
    packages: Vec<SourceDownloadEntry>,
    downloaded: Vec<String>,
    deleted: Vec<String>,
}

fn source_download_dir(backend: &dyn Backend, directory: &Path) -> PathBuf {
    let root = backend.root();
    if root == Path::new("/") {
        if directory.is_absolute() {
            directory.to_path_buf()
        } else {
            root.join(directory)
        }
    } else {
        let relative = directory.strip_prefix("/").unwrap_or(directory);
        root.join(relative)
    }
}

fn parse_source_longname(longname: &str) -> (String, String, String) {
    let (rest, arch) = if let Some(rest) = longname.strip_suffix(".nosrc") {
        (rest, "nosrc")
    } else if let Some(rest) = longname.strip_suffix(".src") {
        (rest, "src")
    } else {
        (longname, "src")
    };
    match rest.rsplit_once('-') {
        Some((nv, release)) => match nv.rsplit_once('-') {
            Some((name, version)) => (
                name.to_string(),
                format!("{version}-{release}"),
                arch.to_string(),
            ),
            None => (nv.to_string(), release.to_string(), arch.to_string()),
        },
        None => (rest.to_string(), String::new(), arch.to_string()),
    }
}

fn has_access(path: &Path, mode: libc::c_int) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a valid NUL-terminated C string for the call.
    unsafe { libc::access(path.as_ptr(), mode) == 0 }
}

fn directory_error(directory: &Path, err: std::io::Error) -> Error {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        Error::Privileges(format!(
            "Insufficient privileges to use download directory '{}': {err}",
            directory.display()
        ))
    } else {
        Error::Backend(format!(
            "Can't create or access download directory '{}': {err}",
            directory.display()
        ))
    }
}

fn run_source_download(
    backend: &dyn Backend,
    out: &mut Printer,
    directory: &Path,
    delete: bool,
    status_only: bool,
) -> Result<()> {
    let directory = source_download_dir(backend, directory);
    if let Err(err) = std::fs::create_dir_all(&directory) {
        return Err(directory_error(&directory, err));
    }
    if !directory.is_dir() {
        return Err(Error::Backend(format!(
            "Can't create or access download directory '{}'.",
            directory.display()
        )));
    }
    let required_access = if status_only {
        libc::R_OK
    } else {
        libc::R_OK | libc::W_OK
    };
    if !has_access(&directory, required_access) {
        return Err(Error::Privileges(format!(
            "Insufficient privileges to use download directory '{}'.",
            directory.display()
        )));
    }

    let mut local_files: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    let entries = std::fs::read_dir(&directory).map_err(|err| directory_error(&directory, err))?;
    for entry in entries {
        let entry = entry.map_err(|err| directory_error(&directory, err))?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let filename = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = filename.strip_suffix(".rpm") else {
            continue;
        };
        if !(stem.ends_with(".src") || stem.ends_with(".nosrc")) {
            continue;
        }
        local_files.insert(stem.to_string(), filename);
    }

    let required: Vec<SourcePackage> = backend.source_packages()?;
    let installed_packages: usize = required
        .iter()
        .map(|package| package.installed_packages.len())
        .sum();
    let mut entries = Vec::new();
    let mut missing_indices = Vec::new();
    let mut superfluous_indices = Vec::new();

    for source in required {
        let local_file = local_files.remove(&source.longname);
        let status = if local_file.is_some() {
            "ok"
        } else {
            "missing"
        };
        if status == "missing" {
            missing_indices.push(entries.len());
        }
        entries.push(SourceDownloadEntry {
            source_package: source.longname.clone(),
            name: source.name.clone(),
            version: source.version.clone(),
            arch: source.arch.clone(),
            status: status.to_string(),
            installed_packages: source.installed_packages.clone(),
            local_file,
            source: Some(source),
        });
    }
    for (longname, filename) in local_files {
        let (name, version, arch) = parse_source_longname(&longname);
        superfluous_indices.push(entries.len());
        entries.push(SourceDownloadEntry {
            source_package: longname,
            name,
            version,
            arch,
            status: "superfluous".to_string(),
            installed_packages: Vec::new(),
            local_file: Some(filename),
            source: None,
        });
    }

    let summary = SourceDownloadSummary {
        installed_packages,
        required_source_packages: entries
            .iter()
            .filter(|entry| entry.source.is_some())
            .count(),
        available: entries.iter().filter(|entry| entry.status == "ok").count(),
        missing: entries
            .iter()
            .filter(|entry| entry.status == "missing")
            .count(),
        superfluous: entries
            .iter()
            .filter(|entry| entry.status == "superfluous")
            .count(),
    };

    let print_summary = || {
        out.line(format!(
            "Using download directory at '{}'.",
            directory.display()
        ));
        out.line(format!(
            "{:<56}{:>5}",
            "Installed packages:", summary.installed_packages
        ));
        out.line(format!(
            "{:<56}{:>5}",
            "Required source packages:", summary.required_source_packages
        ));
        out.line(format!(
            "[ ] {:<52}{:>5}",
            "Required source packages available in download directory:", summary.available
        ));
        out.line(format!(
            "[-] {:<52}{:>5}",
            "Required source packages to be downloaded:", summary.missing
        ));
        out.line(format!(
            "[+] {:<52}{:>5}",
            "Superfluous source packages in download directory:", summary.superfluous
        ));
    };
    print_summary();

    let mut report = SourceDownloadReport {
        directory: directory.display().to_string(),
        status: status_only,
        dry_run: status_only,
        summary,
        packages: entries,
        downloaded: Vec::new(),
        deleted: Vec::new(),
    };

    if status_only {
        if out.verbose() > 0 {
            let headers = ["#", "Source package", "Installed package"];
            let rows: Vec<Vec<String>> = report
                .packages
                .iter()
                .map(|entry| {
                    let marker = match entry.status.as_str() {
                        "ok" => " ",
                        "missing" => "-",
                        "superfluous" => "+",
                        _ => "?",
                    };
                    let installed = if entry.installed_packages.is_empty() {
                        "-----".to_string()
                    } else {
                        entry.installed_packages.join(", ")
                    };
                    vec![marker.to_string(), entry.source_package.clone(), installed]
                })
                .collect();
            out.table(&headers, &rows);
        } else {
            out.line("Use '--verbose' option for a full list of required source packages.");
        }
        if out.json_mode() {
            out.emit_json(&report);
        }
        return Ok(());
    }

    if delete {
        for index in &superfluous_indices {
            let entry = &report.packages[*index];
            let Some(filename) = &entry.local_file else {
                continue;
            };
            let path = directory.join(filename);
            std::fs::remove_file(&path).map_err(|err| {
                Error::Backend(format!(
                    "Failed to remove source package '{}': {err}",
                    path.display()
                ))
            })?;
            report.deleted.push(path.display().to_string());
        }
    } else if !superfluous_indices.is_empty() {
        out.line("No superfluous source packages to delete. (--no-delete)");
    } else {
        out.line("No superfluous source packages to delete.");
    }

    if missing_indices.is_empty() {
        out.line("No source packages to download.");
    } else {
        out.note("Downloading required source packages...");
        let mut first_error: Option<Error> = None;
        for index in missing_indices {
            let entry = &report.packages[index];
            let Some(source) = &entry.source else {
                continue;
            };
            let destination = directory.join(format!("{}.rpm", source.longname));
            match backend.download_source_package(source, &destination) {
                Ok(()) => {
                    out.line(format!("Downloaded {}", destination.display()));
                    report.downloaded.push(destination.display().to_string());
                }
                Err(err) => {
                    out.note(format!(
                        "warning: Error downloading source package '{}': {err}",
                        source.longname
                    ));
                    if first_error.is_none() {
                        first_error = Some(Error::Backend(format!(
                            "Error downloading source package '{}': {err}",
                            source.longname
                        )));
                    }
                }
            }
        }
        if let Some(err) = first_error {
            return Err(err);
        }
    }

    if out.json_mode() {
        out.emit_json(&report);
    }
    Ok(())
}

pub(super) fn dispatch(ctx: &mut Ctx<'_>, command: Command) -> Result<ExitCode> {
    match command {
        Command::SourceDownload {
            directory,
            delete,
            no_delete,
            status,
        } => {
            let mut refresh_skipped = false;
            if !status && !ctx.no_refresh {
                refresh_skipped = auto_refresh(ctx.backend, ctx.out)?;
            }
            run_source_download(
                ctx.backend,
                ctx.out,
                &directory,
                !no_delete || delete,
                status,
            )?;
            if refresh_skipped {
                return Ok(ExitCode::from(106));
            }
        }

        _ => unreachable!("source_download dispatch received unexpected command"),
    }
    Ok(ExitCode::SUCCESS)
}
