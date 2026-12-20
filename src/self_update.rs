//! Update the running saku binary from its GitHub releases.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use reqwest::Url;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Serialize;

use crate::download::{Checksum, Fetcher, Job, Settings, runtime};
use crate::error::{Error, Result};

const DEFAULT_RELEASES: &str = "https://github.com/imnyang/saku/releases";
/// Minisign Ed25519 public key baked in at build time. Provision it with the
/// `SAKU_MINISIGN_PUBKEY` environment variable (the base64 line of a minisign
/// public key file, or the full two-line file). Builds without it refuse to
/// self-update rather than falling back to hash-only verification.
const MINISIGN_PUBKEY: Option<&str> = option_env!("SAKU_MINISIGN_PUBKEY");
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
    run_with_base_and_key(prefix, base, arch, None)
}

fn run_with_base_and_key(
    prefix: Option<&Path>,
    base: &str,
    arch: &str,
    key: Option<&MinisignPublicKey>,
) -> Result<UpdateReport> {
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

    let key = match key {
        Some(key) => *key,
        None => configured_public_key().map_err(update_error)?,
    };
    let base = base.trim_end_matches('/');
    let archive_name = format!("saku-{arch}.tar.gz");
    let archive_url = Url::parse(&format!("{base}/latest/download/{archive_name}"))
        .map_err(|err| update_error(format!("invalid release URL: {err}")))?;
    let checksum_url = Url::parse(&format!("{base}/latest/download/{archive_name}.sha256"))
        .map_err(|err| update_error(format!("invalid release URL: {err}")))?;
    let signature_url = Url::parse(&format!("{base}/latest/download/{archive_name}.minisig"))
        .map_err(|err| update_error(format!("invalid release URL: {err}")))?;

    let work = tempfile::Builder::new().prefix("saku-update-").tempdir()?;
    let archive = work.path().join(&archive_name);
    download_release(&checksum_url, &signature_url, &archive_url, &archive, &key)?;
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

fn download_release(
    checksum_url: &Url,
    signature_url: &Url,
    archive_url: &Url,
    target: &Path,
    public_key: &MinisignPublicKey,
) -> Result<()> {
    let runtime = runtime()?;
    runtime.block_on(async {
        let fetcher = Fetcher::new(Settings {
            max_connections: 2,
            ..Settings::default()
        })
        .map_err(|err| update_error(format!("cannot initialize downloader: {err}")))?;
        let signature = fetcher
            .bytes(signature_url, 16 * 1024)
            .await
            .map_err(|err| {
                update_error(format!(
                    "cannot download release signature {signature_url}: {err}; \
                     refusing to update without a valid signature"
                ))
            })?;
        let signature = std::str::from_utf8(&signature)
            .map_err(|_| update_error(format!("invalid signature file at {signature_url}")))?;
        let signature = parse_minisign_signature(signature)
            .ok_or_else(|| update_error(format!("invalid signature file at {signature_url}")))?;

        let sum = fetcher
            .bytes(checksum_url, 4096)
            .await
            .map_err(|err| update_error(format!("cannot download {checksum_url}: {err}")))?;
        let text = std::str::from_utf8(&sum)
            .map_err(|_| update_error(format!("invalid checksum file at {checksum_url}")))?;
        let hex = parse_sha256(text)
            .ok_or_else(|| update_error(format!("invalid checksum file at {checksum_url}")))?;
        let checksum = Checksum::new("sha256", &hex)
            .ok_or_else(|| update_error(format!("invalid checksum file at {checksum_url}")))?;
        let name = archive_url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .unwrap_or("saku.tar.gz")
            .to_string();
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

        let archive = fs::read(target)
            .map_err(|err| update_error(format!("cannot read downloaded archive: {err}")))?;
        verify_minisign(public_key, &archive, &signature).map_err(|reason| {
            update_error(format!(
                "release signature verification failed for {archive_url}: {reason}"
            ))
        })
    })
}

fn configured_public_key() -> std::result::Result<MinisignPublicKey, String> {
    parse_configured_public_key(MINISIGN_PUBKEY)
}

fn parse_configured_public_key(
    value: Option<&str>,
) -> std::result::Result<MinisignPublicKey, String> {
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
        return Err(String::from(
            "this build has no release signing key configured \
             (rebuild with SAKU_MINISIGN_PUBKEY set); \
             refusing to self-update without signature verification",
        ));
    };
    match parse_public_key(value) {
        Some(key) => Ok(key),
        None => Err(String::from(
            "SAKU_MINISIGN_PUBKEY is not a valid minisign Ed25519 public key",
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MinisignPublicKey {
    key_id: [u8; 8],
    key: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MinisignAlgorithm {
    Legacy,
    Prehashed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MinisignSignature {
    algorithm: MinisignAlgorithm,
    key_id: [u8; 8],
    signature: [u8; 64],
    trusted_comment: String,
    global_signature: [u8; 64],
}

fn parse_public_key(text: &str) -> Option<MinisignPublicKey> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.next()?;
    let encoded = if first.starts_with("untrusted comment:") {
        lines.next()?
    } else {
        first
    };
    let bytes = decode_base64(encoded)?;
    if bytes.len() != 42 || &bytes[..2] != b"Ed" {
        return None;
    }
    let key_id: [u8; 8] = bytes[2..10].try_into().ok()?;
    let key: [u8; 32] = bytes[10..42].try_into().ok()?;
    Some(MinisignPublicKey { key_id, key })
}

fn parse_minisign_signature(text: &str) -> Option<MinisignSignature> {
    let mut lines = text.lines();
    if !lines.next()?.starts_with("untrusted comment: ") {
        return None;
    }
    let bytes = decode_base64(lines.next()?.trim())?;
    if bytes.len() != 2 + 8 + 64 {
        return None;
    }
    let algorithm = match &bytes[..2] {
        b"Ed" => MinisignAlgorithm::Legacy,
        b"ED" => MinisignAlgorithm::Prehashed,
        _ => return None,
    };
    let key_id: [u8; 8] = bytes[2..10].try_into().ok()?;
    let signature: [u8; 64] = bytes[10..74].try_into().ok()?;
    let trusted_comment = lines.next()?.strip_prefix("trusted comment: ")?.to_string();
    let global_signature = decode_base64(lines.next()?.trim())?;
    if global_signature.len() != 64 {
        return None;
    }
    let global_signature: [u8; 64] = global_signature.try_into().ok()?;
    if lines.any(|line| !line.trim().is_empty()) {
        return None;
    }
    Some(MinisignSignature {
        algorithm,
        key_id,
        signature,
        trusted_comment,
        global_signature,
    })
}

fn verify_minisign(
    public_key: &MinisignPublicKey,
    data: &[u8],
    signature: &MinisignSignature,
) -> std::result::Result<(), String> {
    if signature.key_id != public_key.key_id {
        return Err("signature was made with a different key".to_string());
    }
    let message = match signature.algorithm {
        MinisignAlgorithm::Legacy => data.to_vec(),
        MinisignAlgorithm::Prehashed => blake2b512(data).to_vec(),
    };
    verify_ed25519(&public_key.key, &message, &signature.signature)
        .map_err(|()| "archive signature does not match".to_string())?;
    let mut global_message =
        Vec::with_capacity(signature.signature.len() + signature.trusted_comment.len());
    global_message.extend_from_slice(&signature.signature);
    global_message.extend_from_slice(signature.trusted_comment.as_bytes());
    verify_ed25519(
        &public_key.key,
        &global_message,
        &signature.global_signature,
    )
    .map_err(|()| "trusted comment signature does not match".to_string())?;
    Ok(())
}

fn verify_ed25519(
    public_key: &[u8; 32],
    message: &[u8],
    signature: &[u8; 64],
) -> std::result::Result<(), ()> {
    UnparsedPublicKey::new(&ED25519, &public_key[..])
        .verify(message, &signature[..])
        .map_err(|_| ())
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || (bytes.len() & 3) != 0 {
        return None;
    }
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    let chunk_count = bytes.len() / 4;
    for index in 0..chunk_count {
        let chunk = &bytes[index * 4..index * 4 + 4];
        let last = index + 1 == chunk_count;
        let v0 = base64_value(chunk[0])?;
        let v1 = base64_value(chunk[1])?;
        let (v2, v3, sextets) = match (chunk[2], chunk[3]) {
            (b'=', b'=') if last => (0, 0, 2),
            (value, b'=') if last => (base64_value(value)?, 0, 3),
            (third, fourth) => (base64_value(third)?, base64_value(fourth)?, 4),
        };
        output.push((v0 << 2) | (v1 >> 4));
        if sextets >= 3 {
            output.push((v1 << 4) | (v2 >> 2));
        }
        if sextets == 4 {
            output.push((v2 << 6) | v3);
        }
    }
    Some(output)
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// BLAKE2b-512, used by prehashed minisign (`ED`) signatures.
fn blake2b512(data: &[u8]) -> [u8; 64] {
    const IV: [u64; 8] = [
        0x6a09_e667_f3bc_c908,
        0xbb67_ae85_84ca_a73b,
        0x3c6e_f372_fe94_f82b,
        0xa54f_f53a_5f1d_36f1,
        0x510e_527f_ade6_82d1,
        0x9b05_688c_2b3e_6c1f,
        0x1f83_d9ab_fb41_bd6b,
        0x5be0_cd19_137e_2179,
    ];
    const SIGMA: [[usize; 16]; 12] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
        [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
        [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
        [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
        [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
        [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
        [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
        [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
        [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    ];

    fn mix(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
        v[d] = (v[d] ^ v[a]).rotate_right(32);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(24);
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
        v[d] = (v[d] ^ v[a]).rotate_right(16);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(63);
    }

    fn compress(h: &mut [u64; 8], block: &[u8; 128], counter: u128, last: bool) {
        let mut m = [0u64; 16];
        for (index, word) in m.iter_mut().enumerate() {
            let start = index * 8;
            let bytes: [u8; 8] = block[start..start + 8]
                .try_into()
                .expect("chunk is 8 bytes");
            *word = u64::from_le_bytes(bytes);
        }
        let mut v = [0u64; 16];
        v[..8].copy_from_slice(h);
        v[8..].copy_from_slice(&IV);
        v[12] ^= counter as u64;
        v[13] ^= (counter >> 64) as u64;
        if last {
            v[14] = !v[14];
        }
        for s in &SIGMA {
            mix(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            mix(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            mix(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            mix(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
            mix(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            mix(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            mix(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            mix(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }
        for (index, word) in h.iter_mut().enumerate() {
            *word ^= v[index] ^ v[index + 8];
        }
    }

    let mut h = IV;
    // Unkeyed, 64-byte digest: fanout=1, depth=1, key length=0, digest length=64.
    h[0] ^= 0x0101_0040;
    let mut offset = 0usize;
    let mut counter = 0u128;
    while data.len().saturating_sub(offset) > 128 {
        let block: [u8; 128] = data[offset..offset + 128]
            .try_into()
            .expect("block is 128 bytes");
        counter += 128;
        compress(&mut h, &block, counter, false);
        offset += 128;
    }
    let remaining = &data[offset..];
    let mut block = [0u8; 128];
    block[..remaining.len()].copy_from_slice(remaining);
    counter += remaining.len() as u128;
    compress(&mut h, &block, counter, true);

    let mut output = [0u8; 64];
    for (index, word) in h.iter().enumerate() {
        output[index * 8..index * 8 + 8].copy_from_slice(&word.to_le_bytes());
    }
    output
}

fn parse_sha256(text: &str) -> Option<String> {
    let hex = text.split_whitespace().next()?;
    (hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| hex.to_ascii_lowercase())
}

fn extract_archive(archive: &Path, dest: &Path) -> Result<()> {
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .arg("--no-same-owner")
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

fn verify_staged_files(root: &Path) -> Result<()> {
    for file in std::iter::once(BIN_FILE).chain(DATA_FILES) {
        if !root.join(file).is_file() {
            return Err(update_error(format!(
                "release archive is incomplete: missing {file}"
            )));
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

fn install_tree(staged: &Path, prefix: &Path) -> Result<()> {
    for file in DATA_FILES {
        install_file(&staged.join(file), &prefix.join(file), 0o644)?;
    }
    install_file(&staged.join(BIN_FILE), &prefix.join(BIN_FILE), 0o755)
}

fn install_file(source: &Path, dest: &Path, mode: u32) -> Result<()> {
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
    let temp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| -> io::Result<()> {
        let mut input = File::open(source)?;
        let mut output = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&temp)?;
        io::copy(&mut input, &mut output)?;
        output.sync_all()?;
        output.set_permissions(fs::Permissions::from_mode(mode))?;
        drop(output);
        fs::rename(&temp, dest)
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&temp);
        return Err(update_error(format!(
            "cannot replace {}: {err}{}",
            dest.display(),
            hint_permission(&err)
        )));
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
    use ring::signature::Ed25519KeyPair;
    use sha2::{Digest, Sha256};

    const TEST_SEED: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
    const TEST_PUBLIC_KEY: &str =
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    const TEST_KEY_ID: [u8; 8] = [0x53, 0x41, 0x4b, 0x55, 0x00, 0x00, 0x00, 0x04];

    fn hex(data: &[u8]) -> String {
        data.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn decode_hex(text: &str) -> Vec<u8> {
        assert_eq!(text.len() & 1, 0);
        let bytes = text.as_bytes();
        let mut output = Vec::with_capacity(bytes.len() / 2);
        for index in (0..bytes.len()).step_by(2) {
            let high = (bytes[index] as char).to_digit(16).unwrap() as u8;
            let low = (bytes[index + 1] as char).to_digit(16).unwrap() as u8;
            output.push((high << 4) | low);
        }
        output
    }

    fn sha256_hex(data: &[u8]) -> String {
        hex(&Sha256::digest(data))
    }

    fn base64_encode(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0];
            let b1 = chunk.get(1).copied().unwrap_or(0);
            let b2 = chunk.get(2).copied().unwrap_or(0);
            output.push(TABLE[(b0 >> 2) as usize] as char);
            output.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            if chunk.len() > 1 {
                output.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
            } else {
                output.push('=');
            }
            if chunk.len() > 2 {
                output.push(TABLE[(b2 & 0x3f) as usize] as char);
            } else {
                output.push('=');
            }
        }
        output
    }

    fn test_public_key() -> MinisignPublicKey {
        let key: [u8; 32] = decode_hex(TEST_PUBLIC_KEY).try_into().unwrap();
        MinisignPublicKey {
            key_id: TEST_KEY_ID,
            key,
        }
    }

    fn test_key_pair() -> Ed25519KeyPair {
        let seed = decode_hex(TEST_SEED);
        let public = decode_hex(TEST_PUBLIC_KEY);
        Ed25519KeyPair::from_seed_and_public_key(&seed, &public).unwrap()
    }

    fn sign_release(data: &[u8], algorithm: MinisignAlgorithm) -> String {
        let key_pair = test_key_pair();
        let message = match algorithm {
            MinisignAlgorithm::Legacy => data.to_vec(),
            MinisignAlgorithm::Prehashed => blake2b512(data).to_vec(),
        };
        let signature: [u8; 64] = key_pair.sign(&message).as_ref().try_into().unwrap();
        let trusted_comment = "timestamp:0\tfile:saku-test.tar.gz";
        let mut global_message = Vec::new();
        global_message.extend_from_slice(&signature);
        global_message.extend_from_slice(trusted_comment.as_bytes());
        let global_signature: [u8; 64] =
            key_pair.sign(&global_message).as_ref().try_into().unwrap();
        let mut signature_line = Vec::with_capacity(74);
        signature_line.extend_from_slice(match algorithm {
            MinisignAlgorithm::Legacy => b"Ed",
            MinisignAlgorithm::Prehashed => b"ED",
        });
        signature_line.extend_from_slice(&TEST_KEY_ID);
        signature_line.extend_from_slice(&signature);
        format!(
            "untrusted comment: signature from saku test key\n\
             {}\n\
             trusted comment: {trusted_comment}\n\
             {}\n",
            base64_encode(&signature_line),
            base64_encode(&global_signature)
        )
    }

    fn build_archive(root: &Path, version: &str) -> Vec<u8> {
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

    fn serve_release_custom(
        version: &str,
        make_signature: impl FnOnce(&[u8]) -> Option<String>,
    ) -> (Url, Requests) {
        let dir = tempfile::tempdir().unwrap();
        let archive = build_archive(dir.path(), version);
        let hex = sha256_hex(&archive);
        let arch = std::env::consts::ARCH;
        let tag_path = format!("/releases/tag/v{version}");
        let tag_location = tag_path.clone().into_bytes();
        let sum_path = format!("/latest/download/saku-{arch}.tar.gz.sha256");
        let sig_path = format!("/latest/download/saku-{arch}.tar.gz.minisig");
        let archive_path = format!("/latest/download/saku-{arch}.tar.gz");
        let sum = format!("{hex}  saku-{arch}.tar.gz\n").into_bytes();
        let signature = make_signature(&archive);
        let mut files: Vec<(&str, u16, Vec<u8>)> = vec![
            ("/latest", 302, tag_location),
            (tag_path.as_str(), 200, b"<html></html>".to_vec()),
            (sum_path.as_str(), 200, sum),
            (archive_path.as_str(), 200, archive),
        ];
        if let Some(signature) = signature {
            files.push((sig_path.as_str(), 200, signature.into_bytes()));
        }
        serve(files)
    }

    fn serve_release(version: &str) -> (Url, Requests) {
        serve_release_custom(version, |archive| {
            Some(sign_release(archive, MinisignAlgorithm::Prehashed))
        })
    }

    fn run_test(prefix: &Path, base: &str) -> Result<UpdateReport> {
        let key = test_public_key();
        run_with_base_and_key(Some(prefix), base, std::env::consts::ARCH, Some(&key))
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

        let report = run_test(prefix.path(), url.as_str()).unwrap();
        assert!(report.updated);
        assert_eq!(report.latest_version, "9.9.9");
        assert_eq!(report.path, prefix.path().join(BIN_FILE).to_string_lossy());

        let binary = fs::read(prefix.path().join(BIN_FILE)).unwrap();
        assert!(String::from_utf8_lossy(&binary).contains("9.9.9"));
        assert_ne!(
            fs::metadata(prefix.path().join(BIN_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
        assert_eq!(
            fs::read_to_string(prefix.path().join(DATA_FILES[0])).unwrap(),
            "new share/man/man1/saku.1 9.9.9"
        );
        let requests = requests.lock().unwrap();
        assert!(requests.iter().any(|path| path.ends_with(".tar.gz")));
        assert!(requests.iter().any(|path| path.ends_with(".minisig")));
    }

    #[test]
    fn refuses_update_when_signature_is_missing() {
        let (url, requests) = serve_release_custom("9.9.9", |_| None);
        let prefix = tempfile::tempdir().unwrap();
        fs::create_dir_all(prefix.path().join("bin")).unwrap();
        fs::write(prefix.path().join(BIN_FILE), b"keep me").unwrap();

        let err = run_test(prefix.path(), url.as_str()).unwrap_err();
        assert!(
            err.to_string().contains("signature"),
            "unexpected error: {err}"
        );
        assert_eq!(fs::read(prefix.path().join(BIN_FILE)).unwrap(), b"keep me");
        assert!(
            !requests
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with(".tar.gz"))
        );
    }

    #[test]
    fn refuses_update_when_signature_is_invalid() {
        let (url, requests) = serve_release_custom("9.9.9", |_| {
            Some("untrusted comment: invalid signature\nnot-base64\n".to_string())
        });
        let prefix = tempfile::tempdir().unwrap();
        fs::create_dir_all(prefix.path().join("bin")).unwrap();
        fs::write(prefix.path().join(BIN_FILE), b"keep me").unwrap();

        let err = run_test(prefix.path(), url.as_str()).unwrap_err();
        assert!(
            err.to_string().contains("invalid signature file"),
            "unexpected error: {err}"
        );
        assert_eq!(fs::read(prefix.path().join(BIN_FILE)).unwrap(), b"keep me");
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
    fn verifies_and_rejects_minisign_signatures() {
        let data = b"release archive bytes";
        let public_key = test_public_key();

        for algorithm in [MinisignAlgorithm::Legacy, MinisignAlgorithm::Prehashed] {
            let text = sign_release(data, algorithm);
            let signature = parse_minisign_signature(&text).unwrap();
            assert_eq!(signature.algorithm, algorithm);
            verify_minisign(&public_key, data, &signature).unwrap();

            assert!(verify_minisign(&public_key, b"other bytes", &signature).is_err());

            let mut wrong_key = public_key;
            wrong_key.key[0] ^= 1;
            assert!(verify_minisign(&wrong_key, data, &signature).is_err());

            let mut wrong_key_id = public_key;
            wrong_key_id.key_id[0] ^= 1;
            let reason = verify_minisign(&wrong_key_id, data, &signature).unwrap_err();
            assert!(reason.contains("different key"));

            let mut tampered = signature.clone();
            tampered.trusted_comment.push('!');
            let reason = verify_minisign(&public_key, data, &tampered).unwrap_err();
            assert!(reason.contains("trusted comment"));
        }

        let text = sign_release(data, MinisignAlgorithm::Prehashed);
        assert!(parse_minisign_signature(&format!("{text}extra\n")).is_none());
        assert!(parse_minisign_signature("not a signature").is_none());
    }

    #[test]
    fn parses_minisign_public_key() {
        let expected = test_public_key();
        let mut bytes = Vec::with_capacity(42);
        bytes.extend_from_slice(b"Ed");
        bytes.extend_from_slice(&TEST_KEY_ID);
        bytes.extend_from_slice(&expected.key);
        let encoded = base64_encode(&bytes);

        assert_eq!(parse_public_key(&encoded), Some(expected));
        let file = format!("untrusted comment: minisign public key 53414B5500000004\n{encoded}\n");
        assert_eq!(parse_public_key(&file), Some(expected));

        let missing = parse_configured_public_key(None).unwrap_err();
        assert!(missing.contains("SAKU_MINISIGN_PUBKEY"));
        let empty = parse_configured_public_key(Some("  ")).unwrap_err();
        assert!(empty.contains("SAKU_MINISIGN_PUBKEY"));
        let invalid = parse_configured_public_key(Some("not a key")).unwrap_err();
        assert!(invalid.contains("SAKU_MINISIGN_PUBKEY"));
        assert_eq!(
            parse_configured_public_key(Some(encoded.as_str())).unwrap(),
            expected
        );

        let mut wrong_algorithm = bytes.clone();
        wrong_algorithm[0] = b'X';
        assert_eq!(parse_public_key(&base64_encode(&wrong_algorithm)), None);
        assert_eq!(parse_public_key("!!!"), None);
    }

    #[test]
    fn hashes_blake2b_vectors() {
        assert_eq!(
            hex(&blake2b512(b"")),
            "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419\
             d25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce"
        );
        assert_eq!(
            hex(&blake2b512(b"abc")),
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d1\
             7d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
        let long: Vec<u8> = (0u8..=255).collect();
        assert_eq!(
            hex(&blake2b512(&long)),
            "1ecc896f34d3f9cac484c73f75f6a5fb58ee6784be41b35f46067b9c65c63a67\
             94d3d744112c653f73dd7deb6666204c5a9bfa5b46081fc10fdbe7884fa5cbf8"
        );
    }

    #[test]
    fn parses_checksums_and_versions() {
        assert_eq!(
            parse_sha256(
                "ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789  file\n"
            ),
            Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789".into())
        );
        assert_eq!(parse_sha256("not a checksum"), None);
        assert!(version_is_newer("0.2.0", "0.1.1"));
        assert!(!version_is_newer("0.1.1", "0.1.1"));
        assert!(!version_is_newer("0.1.0", "0.1.1"));
    }
}
