//! Rust-side I/O layer: parallel downloads with streaming checksum checks.
//!
//! This layer only ever *pre-fills* locations libzypp reads from. libzypp still
//! performs every trust decision (repository signatures, package signatures,
//! checksums), and anything that could not be fetched here is simply left for
//! libzypp to download itself. A failure in this module is therefore never
//! fatal to a command.

pub mod metadata;
pub mod package;
pub mod repomd;

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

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
    /// Honor proxy environment variables. The refresh/package downloader only
    /// runs when no proxy is configured, so only small standalone fetches
    /// (like `.repo` files) opt in.
    #[serde(default)]
    pub honor_proxy: bool,
}

impl Settings {
    /// Whether this layer may run at all. Setups it does not implement
    /// (proxies, bandwidth limits) are left entirely to libzypp.
    pub fn enabled(&self) -> bool {
        !self.throttled
            && std::env::var_os("SAKU_DOWNLOADER").is_none_or(|value| value != "libzypp")
            && !proxy_configured()
    }
}

fn proxy_configured() -> bool {
    let from_env = ["http_proxy", "https_proxy", "all_proxy"]
        .iter()
        .flat_map(|name| [name.to_string(), name.to_uppercase()])
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    from_env
        || std::fs::read_to_string("/etc/sysconfig/proxy")
            .is_ok_and(|content| sysconfig_proxy_enabled(&content))
}

fn sysconfig_proxy_enabled(content: &str) -> bool {
    content
        .lines()
        .filter_map(|line| line.trim().strip_prefix("PROXY_ENABLED="))
        .any(|value| value.trim_matches(['"', '\'']).eq_ignore_ascii_case("yes"))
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
    /// Returns `None` for algorithms this layer does not handle.
    pub fn new(kind: &str, hex: &str) -> Option<Self> {
        let kind = match kind.to_ascii_lowercase().as_str() {
            "sha256" => ChecksumKind::Sha256,
            "sha384" => ChecksumKind::Sha384,
            "sha512" => ChecksumKind::Sha512,
            _ => return None,
        };
        let hex = hex.trim().to_ascii_lowercase();
        (!hex.is_empty()).then_some(Self { kind, hex })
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
    Started(String),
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
        let mut builder = reqwest::Client::builder()
            .user_agent(concat!("saku/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(STALL_TIMEOUT)
            // Redirects are followed by `get`, which controls what is sent on.
            .redirect(reqwest::redirect::Policy::none());
        if !settings.honor_proxy {
            builder = builder.no_proxy();
        }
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
    async fn get(&self, url: &Url) -> Result<reqwest::Response, FetchError> {
        let mut url = url.clone();
        let mut backoff = BUSY_BACKOFF.iter();
        for _ in 0..=MAX_REDIRECTS {
            let mut request = self.client.get(url.clone());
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
            if status.is_success() {
                return Ok(response);
            }
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                let next = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| url.join(value).ok())
                    .ok_or(FetchError::Redirect)?;
                // Never downgrade an encrypted connection.
                if next.scheme() != "https" && next.scheme() != url.scheme() {
                    return Err(FetchError::Redirect);
                }
                url = next;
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
        let response = self.get(url).await?;
        Ok(response.url().clone())
    }

    /// Download a small file without a known checksum into memory.
    pub async fn bytes(&self, url: &Url, limit: usize) -> Result<Vec<u8>, FetchError> {
        let _permit = self.connections.acquire().await.expect("never closed");
        let mut response = self.get(url).await?;
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if data.len() + chunk.len() > limit {
                return Err(FetchError::TooLarge);
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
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
        progress(Progress::Started(job.name.clone()));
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
            let started = Instant::now();
            result = self.attempt(job, &url, progress, &mut received).await;
            let delivered = result.is_ok().then(|| (received, started.elapsed()));
            self.release_mirror(&url, delivered);
            match &result {
                Ok(()) => break,
                Err(err) => {
                    log(format_args!("{url}: {err}"));
                    progress(Progress::Discarded(received));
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
    ) -> Result<(), FetchError> {
        let started = Instant::now();
        let mut response = self.get(url).await?;
        let parent = job.target.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        // Removed on drop unless persisted below.
        let mut partial = tempfile::Builder::new()
            .prefix(".saku-")
            .tempfile_in(parent)?;
        let mut hasher = job.checksum.hasher();

        // Buffered writes cut syscalls for large downloads. Hashing and
        // page-cache writes of one network chunk take microseconds, so they
        // run inline on the multi-threaded runtime.
        {
            let mut writer = BufWriter::with_capacity(256 * 1024, partial.as_file_mut());
            while let Some(chunk) = response.chunk().await? {
                *received += chunk.len() as u64;
                progress(Progress::Received(chunk.len() as u64));
                if job.size.is_some_and(|size| *received > size) {
                    return Err(FetchError::TooLarge);
                }
                hasher.update(&chunk);
                writer.write_all(&chunk)?;
            }
            writer.flush()?;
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
        let mut mirrors = self.mirrors.lock().unwrap();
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
        let mut mirrors = self.mirrors.lock().unwrap();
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
}

impl Meter {
    pub fn update(&mut self, progress: Progress, sink: &mut dyn EventSink) {
        match progress {
            Progress::Expect(bytes) => self.total += bytes,
            Progress::Started(name) => sink.emit(&Event::DownloadFileStarted { name }),
            Progress::Finished(name) => sink.emit(&Event::DownloadFileFinished { name }),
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

    /// Serves fixed `path -> (status, body)` responses on localhost. For
    /// redirects the body is the target location.
    pub fn serve(files: Vec<(&str, u16, Vec<u8>)>) -> (Url, Requests) {
        let files: Arc<HashMap<String, (u16, Vec<u8>)>> = Arc::new(
            files
                .into_iter()
                .map(|(path, status, body)| (path.to_string(), (status, body)))
                .collect(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let requests = Requests::default();
        let log = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (files, log) = (files.clone(), log.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let path = line.split(' ').nth(1).unwrap_or("/").to_string();
                    while line.trim() != "" {
                        line.clear();
                        reader.read_line(&mut line).unwrap();
                    }
                    let missing = (404, Vec::new());
                    let (status, body) = files.get(&path).unwrap_or(&missing);
                    log.lock().unwrap().push(path);
                    let location = match status {
                        300..=399 => format!("Location: {}\r\n", String::from_utf8_lossy(body)),
                        _ => String::new(),
                    };
                    let mut stream = reader.into_inner();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\n{location}Content-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(body);
                });
            }
        });
        (Url::parse(&url).unwrap(), requests)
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
    fn detects_enabled_sysconfig_proxy() {
        assert!(sysconfig_proxy_enabled("# c\nPROXY_ENABLED=\"yes\"\n"));
        assert!(!sysconfig_proxy_enabled("PROXY_ENABLED=\"no\"\n"));
    }
}
