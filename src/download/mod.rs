//! Rust-side I/O layer: parallel downloads with streaming checksum checks.
//!
//! This layer only ever *pre-fills* locations libzypp reads from. libzypp still
//! performs every trust decision (repository signatures, package signatures,
//! checksums), and anything that could not be fetched here is simply left for
//! libzypp to download itself. A failure in this module is therefore never
//! fatal to a command.

pub mod metadata;
pub mod mirrorlist;
pub mod package;
pub mod repomd;

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::{StatusCode, Url, header};
use serde::Deserialize;
use sha2::{Digest, Sha256, Sha384, Sha512};
use tokio::sync::Semaphore;

use crate::backend::{Event, EventSink};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum time without receiving any data before a mirror is given up.
const STALL_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REDIRECTS: usize = 10;
/// Responses slower than this are logged with `SAKU_TIMING=1`.
const SLOW_RESPONSE: Duration = Duration::from_secs(2);
/// Pauses before asking a temporarily overloaded server again.
const BUSY_BACKOFF: [Duration; 2] = [Duration::from_millis(300), Duration::from_millis(1000)];

/// Transfer settings, provided by the bridge from libzypp's configuration.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Settings {
    pub max_connections: usize,
    /// A bandwidth limit is configured, which only libzypp implements.
    #[serde(default)]
    pub throttled: bool,
    /// Headers libzypp sends to openSUSE's redirectors for mirror selection.
    #[serde(default)]
    pub opensuse_headers: HashMap<String, String>,
}

impl Settings {
    /// Whether this layer may run at all. Setups it does not implement
    /// (bandwidth limits) are left entirely to libzypp.
    pub fn enabled(&self) -> bool {
        self.enabled_with(std::env::var_os("SAKU_DOWNLOADER").as_deref())
    }

    fn enabled_with(&self, downloader_override: Option<&std::ffi::OsStr>) -> bool {
        !self.throttled && downloader_override != Some(std::ffi::OsStr::new("libzypp"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checksum {
    kind: ChecksumKind,
    hex: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChecksumKind {
    Sha256,
    Sha384,
    Sha512,
}

impl Checksum {
    /// Returns `None` for algorithms this layer does not handle or malformed digests.
    pub fn new(kind: &str, hex: &str) -> Option<Self> {
        let (kind, expected_len) = match kind.to_ascii_lowercase().as_str() {
            "sha256" => (ChecksumKind::Sha256, 64),
            "sha384" => (ChecksumKind::Sha384, 96),
            "sha512" => (ChecksumKind::Sha512, 128),
            _ => return None,
        };
        let hex = hex.trim().to_ascii_lowercase();
        (hex.len() == expected_len && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some(Self { kind, hex })
    }

    fn hasher(&self) -> Hasher {
        match self.kind {
            ChecksumKind::Sha256 => Hasher::Sha256(Sha256::new()),
            ChecksumKind::Sha384 => Hasher::Sha384(Sha384::new()),
            ChecksumKind::Sha512 => Hasher::Sha512(Sha512::new()),
        }
    }

    /// Whether `path` is a readable file with this checksum.
    pub fn matches_file(&self, path: &Path) -> bool {
        let Ok(mut file) = File::open(path) else {
            return false;
        };
        let mut hasher = self.hasher();
        let mut buffer = vec![0; 256 * 1024];
        loop {
            match file.read(&mut buffer) {
                Ok(0) => return hasher.finish() == self.hex,
                Ok(count) => hasher.update(&buffer[..count]),
                Err(_) => return false,
            }
        }
    }
}

enum Hasher {
    Sha256(Sha256),
    Sha384(Sha384),
    Sha512(Sha512),
}

impl Hasher {
    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha256(hasher) => hasher.update(data),
            Self::Sha384(hasher) => hasher.update(data),
            Self::Sha512(hasher) => hasher.update(data),
        }
    }

    fn finish(self) -> String {
        fn hex(bytes: &[u8]) -> String {
            bytes.iter().map(|byte| format!("{byte:02x}")).collect()
        }
        match self {
            Self::Sha256(hasher) => hex(&hasher.finalize()),
            Self::Sha384(hasher) => hex(&hasher.finalize()),
            Self::Sha512(hasher) => hex(&hasher.finalize()),
        }
    }
}

/// One file to download.
#[derive(Debug, Clone)]
pub struct Job {
    pub name: String,
    /// Equivalent sources; a failing one is replaced by the next best.
    pub urls: Vec<Url>,
    pub target: PathBuf,
    pub checksum: Checksum,
    pub size: Option<u64>,
}

#[derive(Debug)]
pub enum Progress {
    /// More bytes are expected than known so far.
    Expect(u64),
    Started {
        name: String,
        total: Option<u64>,
    },
    /// Bytes received so far by one file.
    FileProgress {
        name: String,
        received: u64,
    },
    Received(u64),
    /// Bytes of a failed attempt that will be transferred again.
    Discarded(u64),
    Finished(String),
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("not found")]
    NotFound,
    #[error("HTTP status {0}")]
    Status(StatusCode),
    #[error("{0}")]
    Http(#[from] reqwest::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("checksum mismatch")]
    Checksum,
    #[error("response is larger than expected")]
    TooLarge,
    #[error("bad redirect")]
    Redirect,
    #[error("no usable URL")]
    NoUrl,
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    #[error("invalid mirrorlist: {0}")]
    Invalid(String),
}

impl FetchError {
    fn from_join(err: tokio::task::JoinError) -> Self {
        Self::Io(std::io::Error::other(err))
    }
}

/// What is known about a mirror from the transfers so far.
#[derive(Default)]
struct MirrorLoad {
    active: usize,
    failures: usize,
    files: usize,
    bytes: u64,
    busy: Duration,
}

impl MirrorLoad {
    /// Latency and setup of a transfer, expressed as additional bytes.
    const FILE_OVERHEAD: u64 = 256 * 1024;
    /// Seconds per MiB a mirror has to beat before we prefer probing an
    /// untried one instead of reusing a mirror that already delivered.
    const PROBE_COST: f64 = 5.0;

    /// Relative cost of one more transfer; lower is better. Mirrors nobody
    /// tried yet are competitive in the first wave, but once a mirror has
    /// proven reasonably fast, reusing it beats probing yet another mirror.
    fn cost(&self) -> f64 {
        let share = (self.active + 1) as f64 * (self.failures + 1) as f64;
        if self.files == 0 {
            return if self.active + self.failures == 0 {
                Self::PROBE_COST
            } else {
                Self::PROBE_COST * share
            };
        }
        let work = self.bytes + self.files as u64 * Self::FILE_OVERHEAD;
        share * self.busy.as_secs_f64() / (work as f64 / 1e6)
    }
}

pub struct Fetcher {
    client: reqwest::Client,
    settings: Settings,
    connections: Semaphore,
    mirrors: Mutex<HashMap<String, MirrorLoad>>,
}

impl Fetcher {
    pub fn new(settings: Settings) -> Result<Self, FetchError> {
        let builder = reqwest::Client::builder()
            .user_agent(concat!("saku/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(STALL_TIMEOUT)
            // Redirects are followed by `get`, which controls what is sent on.
            .redirect(reqwest::redirect::Policy::none());
        let client = builder.build()?;
        Ok(Self {
            client,
            connections: Semaphore::new(settings.max_connections.max(1)),
            settings,
            mirrors: Mutex::default(),
        })
    }

    /// GET following redirects. The openSUSE headers carry an anonymous system
    /// id, so they are sent to openSUSE's redirectors only, never to mirrors.
    /// `extra_headers` (conditional requests, ranges) are also sent after a
    /// redirect, because they describe the file, not the host.
    async fn get(
        &self,
        url: &Url,
        extra_headers: &[(&str, &str)],
    ) -> Result<reqwest::Response, FetchError> {
        let mut url = url.clone();
        let mut backoff = BUSY_BACKOFF.iter();
        for _ in 0..=MAX_REDIRECTS {
            let mut request = self.client.get(url.clone());
            for (name, value) in extra_headers {
                request = request.header(*name, *value);
            }
            if matches!(
                url.host_str(),
                Some("download.opensuse.org" | "cdn.opensuse.org")
            ) {
                for (name, value) in &self.settings.opensuse_headers {
                    request = request.header(name, value);
                }
            }
            let started = Instant::now();
            let response = match request.try_clone() {
                // A server may close an idle connection just as it is reused.
                // That says nothing about the mirror, so simply ask again.
                Some(again) => match request.send().await {
                    Err(err) if !err.is_connect() && !err.is_timeout() => again.send().await?,
                    result => result?,
                },
                None => request.send().await?,
            };
            let status = response.status();
            if started.elapsed() >= SLOW_RESPONSE {
                log(format_args!(
                    "{} took {} ms to answer ({status})",
                    url.host_str().unwrap_or_default(),
                    started.elapsed().as_millis()
                ));
            }
            if status == StatusCode::NOT_MODIFIED {
                return Ok(response);
            }
            if status.is_success() {
                return Ok(response);
            }
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                let location = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or(FetchError::Redirect)?;
                url = redirect_target(&url, location)?;
                continue;
            }
            if matches!(status.as_u16(), 429 | 502 | 503 | 504)
                && let Some(pause) = backoff.next()
            {
                tokio::time::sleep(*pause).await;
                continue;
            }
            return Err(match status {
                StatusCode::NOT_FOUND | StatusCode::GONE => FetchError::NotFound,
                _ => FetchError::Status(status),
            });
        }
        Err(FetchError::Redirect)
    }

    /// Return the final URL after redirects without reading the response body.
    pub async fn redirected_url(&self, url: &Url) -> Result<Url, FetchError> {
        let _permit = self.connections.acquire().await.expect("never closed");
        let response = self.get(url, &[]).await?;
        Ok(response.url().clone())
    }

    async fn bytes_once(
        &self,
        url: &Url,
        extra_headers: &[(&str, &str)],
        limit: usize,
        accept_not_modified: bool,
    ) -> Result<Option<Vec<u8>>, FetchError> {
        let _permit = self.connections.acquire().await.expect("never closed");
        let response = self.get(url, extra_headers).await?;
        if accept_not_modified && response.status() == StatusCode::NOT_MODIFIED {
            return Ok(None);
        }
        read_limited(response, limit).await.map(Some)
    }

    /// Download a small file without a known checksum into memory.
    pub async fn bytes(&self, url: &Url, limit: usize) -> Result<Vec<u8>, FetchError> {
        self.bytes_once(url, &[], limit, false)
            .await?
            .ok_or(FetchError::NoUrl)
    }

    /// Like [`Fetcher::bytes`], but sends `If-Modified-Since` when a cached
    /// copy has `modified` and returns `Ok(None)` for HTTP 304 Not Modified.
    pub async fn bytes_if_modified_since(
        &self,
        url: &Url,
        limit: usize,
        modified: Option<SystemTime>,
    ) -> Result<Option<Vec<u8>>, FetchError> {
        let date = modified.and_then(http_date);
        let headers: Vec<(&str, &str)> = date
            .as_deref()
            .map(|date| vec![("if-modified-since", date)])
            .unwrap_or_default();
        self.bytes_once(url, &headers, limit, true).await
    }

    /// Try equivalent mirrors for a small file without a known checksum.
    pub async fn bytes_from(&self, urls: &[Url], limit: usize) -> Result<Vec<u8>, FetchError> {
        self.bytes_from_inner(urls, limit, &[], false)
            .await?
            .ok_or(FetchError::NoUrl)
    }

    /// Like [`Fetcher::bytes_from`], with `If-Modified-Since` support.
    pub async fn bytes_if_modified_since_from(
        &self,
        urls: &[Url],
        limit: usize,
        modified: Option<SystemTime>,
    ) -> Result<Option<Vec<u8>>, FetchError> {
        let date = modified.and_then(http_date);
        let headers: Vec<(&str, &str)> = date
            .as_deref()
            .map(|date| vec![("if-modified-since", date)])
            .unwrap_or_default();
        self.bytes_from_inner(urls, limit, &headers, true).await
    }

    async fn bytes_from_inner(
        &self,
        urls: &[Url],
        limit: usize,
        extra_headers: &[(&str, &str)],
        accept_not_modified: bool,
    ) -> Result<Option<Vec<u8>>, FetchError> {
        if urls.is_empty() {
            return Err(FetchError::NoUrl);
        }
        let mut remaining = urls.to_vec();
        let mut retry = Vec::new();
        let mut retried = Vec::new();
        // A definite error (HTTP status, oversized response) must not be hidden
        // by another mirror's 404. An unreachable mirror, on the other hand, is
        // just unavailable: a 404 from a reachable one is authoritative.
        let mut hard_error: Option<FetchError> = None;
        let mut transport_error: Option<FetchError> = None;
        let mut not_found = false;
        loop {
            if remaining.is_empty() {
                remaining = std::mem::take(&mut retry);
                if remaining.is_empty() {
                    break;
                }
            }
            let url = remaining.remove(self.claim_mirror(&remaining));
            let started = Instant::now();
            let result = self
                .bytes_once(&url, extra_headers, limit, accept_not_modified)
                .await;
            let delivered = result.as_ref().ok().map(|data| {
                (
                    data.as_ref().map_or(0, |bytes| bytes.len() as u64),
                    started.elapsed(),
                )
            });
            self.release_mirror(&url, delivered);
            match result {
                Ok(data) => return Ok(data),
                Err(err) => {
                    log(format_args!("{url}: {err}"));
                    if matches!(&err, FetchError::NotFound) {
                        not_found = true;
                    } else if matches!(&err, FetchError::Http(_)) && !retried.contains(&url) {
                        retried.push(url.clone());
                        retry.push(url);
                    } else if matches!(&err, FetchError::Http(_)) {
                        if transport_error.is_none() {
                            transport_error = Some(err);
                        }
                    } else if hard_error.is_none() {
                        hard_error = Some(err);
                    }
                }
            }
        }
        if let Some(err) = hard_error {
            Err(err)
        } else if not_found {
            Err(FetchError::NotFound)
        } else if let Some(err) = transport_error {
            Err(err)
        } else {
            Err(FetchError::NoUrl)
        }
    }

    /// Download a file, trying its mirrors until one delivers the right content.
    ///
    /// `target` only ever appears complete and verified.
    pub async fn file(
        &self,
        job: &Job,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> Result<(), FetchError> {
        let _permit = self.connections.acquire().await.expect("never closed");
        progress(Progress::Started {
            name: job.name.clone(),
            total: job.size,
        });
        let mut remaining = job.urls.clone();
        let mut retry = Vec::new();
        let mut retried = Vec::new();
        let mut result = Err(FetchError::NoUrl);
        loop {
            if remaining.is_empty() {
                // One more round for sources that failed in transit.
                remaining = std::mem::take(&mut retry);
                if remaining.is_empty() {
                    break;
                }
            }
            let url = remaining.remove(self.claim_mirror(&remaining));
            let mut received = 0;
            let mut counted = 0;
            let started = Instant::now();
            result = self
                .attempt(job, &url, progress, &mut received, &mut counted)
                .await;
            let delivered = result.is_ok().then(|| (received, started.elapsed()));
            self.release_mirror(&url, delivered);
            match &result {
                Ok(()) => break,
                Err(err) => {
                    log(format_args!("{url}: {err}"));
                    progress(Progress::Discarded(counted));
                    if matches!(err, FetchError::Http(_)) && !retried.contains(&url) {
                        retried.push(url.clone());
                        retry.push(url);
                    }
                }
            }
        }
        progress(Progress::Finished(job.name.clone()));
        result
    }

    async fn attempt(
        &self,
        job: &Job,
        url: &Url,
        progress: &(dyn Fn(Progress) + Sync),
        received: &mut u64,
        counted: &mut u64,
    ) -> Result<(), FetchError> {
        let started = Instant::now();
        let parent = job.target.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        // Removed on drop unless persisted below.
        let mut partial = tempfile::Builder::new()
            .prefix(".saku-")
            .tempfile_in(parent)?;
        let mut hasher = job.checksum.hasher();
        let mut written = 0u64;
        let mut resumes = 0u8;
        // Consecutive mid-stream failures may resume as long as the server
        // keeps making progress, but never in an unbounded loop.
        const MAX_RESUMES: u8 = 2;

        loop {
            let range = (written > 0).then(|| format!("bytes={written}-"));
            let headers: Vec<(&str, &str)> = range
                .as_deref()
                .map(|range| vec![("range", range)])
                .unwrap_or_default();
            let mut response = match self.get(url, &headers).await {
                Ok(response) => response,
                Err(FetchError::Status(StatusCode::RANGE_NOT_SATISFIABLE)) if written > 0 => {
                    // Our partial file no longer matches the remote file.
                    reset_partial(
                        &mut partial,
                        &mut hasher,
                        job,
                        &mut written,
                        counted,
                        progress,
                    )?;
                    continue;
                }
                Err(err) => return Err(err),
            };

            if written > 0 {
                let status = response.status();
                // A server that ignores Range answers 200 with the whole file.
                // A 206 with a different start offset is unusable as a resume.
                let valid_partial = status == StatusCode::PARTIAL_CONTENT
                    && partial_response_matches(&response, written);
                if !valid_partial {
                    if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
                        return Err(FetchError::Status(status));
                    }
                    reset_partial(
                        &mut partial,
                        &mut hasher,
                        job,
                        &mut written,
                        counted,
                        progress,
                    )?;
                    if status == StatusCode::PARTIAL_CONTENT {
                        // Ask again without Range for a full response.
                        continue;
                    }
                }
            }

            // Buffered writes cut syscalls for large downloads. Hashing and
            // page-cache writes of one network chunk take microseconds, so they
            // run inline on the multi-threaded runtime.
            let streamed = {
                let mut writer = BufWriter::with_capacity(256 * 1024, partial.as_file_mut());
                let mut result = Ok(());
                loop {
                    match response.chunk().await {
                        Ok(Some(chunk)) => {
                            *received += chunk.len() as u64;
                            *counted += chunk.len() as u64;
                            progress(Progress::Received(chunk.len() as u64));
                            progress(Progress::FileProgress {
                                name: job.name.clone(),
                                received: *received,
                            });
                            if job
                                .size
                                .is_some_and(|size| written + chunk.len() as u64 > size)
                            {
                                result = Err(FetchError::TooLarge);
                                break;
                            }
                            hasher.update(&chunk);
                            written += chunk.len() as u64;
                            if let Err(err) = writer.write_all(&chunk) {
                                result = Err(FetchError::Io(err));
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(err) => {
                            result = Err(FetchError::Http(err));
                            break;
                        }
                    }
                }
                // Persist even after a failed transfer so it can be resumed.
                let flushed = writer.flush().map_err(FetchError::Io);
                if result.is_ok() { flushed } else { result }
            };
            match streamed {
                Ok(()) => break,
                Err(FetchError::Http(_)) if written > 0 && resumes < MAX_RESUMES => {
                    resumes += 1;
                    continue;
                }
                Err(err) => return Err(err),
            }
        }

        if hasher.finish() != job.checksum.hex {
            return Err(FetchError::Checksum);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            partial
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o644))?;
        }
        partial.persist(&job.target).map_err(|err| err.error)?;
        log(format_args!(
            "{url}: {} bytes in {} ms",
            *received,
            started.elapsed().as_millis()
        ));
        Ok(())
    }

    /// Pick the mirror expected to deliver fastest, judging by its measured
    /// speed and the transfers it is already busy with.
    fn claim_mirror(&self, urls: &[Url]) -> usize {
        let mut mirrors = self
            .mirrors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let cost = |url: &Url| {
            mirrors
                .get(url.authority())
                .map_or(MirrorLoad::PROBE_COST, MirrorLoad::cost)
        };
        let index = (0..urls.len())
            .min_by(|&a, &b| cost(&urls[a]).total_cmp(&cost(&urls[b])))
            .unwrap_or(0);
        mirrors
            .entry(urls[index].authority().to_string())
            .or_default()
            .active += 1;
        index
    }

    /// `delivered` is the size and duration of a successful transfer.
    fn release_mirror(&self, url: &Url, delivered: Option<(u64, Duration)>) {
        let mut mirrors = self
            .mirrors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let load = mirrors.entry(url.authority().to_string()).or_default();
        load.active = load.active.saturating_sub(1);
        match delivered {
            Some((bytes, time)) => {
                load.files += 1;
                load.bytes += bytes;
                load.busy += time;
            }
            None => load.failures += 1,
        }
    }
}

/// Truncate a partial download and forget its hasher, reporting the bytes that
/// are no longer part of the transfer.
fn reset_partial(
    partial: &mut tempfile::NamedTempFile,
    hasher: &mut Hasher,
    job: &Job,
    written: &mut u64,
    counted: &mut u64,
    progress: &(dyn Fn(Progress) + Sync),
) -> std::io::Result<()> {
    partial.as_file_mut().set_len(0)?;
    partial.as_file_mut().seek(SeekFrom::Start(0))?;
    *hasher = job.checksum.hasher();
    *written = 0;
    if *counted > 0 {
        progress(Progress::Discarded(*counted));
        *counted = 0;
    }
    Ok(())
}

/// Resolve a redirect `Location` against `url`. Downgrades from HTTPS and
/// changes to any scheme other than HTTP(S) are rejected.
fn redirect_target(url: &Url, location: &str) -> Result<Url, FetchError> {
    let next = url.join(location).map_err(|_| FetchError::Redirect)?;
    // Never downgrade an encrypted connection.
    if next.scheme() != "https" && next.scheme() != url.scheme() {
        return Err(FetchError::Redirect);
    }
    Ok(next)
}

fn partial_response_matches(response: &reqwest::Response, offset: u64) -> bool {
    response
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes "))
        .and_then(|value| value.split_once('-'))
        .and_then(|(start, _)| start.parse::<u64>().ok())
        == Some(offset)
}

/// Read at most `limit` bytes of a response body.
async fn read_limited(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, FetchError> {
    if response.status() == StatusCode::NOT_MODIFIED {
        return Err(FetchError::Status(StatusCode::NOT_MODIFIED));
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if data.len() + chunk.len() > limit {
            return Err(FetchError::TooLarge);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

/// Format a timestamp as an HTTP-date (`If-Modified-Since`).
fn http_date(time: SystemTime) -> Option<String> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let weekday = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][(days % 7) as usize];
    let month_name = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][(month - 1) as usize];
    Some(format!(
        "{weekday}, {day:02} {month_name} {year:04} {:02}:{:02}:{:02} GMT",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    ))
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (year + i64::from(month <= 2), month, day)
}

/// Runtime for one batch of transfers.
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(std::thread::available_parallelism().map_or(4, |n| n.get().min(8)))
        .enable_all()
        .build()
}

/// Sums up transfer progress and passes it on to the UI.
#[derive(Default)]
pub struct Meter {
    received: u64,
    total: u64,
    shown: Option<Instant>,
    files: HashMap<String, (u64, Option<u64>)>,
}

impl Meter {
    pub fn update(&mut self, progress: Progress, sink: &mut dyn EventSink) {
        match progress {
            Progress::Expect(bytes) => self.total += bytes,
            Progress::Started { name, total } => {
                self.files.insert(name.clone(), (0, total));
                sink.emit(&Event::DownloadFileStarted { name });
            }
            Progress::FileProgress { name, received } => {
                if let Some((progress, _)) = self.files.get_mut(&name) {
                    *progress = received;
                }
            }
            Progress::Finished(name) => {
                self.files.remove(&name);
                sink.emit(&Event::DownloadFileFinished { name });
            }
            Progress::Received(bytes) => self.received += bytes,
            Progress::Discarded(bytes) => self.received = self.received.saturating_sub(bytes),
        }
        // Chunks arrive far more often than a terminal needs updates.
        if self
            .shown
            .is_none_or(|last| last.elapsed() >= Duration::from_millis(50))
        {
            self.shown = Some(Instant::now());
            self.flush(sink);
        }
    }

    pub fn flush(&self, sink: &mut dyn EventSink) {
        if let Some(percent) = self.received.saturating_mul(100).checked_div(self.total) {
            sink.emit(&Event::DownloadProgress {
                percent: percent.min(100) as u8,
                received: self.received,
                total: self.total,
            });
        }
        for (name, (received, total)) in &self.files {
            let total = total.unwrap_or(0);
            if *received > 0 || total > 0 {
                sink.emit(&Event::DownloadFileProgress {
                    name: name.clone(),
                    received: *received,
                    total,
                });
            }
        }
    }
}

/// Diagnostics, enabled like the bridge's own timing output.
pub(crate) fn log(message: std::fmt::Arguments<'_>) {
    if std::env::var_os("SAKU_TIMING").is_some() {
        eprintln!("[saku download] {message}");
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Arc;

    pub type Requests = Arc<Mutex<Vec<String>>>;
    pub type RequestLog = Arc<Mutex<Vec<TestRequest>>>;

    #[derive(Debug, Clone)]
    pub struct TestRequest {
        pub path: String,
        pub headers: HashMap<String, String>,
    }

    impl TestRequest {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .get(&name.to_ascii_lowercase())
                .map(String::as_str)
        }
    }

    /// One response served by [`serve_with`]. Chain the builder methods to
    /// enable ranges, conditional requests or a mid-stream disconnect.
    #[derive(Debug, Clone)]
    pub struct TestRoute {
        status: u16,
        body: Vec<u8>,
        headers: Vec<(String, String)>,
        support_range: bool,
        range_start_override: Option<usize>,
        not_modified_if_since: Option<String>,
        drop_after: Option<usize>,
        drop_remaining: usize,
    }

    impl TestRoute {
        pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
            Self {
                status,
                body: body.into(),
                headers: Vec::new(),
                support_range: false,
                range_start_override: None,
                not_modified_if_since: None,
                drop_after: None,
                drop_remaining: 0,
            }
        }

        pub fn header(mut self, name: &str, value: &str) -> Self {
            self.headers.push((name.to_string(), value.to_string()));
            self
        }

        pub fn ranges(mut self) -> Self {
            self.support_range = true;
            self
        }

        /// Answer range requests with a 206 that starts at `start` instead of
        /// the requested offset.
        pub fn wrong_range_start(mut self, start: usize) -> Self {
            self.range_start_override = Some(start);
            self
        }

        /// Answer 304 when the request carries exactly this `If-Modified-Since`.
        pub fn not_modified_if_since(mut self, date: &str) -> Self {
            self.not_modified_if_since = Some(date.to_string());
            self
        }

        /// Send only `bytes` bytes with the full `Content-Length` and close the
        /// connection, up to `times` requests.
        pub fn drop_after(mut self, bytes: usize, times: usize) -> Self {
            self.drop_after = Some(bytes);
            self.drop_remaining = times;
            self
        }
    }

    struct RouteState {
        status: u16,
        body: Vec<u8>,
        headers: Vec<(String, String)>,
        support_range: bool,
        range_start_override: Option<usize>,
        not_modified_if_since: Option<String>,
        drop_after: Option<usize>,
        drop_remaining: usize,
    }

    /// Serves fixed `path -> (status, body)` responses on localhost. For
    /// redirects the body is the target location.
    pub fn serve(files: Vec<(&str, u16, Vec<u8>)>) -> (Url, Requests) {
        let routes = files
            .into_iter()
            .map(|(path, status, body)| (path, TestRoute::new(status, body)))
            .collect();
        let requests = Requests::default();
        let url = serve_inner(routes, Some(requests.clone()), None);
        (url, requests)
    }

    /// Like [`serve`], but routes can configure headers, ranges, conditional
    /// requests and failures, and the returned log includes request headers.
    pub fn serve_with(files: Vec<(&str, TestRoute)>) -> (Url, RequestLog) {
        let requests = RequestLog::default();
        let url = serve_inner(files, None, Some(requests.clone()));
        (url, requests)
    }

    fn serve_inner(
        files: Vec<(&str, TestRoute)>,
        paths: Option<Requests>,
        log: Option<RequestLog>,
    ) -> Url {
        let states: Arc<HashMap<String, Arc<Mutex<RouteState>>>> = Arc::new(
            files
                .into_iter()
                .map(|(path, route)| {
                    let state = RouteState {
                        status: route.status,
                        body: route.body,
                        headers: route.headers,
                        support_range: route.support_range,
                        range_start_override: route.range_start_override,
                        not_modified_if_since: route.not_modified_if_since,
                        drop_after: route.drop_after,
                        drop_remaining: route.drop_remaining,
                    };
                    (path.to_string(), Arc::new(Mutex::new(state)))
                })
                .collect(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (states, paths, log) = (states.clone(), paths.clone(), log.clone());
                std::thread::spawn(move || handle(&states, paths, log, stream));
            }
        });
        Url::parse(&url).unwrap()
    }

    fn handle(
        states: &HashMap<String, Arc<Mutex<RouteState>>>,
        paths: Option<Requests>,
        log: Option<RequestLog>,
        stream: std::net::TcpStream,
    ) {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let path = line.split(' ').nth(1).unwrap_or("/").to_string();
        let mut headers = HashMap::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some((name, value)) = trimmed.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
            }
        }
        if let Some(paths) = &paths {
            paths.lock().unwrap().push(path.clone());
        }
        if let Some(log) = &log {
            log.lock().unwrap().push(TestRequest {
                path: path.clone(),
                headers: headers.clone(),
            });
        }

        let (mut status, mut body, mut response_headers, drop_now) =
            match states.get(&path).map(|state| state.lock().unwrap()) {
                Some(mut state) => {
                    let drop_now = state.drop_after.is_some() && state.drop_remaining > 0;
                    if drop_now {
                        state.drop_remaining -= 1;
                    }
                    (
                        state.status,
                        state.body.clone(),
                        state.headers.clone(),
                        (state.drop_after, drop_now),
                    )
                }
                None => (404, Vec::new(), Vec::new(), (None, false)),
            };
        let (drop_after, drop_now) = (drop_now.0, drop_now.1);

        let route = states.get(&path).map(|state| state.lock().unwrap());
        let support_range = route.as_ref().is_some_and(|state| state.support_range);
        let range_start_override = route.as_ref().and_then(|state| state.range_start_override);
        let not_modified = route
            .as_ref()
            .and_then(|state| state.not_modified_if_since.clone());
        drop(route);

        if status == 200
            && not_modified.is_some_and(|date| {
                headers.get("if-modified-since").map(String::as_str) == Some(date.as_str())
            })
        {
            status = 304;
            body.clear();
        }

        let original_len = body.len();
        if status == 200
            && support_range
            && let Some(range) = headers.get("range")
            && let Some(start) = range_start(range)
        {
            let start = range_start_override.unwrap_or(start);
            if start < original_len {
                let rest = body.split_off(start);
                response_headers.push((
                    "Content-Range".into(),
                    format!("bytes {start}-{}/{original_len}", original_len - 1),
                ));
                response_headers.push(("Accept-Ranges".into(), "bytes".into()));
                status = 206;
                body = rest;
            } else {
                status = 416;
                body.clear();
                response_headers.push(("Content-Range".into(), format!("bytes */{original_len}")));
            }
        }

        if (300..=399).contains(&status)
            && !response_headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("location"))
        {
            response_headers.push((
                "Location".into(),
                String::from_utf8_lossy(&body).into_owned(),
            ));
        }

        let mut content_length = body.len();
        if status == 200
            && drop_now
            && let Some(cut) = drop_after
        {
            content_length = original_len;
            body.truncate(cut);
        }

        let mut stream = reader.into_inner();
        let mut head = format!(
            "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {content_length}\r\n"
        );
        for (name, value) in response_headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&body);
    }

    fn range_start(value: &str) -> Option<usize> {
        value
            .strip_prefix("bytes=")?
            .split(',')
            .next()?
            .split('-')
            .next()?
            .parse()
            .ok()
    }

    pub fn sha256(data: &[u8]) -> Checksum {
        let mut hasher = Hasher::Sha256(Sha256::new());
        hasher.update(data);
        Checksum::new("sha256", &hasher.finish()).unwrap()
    }

    pub fn settings() -> Settings {
        Settings {
            max_connections: 4,
            ..Settings::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn fetch(job: &Job) -> Result<(), FetchError> {
        runtime()
            .unwrap()
            .block_on(async { Fetcher::new(settings()).unwrap().file(job, &|_| {}).await })
    }

    fn job(urls: Vec<Url>, target: &Path, content: &[u8]) -> Job {
        Job {
            name: "a.rpm".into(),
            urls,
            target: target.to_path_buf(),
            checksum: sha256(content),
            size: Some(content.len() as u64),
        }
    }

    #[test]
    fn hashes_known_vector() {
        assert_eq!(
            sha256(b"abc").hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn falls_over_to_mirror_with_good_content() {
        let (bad, _) = serve(vec![("/a.rpm", 200, b"evil!!!".to_vec())]);
        let (missing, _) = serve(vec![]);
        let (good, _) = serve(vec![
            ("/a.rpm", 302, b"/real.rpm".to_vec()),
            ("/real.rpm", 200, b"payload".to_vec()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("x86_64/a.rpm");
        let urls = [bad, missing, good]
            .iter()
            .map(|base| base.join("a.rpm").unwrap())
            .collect();

        fetch(&job(urls, &target, b"payload")).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"payload");
    }

    #[test]
    fn never_leaves_unverified_or_partial_files() {
        for body in [&b"evil!!!"[..], b"payload and more", b"pay"] {
            let (base, _) = serve(vec![("/a.rpm", 200, body.to_vec())]);
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("a.rpm");
            let job = job(vec![base.join("a.rpm").unwrap()], &target, b"payload");

            assert!(fetch(&job).is_err());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn reuses_a_fast_mirror_instead_of_probing_untried_ones() {
        let fetcher = Fetcher::new(settings()).unwrap();
        let urls: Vec<Url> = ["http://fast/a", "http://untried/a"]
            .iter()
            .map(|url| Url::parse(url).unwrap())
            .collect();

        assert_eq!(fetcher.claim_mirror(&urls), 0);
        fetcher.release_mirror(&urls[0], Some((1_000_000, Duration::from_millis(20))));

        assert_eq!(fetcher.claim_mirror(&urls), 0);
    }

    #[test]
    fn prefers_fast_mirrors_after_trying_each() {
        let fetcher = Fetcher::new(settings()).unwrap();
        let urls: Vec<Url> = ["http://slow/a", "http://fast/a", "http://broken/a"]
            .iter()
            .map(|url| Url::parse(url).unwrap())
            .collect();
        let claims: Vec<usize> = (0..3).map(|_| fetcher.claim_mirror(&urls)).collect();
        assert_eq!(claims, [0, 1, 2]);

        let second = Duration::from_secs(1);
        fetcher.release_mirror(&urls[0], Some((1_000_000, second)));
        fetcher.release_mirror(&urls[1], Some((20_000_000, second)));
        fetcher.release_mirror(&urls[2], None);
        let claims: Vec<usize> = (0..5).map(|_| fetcher.claim_mirror(&urls)).collect();
        assert_eq!(claims, [1; 5]);
    }

    #[test]
    fn proxies_do_not_disable_downloads_but_overrides_and_throttling_do() {
        let settings = settings();
        assert!(settings.enabled_with(None));
        assert!(settings.enabled_with(Some(std::ffi::OsStr::new(""))));
        assert!(!settings.enabled_with(Some(std::ffi::OsStr::new("libzypp"))));
        let throttled = Settings {
            throttled: true,
            ..settings
        };
        assert!(!throttled.enabled_with(None));
    }

    #[test]
    fn resumes_interrupted_download_with_range() {
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let (base, requests) = serve_with(vec![(
            "/a.rpm",
            TestRoute::new(200, content.to_vec())
                .ranges()
                .drop_after(10, 1),
        )]);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.rpm");

        fetch(&job(vec![base.join("a.rpm").unwrap()], &target, content)).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), content);

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].header("range"), None);
        assert_eq!(requests[1].header("range"), Some("bytes=10-"));
    }

    #[test]
    fn ignores_range_response_and_restarts_full_download() {
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let (base, requests) = serve_with(vec![(
            "/a.rpm",
            TestRoute::new(200, content.to_vec()).drop_after(10, 1),
        )]);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.rpm");

        fetch(&job(vec![base.join("a.rpm").unwrap()], &target, content)).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), content);

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].header("range"), Some("bytes=10-"));
    }

    #[test]
    fn rejects_checksum_mismatch_after_resumed_download() {
        // The resume succeeds at the HTTP level, but the assembled file has
        // the wrong tail and must never be persisted.
        let (base, _) = serve_with(vec![(
            "/a.rpm",
            TestRoute::new(200, b"0123456789wrong-tail".to_vec())
                .ranges()
                .drop_after(10, 1),
        )]);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.rpm");
        let job = job(
            vec![base.join("a.rpm").unwrap()],
            &target,
            b"0123456789right-tail",
        );
        assert!(fetch(&job).is_err());
        assert!(!target.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn redirect_policy_rejects_downgrades_and_non_http_schemes() {
        let https = Url::parse("https://example.test/repo/a.rpm").unwrap();
        let http = Url::parse("http://example.test/repo/a.rpm").unwrap();

        assert!(matches!(
            redirect_target(&https, "http://mirror.test/a.rpm"),
            Err(FetchError::Redirect)
        ));
        assert!(matches!(
            redirect_target(&https, "file:///etc/passwd"),
            Err(FetchError::Redirect)
        ));
        assert!(matches!(
            redirect_target(&https, "ftp://mirror.test/a.rpm"),
            Err(FetchError::Redirect)
        ));
        assert!(matches!(
            redirect_target(&http, "file:///etc/passwd"),
            Err(FetchError::Redirect)
        ));
        assert!(matches!(
            redirect_target(&http, "javascript:alert(1)"),
            Err(FetchError::Redirect)
        ));

        assert_eq!(
            redirect_target(&https, "/other/a.rpm").unwrap().as_str(),
            "https://example.test/other/a.rpm"
        );
        assert_eq!(
            redirect_target(&http, "https://mirror.test/a.rpm")
                .unwrap()
                .as_str(),
            "https://mirror.test/a.rpm"
        );
        assert_eq!(
            redirect_target(&http, "/other/a.rpm").unwrap().as_str(),
            "http://example.test/other/a.rpm"
        );
    }

    #[test]
    fn rejects_http_redirect_to_file_scheme() {
        let (base, requests) = serve(vec![("/a.rpm", 302, b"file:///etc/passwd".to_vec())]);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.rpm");

        let result = fetch(&job(vec![base.join("a.rpm").unwrap()], &target, b"payload"));
        assert!(matches!(result, Err(FetchError::Redirect)));
        assert!(!target.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        assert_eq!(*requests.lock().unwrap(), ["/a.rpm"]);
    }

    #[test]
    fn redirect_loop_is_bounded_by_limit() {
        let (base, requests) = serve(vec![("/loop", 302, b"/loop".to_vec())]);
        let url = base.join("loop").unwrap();
        let result = runtime()
            .unwrap()
            .block_on(Fetcher::new(settings()).unwrap().bytes(&url, 1024));

        assert!(matches!(result, Err(FetchError::Redirect)));
        assert_eq!(requests.lock().unwrap().len(), MAX_REDIRECTS + 1);
    }

    #[test]
    fn discards_resume_with_wrong_content_range_and_restarts() {
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let (base, requests) = serve_with(vec![(
            "/a.rpm",
            TestRoute::new(200, content.to_vec())
                .ranges()
                .wrong_range_start(0)
                .drop_after(10, 1),
        )]);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.rpm");
        let job = job(vec![base.join("a.rpm").unwrap()], &target, content);

        fetch(&job).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), content);
        assert!(job.checksum.matches_file(&target));

        let requests = requests.lock().unwrap();
        let ranges: Vec<_> = requests.iter().map(|r| r.header("range")).collect();
        assert_eq!(ranges, [None, Some("bytes=10-"), None]);
    }

    #[test]
    fn checksum_failure_after_resume_falls_back_to_next_mirror() {
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let mut corrupt = content.to_vec();
        corrupt[10..].fill(b'X');
        let (bad, bad_requests) = serve_with(vec![(
            "/a.rpm",
            TestRoute::new(200, corrupt).ranges().drop_after(10, 1),
        )]);
        let (good, good_requests) =
            serve_with(vec![("/a.rpm", TestRoute::new(200, content.to_vec()))]);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.rpm");
        let job = job(
            vec![bad.join("a.rpm").unwrap(), good.join("a.rpm").unwrap()],
            &target,
            content,
        );

        fetch(&job).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), content);
        assert!(job.checksum.matches_file(&target));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

        let requests = bad_requests.lock().unwrap();
        let ranges: Vec<_> = requests.iter().map(|r| r.header("range")).collect();
        assert_eq!(ranges, [None, Some("bytes=10-")]);
        assert_eq!(
            good_requests
                .lock()
                .unwrap()
                .iter()
                .map(|request| request.path.as_str())
                .collect::<Vec<_>>(),
            ["/a.rpm"]
        );
    }

    #[test]
    fn conditional_request_follows_redirect_and_accepts_not_modified() {
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let date = http_date(modified).unwrap();
        let (base, requests) = serve_with(vec![
            ("/old", TestRoute::new(302, b"/new".to_vec())),
            (
                "/new",
                TestRoute::new(200, b"fresh".to_vec())
                    .header("Last-Modified", &date)
                    .not_modified_if_since(&date),
            ),
        ]);
        let fetcher = Fetcher::new(settings()).unwrap();
        let url = base.join("old").unwrap();
        let result = runtime()
            .unwrap()
            .block_on(fetcher.bytes_if_modified_since(&url, 1024, Some(modified)))
            .unwrap();
        assert!(result.is_none());

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for request in requests.iter() {
            assert_eq!(request.header("if-modified-since"), Some(date.as_str()));
        }
    }

    #[test]
    fn formats_http_dates() {
        let time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(
            http_date(time).as_deref(),
            Some("Tue, 14 Nov 2023 22:13:20 GMT")
        );
        assert_eq!(
            http_date(UNIX_EPOCH).as_deref(),
            Some("Thu, 01 Jan 1970 00:00:00 GMT")
        );
        assert_eq!(http_date(UNIX_EPOCH - Duration::from_secs(1)), None);
    }
    #[test]
    fn mirror_404_wins_over_unreachable_mirror_for_optional_files() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!("http://{}/", listener.local_addr().unwrap());
        drop(listener);
        let (base, _) = serve(vec![]);
        let urls = vec![
            Url::parse(&format!("{dead}repomd.xml.asc")).unwrap(),
            base.join("repomd.xml.asc").unwrap(),
        ];
        let result = runtime().unwrap().block_on(async {
            Fetcher::new(settings())
                .unwrap()
                .bytes_from(&urls, 1024)
                .await
        });
        assert!(matches!(result, Err(FetchError::NotFound)));
    }
}
