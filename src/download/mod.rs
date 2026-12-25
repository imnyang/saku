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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::{StatusCode, Url, header};
use serde::Deserialize;
use sha2::{Digest, Sha256, Sha384, Sha512};
use tokio::sync::{Semaphore, mpsc};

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
    /// Expected content checksum. `None` is used for direct URL installs where
    /// the server does not publish one.
    pub checksum: Option<Checksum>,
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
    /// The server reported the total size of a file that had none before.
    Length {
        name: String,
        total: u64,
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
        let mut hasher = job.checksum.as_ref().map(Checksum::hasher);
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

            if job.size.is_none() && written == 0 {
                let total = response
                    .headers()
                    .get(header::CONTENT_LENGTH)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok());
                if let Some(total) = total {
                    progress(Progress::Length {
                        name: job.name.clone(),
                        total,
                    });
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
                            if let Some(hasher) = &mut hasher {
                                hasher.update(&chunk);
                            }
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

        if let Some(checksum) = &job.checksum {
            let actual = hasher.take().map(Hasher::finish);
            if actual.as_deref() != Some(checksum.hex.as_str()) {
                return Err(FetchError::Checksum);
            }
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

/// Download a single URL to `target` without an expected checksum.
///
/// Used for direct RPM URL installs, where no repository metadata publishes a
/// checksum. The response still streams to a temporary file and is only moved
/// into place once the transfer is complete.
pub fn fetch_url(url: &Url, target: &Path, sink: &mut dyn EventSink) -> Result<(), FetchError> {
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "package.rpm".to_string());
    let job = Job {
        name,
        urls: vec![url.clone()],
        target: target.to_path_buf(),
        checksum: None,
        size: None,
    };
    let fetcher = Arc::new(Fetcher::new(Settings {
        max_connections: 1,
        ..Settings::default()
    })?);
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let task_sender = sender.clone();
    let runtime = runtime()?;
    let task = runtime.spawn(async move {
        let progress = move |progress| drop(task_sender.send(progress));
        fetcher.file(&job, &progress).await
    });
    drop(sender);
    let mut meter = Meter::default();
    let result = runtime.block_on(async {
        while let Some(progress) = receiver.recv().await {
            meter.update(progress, sink);
        }
        task.await.map_err(FetchError::from_join)?
    });
    meter.flush(sink);
    result
}

/// Truncate a partial download and forget its hasher, reporting the bytes that
/// are no longer part of the transfer.
fn reset_partial(
    partial: &mut tempfile::NamedTempFile,
    hasher: &mut Option<Hasher>,
    job: &Job,
    written: &mut u64,
    counted: &mut u64,
    progress: &(dyn Fn(Progress) + Sync),
) -> std::io::Result<()> {
    partial.as_file_mut().set_len(0)?;
    partial.as_file_mut().seek(SeekFrom::Start(0))?;
    *hasher = job.checksum.as_ref().map(Checksum::hasher);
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
            Progress::Length { name, total } => {
                if let Some((_, total_slot)) = self.files.get_mut(&name)
                    && total_slot.is_none()
                {
                    *total_slot = Some(total);
                    self.total += total;
                    self.shown = None;
                }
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
pub(crate) mod testing;
#[cfg(test)]
mod tests;
