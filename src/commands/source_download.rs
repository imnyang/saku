use std::io::Read;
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

const RPM_LEAD_MAGIC: [u8; 4] = [0xed, 0xab, 0xee, 0xdb];
const RPM_HEADER_MAGIC: [u8; 8] = [0x8e, 0xad, 0xe8, 0x01, 0x00, 0x00, 0x00, 0x00];
const RPM_LEAD_LEN: usize = 96;
const RPM_HEADER_INTRO_LEN: usize = 16;
const RPM_INDEX_ENTRY_LEN: usize = 16;
const MAX_RPM_HEADER_BYTES: usize = 16 * 1024 * 1024;

const RPMTAG_NAME: u32 = 1000;
const RPMTAG_VERSION: u32 = 1001;
const RPMTAG_RELEASE: u32 = 1002;
const RPMTAG_EPOCH: u32 = 1003;
const RPMTAG_SOURCERPM: u32 = 1044;
const RPMTAG_NOSOURCE: u32 = 1051;
const RPMTAG_NOPATCH: u32 = 1052;
const RPM_TYPE_INT32: u32 = 4;
const RPM_TYPE_STRING: u32 = 6;

fn read_u32_be(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn read_rpm_cstr(store: &[u8], offset: usize) -> Option<String> {
    let tail = store.get(offset..)?;
    let end = tail.iter().position(|&b| b == 0)?;
    std::str::from_utf8(&tail[..end]).ok().map(str::to_string)
}

/// Reads an RPM file's main header and returns its source-package longname
/// (`<name>-[<epoch>:]<version>-<release>.<src|nosrc>`) if it is a source RPM.
fn read_source_rpm_longname(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut lead = [0u8; RPM_LEAD_LEN];
    file.read_exact(&mut lead).ok()?;
    if lead[..4] != RPM_LEAD_MAGIC {
        return None;
    }

    // Skip the signature header (padded to an 8-byte boundary).
    let mut sig_intro = [0u8; RPM_HEADER_INTRO_LEN];
    file.read_exact(&mut sig_intro).ok()?;
    if sig_intro[..8] != RPM_HEADER_MAGIC {
        return None;
    }
    let sig_entries = read_u32_be(&sig_intro[8..12]) as usize;
    let sig_data = read_u32_be(&sig_intro[12..16]) as usize;
    let sig_pad = (8 - (sig_data % 8)) % 8;
    let sig_body_len = sig_entries
        .checked_mul(RPM_INDEX_ENTRY_LEN)?
        .checked_add(sig_data)?
        .checked_add(sig_pad)?;
    if sig_body_len > MAX_RPM_HEADER_BYTES {
        return None;
    }
    let mut skip = vec![0u8; sig_body_len];
    file.read_exact(&mut skip).ok()?;

    // Read the main RPM header.
    let mut hdr_intro = [0u8; RPM_HEADER_INTRO_LEN];
    file.read_exact(&mut hdr_intro).ok()?;
    if hdr_intro[..8] != RPM_HEADER_MAGIC {
        return None;
    }
    let nindex = read_u32_be(&hdr_intro[8..12]) as usize;
    let hsize = read_u32_be(&hdr_intro[12..16]) as usize;
    let index_len = nindex.checked_mul(RPM_INDEX_ENTRY_LEN)?;
    if index_len.checked_add(hsize)? > MAX_RPM_HEADER_BYTES {
        return None;
    }
    let mut index = vec![0u8; index_len];
    file.read_exact(&mut index).ok()?;
    let mut store = vec![0u8; hsize];
    file.read_exact(&mut store).ok()?;

    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    let mut release: Option<String> = None;
    let mut epoch: Option<u32> = None;
    let mut is_nosrc = false;

    for chunk in index.as_chunks::<RPM_INDEX_ENTRY_LEN>().0 {
        let tag = read_u32_be(&chunk[0..4]);
        let typ = read_u32_be(&chunk[4..8]);
        let offset = read_u32_be(&chunk[8..12]) as usize;
        let count = read_u32_be(&chunk[12..16]);
        match tag {
            // Binary RPMs carry RPMTAG_SOURCERPM; source RPMs do not.
            RPMTAG_SOURCERPM => return None,
            RPMTAG_NAME if typ == RPM_TYPE_STRING => name = read_rpm_cstr(&store, offset),
            RPMTAG_VERSION if typ == RPM_TYPE_STRING => version = read_rpm_cstr(&store, offset),
            RPMTAG_RELEASE if typ == RPM_TYPE_STRING => release = read_rpm_cstr(&store, offset),
            RPMTAG_EPOCH if typ == RPM_TYPE_INT32 && count >= 1 => {
                if let Some(bytes) = store.get(offset..offset + 4) {
                    epoch = Some(read_u32_be(bytes));
                }
            }
            RPMTAG_NOSOURCE | RPMTAG_NOPATCH if count >= 1 => is_nosrc = true,
            _ => {}
        }
    }

    let (name, version, release) = (name?, version?, release?);
    let arch = if is_nosrc { "nosrc" } else { "src" };
    let evr = match epoch {
        Some(value) if value > 0 => format!("{value}:{version}-{release}"),
        _ => format!("{version}-{release}"),
    };
    Some(format!("{name}-{evr}.{arch}"))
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
        let Some(longname) = read_source_rpm_longname(&entry.path()) else {
            continue;
        };
        let filename = entry.file_name().to_string_lossy().into_owned();
        local_files.insert(longname, filename);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn build_fake_rpm(
        name: &str,
        version: &str,
        release: &str,
        epoch: Option<u32>,
        sourcerpm: Option<&str>,
        nosource: bool,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        // 96-byte lead
        let mut lead = [0u8; RPM_LEAD_LEN];
        lead[..4].copy_from_slice(&RPM_LEAD_MAGIC);
        out.extend_from_slice(&lead);
        // Empty signature header (0 entries, 0 bytes store -> already 8-byte aligned)
        out.extend_from_slice(&RPM_HEADER_MAGIC);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());

        // Main header entries
        let mut entries: Vec<(u32, u32, usize, u32)> = Vec::new();
        let mut store = Vec::new();
        fn push_str(
            entries: &mut Vec<(u32, u32, usize, u32)>,
            store: &mut Vec<u8>,
            tag: u32,
            value: &str,
        ) {
            let offset = store.len();
            store.extend_from_slice(value.as_bytes());
            store.push(0);
            entries.push((tag, RPM_TYPE_STRING, offset, 1));
        }
        fn push_u32(
            entries: &mut Vec<(u32, u32, usize, u32)>,
            store: &mut Vec<u8>,
            tag: u32,
            value: u32,
        ) {
            while !store.len().is_multiple_of(4) {
                store.push(0);
            }
            let offset = store.len();
            store.extend_from_slice(&value.to_be_bytes());
            entries.push((tag, RPM_TYPE_INT32, offset, 1));
        }

        push_str(&mut entries, &mut store, RPMTAG_NAME, name);
        push_str(&mut entries, &mut store, RPMTAG_VERSION, version);
        push_str(&mut entries, &mut store, RPMTAG_RELEASE, release);
        if let Some(value) = epoch {
            push_u32(&mut entries, &mut store, RPMTAG_EPOCH, value);
        }
        if let Some(src) = sourcerpm {
            push_str(&mut entries, &mut store, RPMTAG_SOURCERPM, src);
        }
        if nosource {
            push_u32(&mut entries, &mut store, RPMTAG_NOSOURCE, 0);
        }

        out.extend_from_slice(&RPM_HEADER_MAGIC);
        out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        out.extend_from_slice(&(store.len() as u32).to_be_bytes());
        for (tag, typ, offset, count) in entries {
            out.extend_from_slice(&tag.to_be_bytes());
            out.extend_from_slice(&typ.to_be_bytes());
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&count.to_be_bytes());
        }
        out.extend_from_slice(&store);
        out
    }

    #[test]
    fn reads_source_rpm_headers_regardless_of_filename() {
        let dir = tempfile::tempdir().expect("tempdir");

        let src_path = dir.path().join("renamed-file.bin");
        std::fs::write(
            &src_path,
            build_fake_rpm("saku", "0.6.3", "0", None, None, false),
        )
        .unwrap();
        assert_eq!(
            read_source_rpm_longname(&src_path).as_deref(),
            Some("saku-0.6.3-0.src")
        );

        let nosrc_path = dir.path().join("foo.rpm");
        std::fs::write(
            &nosrc_path,
            build_fake_rpm("foo", "1.2", "3.4", Some(2), None, true),
        )
        .unwrap();
        assert_eq!(
            read_source_rpm_longname(&nosrc_path).as_deref(),
            Some("foo-2:1.2-3.4.nosrc")
        );

        let bin_path = dir.path().join("saku-0.6.3-0.src.rpm");
        std::fs::write(
            &bin_path,
            build_fake_rpm(
                "saku",
                "0.6.3",
                "0",
                None,
                Some("saku-0.6.3-0.src.rpm"),
                false,
            ),
        )
        .unwrap();
        assert_eq!(read_source_rpm_longname(&bin_path), None);

        let plain_path = dir.path().join("fake-1.0-1.src.rpm");
        std::fs::write(&plain_path, b"not an rpm").unwrap();
        assert_eq!(read_source_rpm_longname(&plain_path), None);
    }
}
