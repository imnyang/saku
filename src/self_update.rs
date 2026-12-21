//! Update the running saku binary from its GitHub releases.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use reqwest::Url;
use serde::Serialize;

use crate::download::{Checksum, Fetcher, Job, Settings, runtime};
use crate::error::{Error, Result};

const DEFAULT_RELEASES: &str = "https://github.com/imnyang/saku/releases";
const BIN_FILE: &str = "bin/saku";
const DATA_FILES: [&str; 4] = [
    "share/man/man1/saku.1",
    "share/bash-completion/completions/saku",
    "share/zsh/site-functions/_saku",
    "share/fish/vendor_completions.d/saku.fish",
];

#[derive(Debug, Clone, Serialize)]
pub struct UpdateReport {
    pub current_version: String,
    pub latest_version: String,
    pub updated: bool,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
}

fn releases_base() -> String {
    std::env::var("SAKU_RELEASES_URL").unwrap_or_else(|_| DEFAULT_RELEASES.to_string())
}

pub fn check() -> Result<CheckReport> {
    check_with_base(&releases_base())
}

fn check_with_base(base: &str) -> Result<CheckReport> {
    let current = env!("CARGO_PKG_VERSION").to_string();
    let latest = latest_version(base)?;
    Ok(CheckReport {
        update_available: version_is_newer(&latest, &current),
        current_version: current,
        latest_version: latest,
    })
}

pub fn run(prefix: Option<&Path>) -> Result<UpdateReport> {
    run_with_base(prefix, &releases_base(), std::env::consts::ARCH)
}

fn run_with_base(prefix: Option<&Path>, base: &str, arch: &str) -> Result<UpdateReport> {
    if !matches!(arch, "x86_64" | "aarch64") {
        return Err(update_error(format!(
            "no {arch} releases, please build from source"
        )));
    }

    let prefix = resolve_prefix(prefix)?;
    let binary = prefix.join(BIN_FILE);
    let current = env!("CARGO_PKG_VERSION").to_string();
    let latest = latest_version(base)?;
    if !version_is_newer(&latest, &current) {
        return Ok(UpdateReport {
            current_version: current,
            latest_version: latest,
            updated: false,
            path: binary.to_string_lossy().into_owned(),
        });
    }

    let base = base.trim_end_matches('/');
    let archive_name = format!("saku-{arch}.tar.gz");
    let archive_url = Url::parse(&format!("{base}/latest/download/{archive_name}"))
        .map_err(|err| update_error(format!("invalid release URL: {err}")))?;
    let checksum_url = Url::parse(&format!("{base}/latest/download/{archive_name}.sha256"))
        .map_err(|err| update_error(format!("invalid release URL: {err}")))?;

    let work = tempfile::Builder::new().prefix("saku-update-").tempdir()?;
    let archive = work.path().join(&archive_name);
    download_release(&checksum_url, &archive_url, &archive)?;
    extract_archive(&archive, work.path())?;
    verify_staged_files(work.path())?;

    let probed = probe_version(&work.path().join(BIN_FILE))?;
    let updated = version_is_newer(&probed, &current);
    if updated {
        install_tree(work.path(), &prefix)?;
    }

    Ok(UpdateReport {
        current_version: current,
        latest_version: probed,
        updated,
        path: binary.to_string_lossy().into_owned(),
    })
}

fn latest_version(base: &str) -> Result<String> {
    let releases = base.trim_end_matches('/');
    let url = Url::parse(&format!("{releases}/latest"))
        .map_err(|err| update_error(format!("invalid release URL: {err}")))?;
    let runtime = runtime()?;
    runtime.block_on(async {
        let fetcher = Fetcher::new(Settings {
            max_connections: 1,
            ..Settings::default()
        })
        .map_err(|err| update_error(format!("cannot initialize downloader: {err}")))?;
        let final_url = fetcher
            .redirected_url(&url)
            .await
            .map_err(|err| update_error(format!("cannot check latest release at {url}: {err}")))?;
        let segment = final_url
            .path_segments()
            .and_then(|mut segments| segments.rfind(|part| !part.is_empty()))
            .ok_or_else(|| update_error(format!("unexpected release URL: {final_url}")))?;
        let version = segment.strip_prefix('v').unwrap_or(segment);
        if version.is_empty() || version == "latest" {
            return Err(update_error(format!("unexpected release URL: {final_url}")));
        }
        Ok(version.to_string())
    })
}

fn resolve_prefix(prefix: Option<&Path>) -> Result<PathBuf> {
    if let Some(prefix) = prefix {
        return Ok(prefix.to_path_buf());
    }
    let exe = std::env::current_exe()
        .map_err(|err| update_error(format!("cannot determine the running binary: {err}")))?;
    let bin_dir = exe.parent().ok_or_else(|| {
        update_error(format!(
            "cannot determine install prefix from {}; pass --prefix DIR",
            exe.display()
        ))
    })?;
    if bin_dir.file_name() != Some(OsStr::new("bin")) {
        return Err(update_error(format!(
            "cannot determine install prefix from {}; pass --prefix DIR",
            exe.display()
        )));
    }
    bin_dir
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| update_error("cannot determine install prefix; pass --prefix DIR"))
}

fn download_release(checksum_url: &Url, archive_url: &Url, target: &Path) -> Result<()> {
    let runtime = runtime()?;
    runtime.block_on(async {
        let fetcher = Fetcher::new(Settings {
            max_connections: 2,
            ..Settings::default()
        })
        .map_err(|err| update_error(format!("cannot initialize downloader: {err}")))?;
        let sum = fetcher
            .bytes(checksum_url, 4096)
            .await
            .map_err(|err| update_error(format!("cannot download {checksum_url}: {err}")))?;
        let name = archive_url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .unwrap_or("saku.tar.gz")
            .to_string();
        let text = std::str::from_utf8(&sum)
            .map_err(|_| update_error(format!("invalid checksum file at {checksum_url}")))?;
        let hex = parse_sha256(text, &name)
            .ok_or_else(|| update_error(format!("invalid checksum file at {checksum_url}")))?;
        let checksum = Checksum::new("sha256", &hex)
            .ok_or_else(|| update_error(format!("invalid checksum file at {checksum_url}")))?;
        let job = Job {
            name,
            urls: vec![archive_url.clone()],
            target: target.to_path_buf(),
            checksum,
            size: None,
        };
        fetcher
            .file(&job, &|_| {})
            .await
            .map_err(|err| update_error(format!("cannot download {archive_url}: {err}")))?;
        Ok(())
    })
}

fn parse_sha256(text: &str, archive_name: &str) -> Option<String> {
    let mut lines = text.lines().map(str::trim);
    let line = lines.next()?;
    if line.is_empty() || lines.next().is_some() {
        return None;
    }
    let mut fields = line.split_whitespace();
    let hex = fields.next()?;
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    if let Some(filename) = fields.next() {
        // sha256sum's binary-mode marker is optional; the filename itself must
        // name the archive being downloaded when the checksum file includes it.
        let filename = filename.strip_prefix('*').unwrap_or(filename);
        if filename != archive_name {
            return None;
        }
    }
    if fields.next().is_some() {
        return None;
    }
    Some(hex.to_ascii_lowercase())
}

fn extract_archive(archive: &Path, dest: &Path) -> Result<()> {
    inspect_archive(archive)?;
    let status = Command::new("tar")
        .arg("--extract")
        .arg("--gzip")
        .arg("--file")
        .arg(archive)
        .arg("--directory")
        .arg(dest)
        .arg("--no-same-owner")
        .arg("--no-same-permissions")
        .status()
        .map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                update_error("tar is required to update saku")
            } else {
                Error::Io(err)
            }
        })?;
    if !status.success() {
        return Err(update_error(format!(
            "cannot extract {}",
            archive.display()
        )));
    }
    Ok(())
}

fn inspect_archive(archive: &Path) -> Result<()> {
    let output = Command::new("tar")
        .arg("--list")
        .arg("--verbose")
        .arg("--gzip")
        .arg("--file")
        .arg(archive)
        .arg("--numeric-owner")
        .arg("--quoting-style=escape")
        .env("LC_ALL", "C")
        .output()
        .map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                update_error("tar is required to update saku")
            } else {
                Error::Io(err)
            }
        })?;
    if !output.status.success() {
        return Err(update_error(format!(
            "cannot inspect {}",
            archive.display()
        )));
    }
    let listing = String::from_utf8(output.stdout).map_err(|_| {
        update_error(format!(
            "cannot parse archive listing for {}",
            archive.display()
        ))
    })?;
    for line in listing.lines() {
        let (kind, name) = parse_tar_listing_line(line).ok_or_else(|| {
            update_error(format!(
                "cannot parse archive listing for {}",
                archive.display()
            ))
        })?;
        validate_archive_entry(kind, name)?;
    }
    Ok(())
}

fn parse_tar_listing_line(line: &str) -> Option<(char, &str)> {
    let kind = line.chars().next()?;
    let mut rest = line;
    // GNU tar's verbose listing starts with mode, owner/group, size, date and
    // time before the member name. Only single spaces separate the first
    // fields, but some columns are padded with additional spaces.
    for _ in 0..5 {
        rest = rest.trim_start_matches(' ');
        let end = rest.find(' ')?;
        rest = &rest[end + 1..];
    }
    Some((kind, rest))
}

fn validate_archive_entry(kind: char, name: &str) -> Result<()> {
    if !matches!(kind, '-' | 'd') {
        return Err(update_error(format!(
            "release archive contains unsupported entry type '{kind}': {name}"
        )));
    }
    if name.is_empty() {
        return Err(update_error("release archive contains an empty entry name"));
    }
    if name.starts_with('/') {
        return Err(update_error(format!(
            "release archive contains an absolute path: {name}"
        )));
    }
    if name.split('/').any(|component| component == "..") {
        return Err(update_error(format!(
            "release archive contains a parent directory path: {name}"
        )));
    }
    Ok(())
}

fn verify_staged_files(root: &Path) -> Result<()> {
    for file in std::iter::once(BIN_FILE).chain(DATA_FILES) {
        let path = root.join(file);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => {}
            Ok(_) => {
                return Err(update_error(format!(
                    "release archive contains invalid file: {file}"
                )));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(update_error(format!(
                    "release archive is incomplete: missing {file}"
                )));
            }
            Err(err) => {
                return Err(update_error(format!(
                    "cannot inspect staged file {file}: {err}"
                )));
            }
        }
    }
    Ok(())
}

fn probe_version(binary: &Path) -> Result<String> {
    let output = Command::new(binary)
        .arg("--version")
        .env("LD_BIND_NOW", "1")
        .output()
        .map_err(|err| update_error(format!("cannot run downloaded saku: {err}")))?;
    if !output.status.success() {
        return Err(update_error(
            "this release does not work with the installed libzypp. Update the system or build from source",
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next().unwrap_or("").trim();
    let version = line.strip_prefix("saku ").unwrap_or(line).trim();
    if version.is_empty() {
        return Err(update_error("downloaded saku did not report a version"));
    }
    Ok(version.to_string())
}

fn version_is_newer(candidate: &str, current: &str) -> bool {
    if candidate == current {
        return false;
    }
    let parse = |version: &str| -> Option<Vec<u64>> {
        version
            .split('.')
            .map(|part| part.parse::<u64>().ok())
            .collect()
    };
    match (parse(candidate), parse(current)) {
        (Some(candidate), Some(current)) => {
            for (candidate, current) in candidate.iter().zip(&current) {
                if candidate != current {
                    return candidate > current;
                }
            }
            candidate.len() > current.len()
        }
        _ => candidate != current,
    }
}

struct StagedFile {
    temp: PathBuf,
    dest: PathBuf,
    backup: PathBuf,
}

struct AppliedFile {
    dest: PathBuf,
    backup: Option<PathBuf>,
}

fn install_tree(staged: &Path, prefix: &Path) -> Result<()> {
    let entries = DATA_FILES
        .into_iter()
        .map(|file| (file, 0o644))
        .chain(std::iter::once((BIN_FILE, 0o755)));
    let mut staged_files = Vec::new();
    for (file, mode) in entries {
        match stage_file(&staged.join(file), &prefix.join(file), mode) {
            Ok(entry) => staged_files.push(entry),
            Err(err) => {
                remove_temps(&staged_files);
                return Err(err);
            }
        }
    }
    if let Err(err) = swap_into_place(&staged_files) {
        remove_temps(&staged_files);
        return Err(update_error(format!(
            "cannot install update: {err}{}",
            hint_permission(&err)
        )));
    }
    Ok(())
}

fn remove_temps(files: &[StagedFile]) {
    for file in files {
        let _ = fs::remove_file(&file.temp);
    }
}

fn stage_file(source: &Path, dest: &Path, mode: u32) -> Result<StagedFile> {
    let parent = dest
        .parent()
        .ok_or_else(|| update_error(format!("invalid destination: {}", dest.display())))?;
    fs::create_dir_all(parent).map_err(|err| {
        update_error(format!(
            "cannot create {}: {err}{}",
            parent.display(),
            hint_permission(&err)
        ))
    })?;
    let name = dest.file_name().and_then(OsStr::to_str).unwrap_or("saku");
    let pid = std::process::id();
    let temp = parent.join(format!(".{name}.{pid}.tmp"));
    let backup = parent.join(format!(".{name}.{pid}.bak"));
    let _ = fs::remove_file(&temp);
    let result = (|| -> io::Result<()> {
        let mut input = File::open(source)?;
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        io::copy(&mut input, &mut output)?;
        output.sync_all()?;
        output.set_permissions(fs::Permissions::from_mode(mode))?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&temp);
        return Err(update_error(format!(
            "cannot replace {}: {err}{}",
            dest.display(),
            hint_permission(&err)
        )));
    }
    Ok(StagedFile {
        temp,
        dest: dest.to_path_buf(),
        backup,
    })
}

fn swap_into_place(files: &[StagedFile]) -> io::Result<()> {
    let mut applied: Vec<AppliedFile> = Vec::with_capacity(files.len());
    let result = (|| -> io::Result<()> {
        for file in files {
            let backup = match fs::symlink_metadata(&file.dest) {
                Ok(metadata) => {
                    if metadata.file_type().is_dir() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("{} is a directory", file.dest.display()),
                        ));
                    }
                    fs::rename(&file.dest, &file.backup)?;
                    Some(file.backup.clone())
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                Err(err) => return Err(err),
            };
            let applied_file = AppliedFile {
                dest: file.dest.clone(),
                backup,
            };
            if let Err(err) = fs::rename(&file.temp, &file.dest) {
                applied.push(applied_file);
                return Err(err);
            }
            applied.push(applied_file);
        }
        Ok(())
    })();

    if let Err(err) = result {
        for file in applied.iter().rev() {
            let _ = fs::remove_file(&file.dest);
            if let Some(backup) = &file.backup {
                let _ = fs::rename(backup, &file.dest);
            }
        }
        return Err(err);
    }

    for file in applied {
        if let Some(backup) = file.backup {
            let _ = fs::remove_file(backup);
        }
    }
    Ok(())
}

fn hint_permission(err: &io::Error) -> &'static str {
    if err.kind() == io::ErrorKind::PermissionDenied {
        " (try running with sudo)"
    } else {
        ""
    }
}

fn update_error(message: impl Into<String>) -> Error {
    Error::Update(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::testing::{Requests, serve};
    use sha2::{Digest, Sha256};

    fn sha256_hex(data: &[u8]) -> String {
        let digest = Sha256::digest(data);
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn build_archive(root: &Path, version: &str) -> Vec<u8> {
        build_archive_with(root, version, |_| {})
    }

    fn build_archive_with(root: &Path, version: &str, customize: impl FnOnce(&Path)) -> Vec<u8> {
        let dist = root.join("dist");
        fs::create_dir_all(dist.join("bin")).unwrap();
        for file in DATA_FILES {
            let path = dist.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("new {file} {version}")).unwrap();
        }
        let binary = dist.join(BIN_FILE);
        fs::write(&binary, format!("#!/bin/sh\necho 'saku {version}'\n")).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        customize(&dist);
        let archive = root.join("saku.tar.gz");
        assert!(
            Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(&dist)
                .arg("bin")
                .arg("share")
                .status()
                .unwrap()
                .success()
        );
        fs::read(archive).unwrap()
    }

    fn serve_release_parts(
        version: &str,
        archive: Vec<u8>,
        checksum: Option<&str>,
    ) -> (Url, Requests) {
        let arch = std::env::consts::ARCH;
        let tag_path = format!("/releases/tag/v{version}");
        let tag_location = tag_path.clone().into_bytes();
        let sum_path = format!("/latest/download/saku-{arch}.tar.gz.sha256");
        let archive_path = format!("/latest/download/saku-{arch}.tar.gz");
        let mut files: Vec<(&str, u16, Vec<u8>)> = vec![
            ("/latest", 302, tag_location),
            (tag_path.as_str(), 200, b"<html></html>".to_vec()),
        ];
        if let Some(sum) = checksum {
            files.push((sum_path.as_str(), 200, sum.as_bytes().to_vec()));
        }
        files.push((archive_path.as_str(), 200, archive));
        serve(files)
    }

    fn serve_release(version: &str) -> (Url, Requests) {
        let dir = tempfile::tempdir().unwrap();
        let archive = build_archive(dir.path(), version);
        let hex = sha256_hex(&archive);
        let arch = std::env::consts::ARCH;
        let sum = format!("{hex}  saku-{arch}.tar.gz\n");
        serve_release_parts(version, archive, Some(&sum))
    }

    #[test]
    fn checks_latest_release() {
        let (url, _) = serve_release("9.9.9");
        let report = check_with_base(url.as_str()).unwrap();
        assert!(report.update_available);
        assert_eq!(report.latest_version, "9.9.9");
        assert_eq!(report.current_version, env!("CARGO_PKG_VERSION"));

        let (url, _) = serve_release(env!("CARGO_PKG_VERSION"));
        let report = check_with_base(url.as_str()).unwrap();
        assert!(!report.update_available);
    }

    #[test]
    fn updates_files_from_release_archive() {
        let (url, requests) = serve_release("9.9.9");
        let prefix = tempfile::tempdir().unwrap();
        fs::create_dir_all(prefix.path().join("bin")).unwrap();
        fs::write(prefix.path().join(BIN_FILE), b"old binary").unwrap();
        fs::create_dir_all(prefix.path().join("share/man/man1")).unwrap();
        fs::write(prefix.path().join(DATA_FILES[0]), b"old man").unwrap();

        let report =
            run_with_base(Some(prefix.path()), url.as_str(), std::env::consts::ARCH).unwrap();
        assert!(report.updated);
        assert_eq!(report.latest_version, "9.9.9");
        assert_eq!(report.path, prefix.path().join(BIN_FILE).to_string_lossy());

        let binary = fs::read(prefix.path().join(BIN_FILE)).unwrap();
        assert!(String::from_utf8_lossy(&binary).contains("9.9.9"));
        assert_eq!(
            fs::metadata(prefix.path().join(BIN_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert_eq!(
            fs::read_to_string(prefix.path().join(DATA_FILES[0])).unwrap(),
            "new share/man/man1/saku.1 9.9.9"
        );
        assert_eq!(
            fs::metadata(prefix.path().join(DATA_FILES[0]))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        assert_no_update_artifacts(prefix.path());
        let requests = requests.lock().unwrap();
        assert!(requests.iter().any(|path| path.ends_with(".sha256")));
        assert!(requests.iter().any(|path| path.ends_with(".tar.gz")));
    }

    fn assert_installed_files_unchanged(prefix: &Path) {
        assert_eq!(fs::read(prefix.join(BIN_FILE)).unwrap(), b"old binary");
        assert_eq!(fs::read(prefix.join(DATA_FILES[0])).unwrap(), b"old man");
    }

    fn assert_no_update_artifacts(root: &Path) {
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let name = entry.file_name();
                let name = name.to_string_lossy();
                assert!(
                    !name.ends_with(".tmp") && !name.ends_with(".bak"),
                    "leftover update artifact: {}",
                    path.display()
                );
                if entry.file_type().unwrap().is_dir() {
                    pending.push(path);
                }
            }
        }
    }

    fn prepare_installed_prefix() -> tempfile::TempDir {
        let prefix = tempfile::tempdir().unwrap();
        fs::create_dir_all(prefix.path().join("bin")).unwrap();
        fs::write(prefix.path().join(BIN_FILE), b"old binary").unwrap();
        fs::create_dir_all(prefix.path().join("share/man/man1")).unwrap();
        fs::write(prefix.path().join(DATA_FILES[0]), b"old man").unwrap();
        prefix
    }

    #[test]
    fn rejects_checksum_mismatch_without_touching_installed_files() {
        let dir = tempfile::tempdir().unwrap();
        let archive = build_archive(dir.path(), "9.9.9");
        let wrong = "0".repeat(64);
        let arch = std::env::consts::ARCH;
        let sum = format!("{wrong}  saku-{arch}.tar.gz\n");
        let (url, requests) = serve_release_parts("9.9.9", archive, Some(&sum));
        let prefix = prepare_installed_prefix();

        let err =
            run_with_base(Some(prefix.path()), url.as_str(), std::env::consts::ARCH).unwrap_err();
        assert!(
            err.to_string().contains("checksum"),
            "unexpected error: {err}"
        );
        assert_installed_files_unchanged(prefix.path());
        assert!(
            requests
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with(".tar.gz"))
        );
    }

    #[test]
    fn rejects_checksum_for_a_different_archive_name() {
        let dir = tempfile::tempdir().unwrap();
        let archive = build_archive(dir.path(), "9.9.9");
        let hex = sha256_hex(&archive);
        let arch = std::env::consts::ARCH;
        let sum = format!("{hex}  saku-other-{arch}.tar.gz\n");
        let (url, requests) = serve_release_parts("9.9.9", archive, Some(&sum));
        let prefix = prepare_installed_prefix();

        let err =
            run_with_base(Some(prefix.path()), url.as_str(), std::env::consts::ARCH).unwrap_err();
        assert!(
            err.to_string().contains("invalid checksum file"),
            "unexpected error: {err}"
        );
        assert_installed_files_unchanged(prefix.path());
        assert!(
            !requests
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with(".tar.gz"))
        );
    }

    #[test]
    fn rejects_extra_checksum_lines_without_touching_installed_files() {
        let dir = tempfile::tempdir().unwrap();
        let archive = build_archive(dir.path(), "9.9.9");
        let hex = sha256_hex(&archive);
        let arch = std::env::consts::ARCH;
        let sum = format!("{hex}  saku-{arch}.tar.gz\n{hex}  saku-{arch}.tar.gz\n");
        let (url, requests) = serve_release_parts("9.9.9", archive, Some(&sum));
        let prefix = prepare_installed_prefix();

        let err =
            run_with_base(Some(prefix.path()), url.as_str(), std::env::consts::ARCH).unwrap_err();
        assert!(
            err.to_string().contains("invalid checksum file"),
            "unexpected error: {err}"
        );
        assert_installed_files_unchanged(prefix.path());
        assert!(
            !requests
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with(".tar.gz"))
        );
    }

    #[test]
    fn rejects_invalid_checksum_file_without_touching_installed_files() {
        let dir = tempfile::tempdir().unwrap();
        let archive = build_archive(dir.path(), "9.9.9");
        let (url, requests) = serve_release_parts("9.9.9", archive, Some("not a checksum\n"));
        let prefix = prepare_installed_prefix();

        let err =
            run_with_base(Some(prefix.path()), url.as_str(), std::env::consts::ARCH).unwrap_err();
        assert!(
            err.to_string().contains("invalid checksum file"),
            "unexpected error: {err}"
        );
        assert_installed_files_unchanged(prefix.path());
        assert!(
            !requests
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with(".tar.gz"))
        );
    }

    #[test]
    fn rejects_missing_checksum_file_without_touching_installed_files() {
        let dir = tempfile::tempdir().unwrap();
        let archive = build_archive(dir.path(), "9.9.9");
        let (url, requests) = serve_release_parts("9.9.9", archive, None);
        let prefix = prepare_installed_prefix();

        let err =
            run_with_base(Some(prefix.path()), url.as_str(), std::env::consts::ARCH).unwrap_err();
        assert!(
            err.to_string().contains(".sha256"),
            "unexpected error: {err}"
        );
        assert_installed_files_unchanged(prefix.path());
        assert!(
            !requests
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with(".tar.gz"))
        );
    }

    #[test]
    fn skips_download_when_release_is_not_newer() {
        let (url, requests) = serve_release(env!("CARGO_PKG_VERSION"));
        let prefix = tempfile::tempdir().unwrap();
        fs::create_dir_all(prefix.path().join("bin")).unwrap();
        fs::write(prefix.path().join(BIN_FILE), b"keep me").unwrap();

        let report =
            run_with_base(Some(prefix.path()), url.as_str(), std::env::consts::ARCH).unwrap();
        assert!(!report.updated);
        assert_eq!(fs::read(prefix.path().join(BIN_FILE)).unwrap(), b"keep me");
        assert!(
            !requests
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.contains("/download/"))
        );
    }

    #[test]
    fn rejects_dangerous_archive_entries_before_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let dist = dir.path().join("dist");
        fs::create_dir_all(&dist).unwrap();
        fs::write(dist.join("evil"), b"evil").unwrap();

        let traversal = dir.path().join("traversal.tar.gz");
        assert!(
            Command::new("tar")
                .arg("-czf")
                .arg(&traversal)
                .arg("-C")
                .arg(&dist)
                .arg("--transform=s|^evil$|../evil|")
                .arg("evil")
                .status()
                .unwrap()
                .success()
        );
        let dest = dir.path().join("dest-traversal");
        fs::create_dir_all(&dest).unwrap();
        let err = extract_archive(&traversal, &dest).unwrap_err();
        assert!(
            err.to_string().contains("parent directory"),
            "unexpected error: {err}"
        );
        assert!(!dir.path().join("evil").exists());
        assert!(!dest.join("evil").exists());

        let absolute_target = dir.path().join("absolute-evil");
        let absolute = dir.path().join("absolute.tar.gz");
        let transform = format!("--transform=s|^evil$|{}|", absolute_target.display());
        assert!(
            Command::new("tar")
                .arg("-czf")
                .arg(&absolute)
                .arg("-C")
                .arg(&dist)
                .arg(transform)
                .arg("evil")
                .status()
                .unwrap()
                .success()
        );
        let dest = dir.path().join("dest-absolute");
        fs::create_dir_all(&dest).unwrap();
        let err = extract_archive(&absolute, &dest).unwrap_err();
        assert!(
            err.to_string().contains("absolute path"),
            "unexpected error: {err}"
        );
        assert!(!absolute_target.exists());

        let link_dist = dir.path().join("link-dist");
        fs::create_dir_all(&link_dist).unwrap();
        std::os::unix::fs::symlink("target", link_dist.join("link")).unwrap();
        let symlink_archive = dir.path().join("symlink.tar.gz");
        assert!(
            Command::new("tar")
                .arg("-czf")
                .arg(&symlink_archive)
                .arg("-C")
                .arg(&link_dist)
                .arg("link")
                .status()
                .unwrap()
                .success()
        );
        let dest = dir.path().join("dest-symlink");
        fs::create_dir_all(&dest).unwrap();
        let err = extract_archive(&symlink_archive, &dest).unwrap_err();
        assert!(
            err.to_string().contains("unsupported entry type"),
            "unexpected error: {err}"
        );
        assert!(!dest.join("link").exists());
    }

    #[test]
    fn rejects_corrupt_archive_before_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("broken.tar.gz");
        fs::write(&archive, b"not a gzip archive").unwrap();
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        let err = extract_archive(&archive, &dest).unwrap_err();
        assert!(
            err.to_string().contains("cannot inspect"),
            "unexpected error: {err}"
        );
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[test]
    fn accepts_regular_archive_with_spaces_in_member_names() {
        let dir = tempfile::tempdir().unwrap();
        let archive = build_archive_with(dir.path(), "9.9.9", |dist| {
            let spaced = dist.join("share/with space");
            fs::create_dir_all(&spaced).unwrap();
            fs::write(spaced.join("file name"), b"ok").unwrap();
        });
        let archive_path = dir.path().join("release.tar.gz");
        fs::write(&archive_path, archive).unwrap();
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_archive(&archive_path, &dest).unwrap();
        assert_eq!(
            fs::read(dest.join("share/with space/file name")).unwrap(),
            b"ok"
        );
        assert!(dest.join(BIN_FILE).is_file());
    }

    #[test]
    fn validates_archive_entries_and_parses_listing() {
        let line = "-rw-r--r-- 1000/100          4 2026-12-21 16:02 share/a b/file name";
        let (kind, name) = parse_tar_listing_line(line).unwrap();
        assert_eq!(kind, '-');
        assert_eq!(name, "share/a b/file name");

        assert!(validate_archive_entry('-', "bin/saku").is_ok());
        assert!(validate_archive_entry('d', "share/man").is_ok());
        assert!(validate_archive_entry('-', "share/with spaces/file name").is_ok());
        for kind in ['l', 'h', 'b', 'c', 'p', 's'] {
            assert!(
                validate_archive_entry(kind, "entry").is_err(),
                "accepted entry type {kind}"
            );
        }
        for name in [
            "/etc/passwd",
            "..",
            "../evil",
            "bin/../../evil",
            "./../evil",
        ] {
            assert!(
                validate_archive_entry('-', name).is_err(),
                "accepted unsafe path {name}"
            );
        }
    }

    #[test]
    fn verify_staged_files_rejects_symlinks_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for file in std::iter::once(BIN_FILE).chain(DATA_FILES) {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"ok").unwrap();
        }
        verify_staged_files(root).unwrap();

        let target = root.join("real-binary");
        fs::write(&target, b"ok").unwrap();
        fs::remove_file(root.join(BIN_FILE)).unwrap();
        std::os::unix::fs::symlink(&target, root.join(BIN_FILE)).unwrap();
        let err = verify_staged_files(root).unwrap_err();
        assert!(
            err.to_string().contains("invalid file"),
            "unexpected error: {err}"
        );

        fs::remove_file(root.join(BIN_FILE)).unwrap();
        fs::write(root.join(BIN_FILE), b"ok").unwrap();
        fs::remove_file(root.join(DATA_FILES[0])).unwrap();
        fs::create_dir(root.join(DATA_FILES[0])).unwrap();
        let err = verify_staged_files(root).unwrap_err();
        assert!(
            err.to_string().contains("invalid file"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_archive_with_symlink_without_touching_installed_files() {
        let dir = tempfile::tempdir().unwrap();
        let archive = build_archive_with(dir.path(), "9.9.9", |dist| {
            std::os::unix::fs::symlink("target", dist.join("share/evil-link")).unwrap();
        });
        let hex = sha256_hex(&archive);
        let arch = std::env::consts::ARCH;
        let sum = format!("{hex}  saku-{arch}.tar.gz\n");
        let (url, requests) = serve_release_parts("9.9.9", archive, Some(&sum));
        let prefix = prepare_installed_prefix();

        let err =
            run_with_base(Some(prefix.path()), url.as_str(), std::env::consts::ARCH).unwrap_err();
        assert!(
            err.to_string().contains("unsupported entry type"),
            "unexpected error: {err}"
        );
        assert_installed_files_unchanged(prefix.path());
        assert!(
            requests
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with(".tar.gz"))
        );
    }

    fn stage_new_tree(root: &Path) {
        for file in std::iter::once(BIN_FILE).chain(DATA_FILES) {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("new {file}")).unwrap();
        }
    }

    #[test]
    fn install_tree_rolls_back_when_a_destination_fails() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("staged");
        stage_new_tree(&staged);
        let prefix = prepare_installed_prefix();
        fs::remove_file(prefix.path().join(BIN_FILE)).unwrap();
        fs::create_dir(prefix.path().join(BIN_FILE)).unwrap();
        fs::write(prefix.path().join(BIN_FILE).join("keep"), b"keep").unwrap();

        let err = install_tree(&staged, prefix.path()).unwrap_err();
        assert!(
            err.to_string().contains("is a directory"),
            "unexpected error: {err}"
        );
        assert_eq!(
            fs::read(prefix.path().join(DATA_FILES[0])).unwrap(),
            b"old man"
        );
        for file in &DATA_FILES[1..] {
            assert!(
                !prefix.path().join(file).exists(),
                "unexpected partial install of {file}"
            );
        }
        assert!(prefix.path().join(BIN_FILE).is_dir());
        assert_eq!(
            fs::read(prefix.path().join(BIN_FILE).join("keep")).unwrap(),
            b"keep"
        );
        assert_no_update_artifacts(prefix.path());
    }

    #[test]
    fn install_tree_leaves_existing_files_when_staging_fails() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("staged");
        stage_new_tree(&staged);
        let prefix = prepare_installed_prefix();
        fs::create_dir_all(prefix.path().join("share")).unwrap();
        fs::write(prefix.path().join("share/fish"), b"blocker").unwrap();

        let err = install_tree(&staged, prefix.path()).unwrap_err();
        assert!(
            err.to_string().contains("cannot create"),
            "unexpected error: {err}"
        );
        assert_installed_files_unchanged(prefix.path());
        assert_eq!(
            fs::read(prefix.path().join("share/fish")).unwrap(),
            b"blocker"
        );
        assert_no_update_artifacts(prefix.path());
    }

    #[test]
    fn parses_checksums_and_versions() {
        let archive = "saku-x86_64.tar.gz";
        let valid = "ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let lower = valid.to_ascii_lowercase();
        assert_eq!(
            parse_sha256(&format!("{valid}  {archive}\n"), archive),
            Some(lower.clone())
        );
        // A bare checksum and sha256sum's binary-mode marker are accepted.
        assert_eq!(parse_sha256(valid, archive), Some(lower.clone()));
        assert_eq!(
            parse_sha256(&format!("{valid} *{archive}\n"), archive),
            Some(lower.clone())
        );
        // A filename for another archive is rejected even when the digest is valid.
        assert_eq!(
            parse_sha256(&format!("{valid}  saku-aarch64.tar.gz\n"), archive),
            None
        );
        // Extra fields, extra lines and blank lines are malformed.
        assert_eq!(
            parse_sha256(&format!("{valid}  {archive} extra\n"), archive),
            None
        );
        assert_eq!(
            parse_sha256(
                &format!("{valid}  {archive}\n{valid}  {archive}\n"),
                archive
            ),
            None
        );
        assert_eq!(
            parse_sha256(&format!("\n{valid}  {archive}\n"), archive),
            None
        );
        assert_eq!(parse_sha256("not a checksum", archive), None);
        assert_eq!(parse_sha256("", archive), None);
        assert!(version_is_newer("0.2.0", "0.1.1"));
        assert!(!version_is_newer("0.1.1", "0.1.1"));
        assert!(!version_is_newer("0.1.0", "0.1.1"));
    }
}
