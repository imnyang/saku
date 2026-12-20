//! Parallel repository metadata downloads ahead of a libzypp refresh.
//!
//! libzypp refreshes repositories one after another. Here all of them are
//! checked at once, and changed ones are downloaded into a staging directory
//! laid out like the repository. libzypp then refreshes from that directory,
//! including its usual signature and checksum verification.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use reqwest::Url;
use serde::Deserialize;
use tempfile::TempDir;
use tokio::task::JoinSet;

use super::repomd::Repomd;
use super::{FetchError, Fetcher, Job, Progress, Settings, log};

/// libzypp's own limit for index and signature files.
const INDEX_LIMIT: usize = 20 * 1024 * 1024;
const STAGING_PREFIX: &str = "refresh-";

/// Repositories to refresh, as reported by the bridge.
#[derive(Debug, Deserialize)]
pub struct RepoSet {
    pub settings: Settings,
    /// Locales libzypp wants translations for.
    pub locales: Vec<String>,
    pub repos: Vec<RepoSource>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepoSource {
    pub alias: String,
    /// `None` if only libzypp can access this repository.
    pub url: Option<String>,
    /// libzypp's cached metadata of this repository.
    pub metadata_dir: PathBuf,
    /// Configured signing keys; `None` if only libzypp can access one.
    #[serde(default)]
    pub gpg_keys: Vec<Option<String>>,
}

#[derive(Debug)]
pub enum Staged {
    /// Let libzypp refresh from the network. Holds the error, if this was not
    /// skipped by design.
    Skipped(Option<String>),
    /// The cached metadata is current.
    Unchanged,
    /// New metadata, ready to be verified and imported by libzypp.
    Ready(TempDir),
}

/// What staging tasks report back.
#[derive(Debug)]
pub enum Message {
    Progress(Progress),
    /// The repository with this index is done downloading.
    Staged(usize, Staged),
}

/// Shared by the staging tasks of one refresh.
struct Stager {
    fetcher: Fetcher,
    locales: Vec<String>,
    force: bool,
    staging_root: PathBuf,
    /// Completed downloads by checksum. Repositories are often configured more
    /// than once (directly and by a service), so identical files are copied.
    downloaded: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<PathBuf>>>>>,
}

/// Start fetching metadata of all repositories. Every repository is reported
/// with one [`Message::Staged`] as soon as it is complete. Staged directories
/// have to be kept until all of them were reported.
pub fn start(
    runtime: &tokio::runtime::Runtime,
    set: RepoSet,
    force: bool,
    cache_dir: &Path,
    report: impl Fn(Message) + Clone + Send + Sync + 'static,
) {
    let stager = set
        .settings
        .enabled()
        .then(|| {
            Ok::<_, FetchError>(Arc::new(Stager {
                fetcher: Fetcher::new(set.settings)?,
                locales: set.locales,
                force,
                staging_root: staging_root(cache_dir),
                downloaded: Mutex::default(),
            }))
        })
        .and_then(|stager| stager.ok());

    for (index, repo) in set.repos.into_iter().enumerate() {
        let (stager, report) = (stager.clone(), report.clone());
        runtime.spawn(async move {
            let staged = match &stager {
                Some(stager) => stage_repo(stager, &repo, &report).await,
                None => Err(FetchError::Unsupported("download settings")),
            };
            let staged = staged.unwrap_or_else(|err| {
                log(format_args!("{}: left to libzypp: {err}", repo.alias));
                let by_design = matches!(err, FetchError::Unsupported(_));
                Staged::Skipped((!by_design).then(|| err.to_string()))
            });
            report(Message::Staged(index, staged));
        });
    }
}

/// `cache_dir` if it is writable. Stale staging directories left behind by an
/// interrupted refresh are removed, but only when old enough that a concurrent
/// refresh could not still be using them.
fn staging_root(cache_dir: &Path) -> PathBuf {
    if std::fs::create_dir_all(cache_dir).is_err() || tempfile::tempfile_in(cache_dir).is_err() {
        return std::env::temp_dir();
    }
    const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let now = std::time::SystemTime::now();
    for entry in std::fs::read_dir(cache_dir).into_iter().flatten().flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX)
        {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_AFTER);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    cache_dir.to_path_buf()
}

impl Stager {
    /// Provide one verified metadata file at `job.target`.
    async fn file(
        &self,
        job: Job,
        cached: PathBuf,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> Result<(), FetchError> {
        let slot = {
            let mut downloaded = self.downloaded.lock().unwrap();
            downloaded
                .entry(job.checksum.hex.clone())
                .or_default()
                .clone()
        };
        // Others needing the same file wait here until it is complete.
        let mut slot = slot.lock().await;
        let source = slot.clone();
        let (job, done) = tokio::task::spawn_blocking(move || {
            // Parts of the old metadata are often still valid. This must not
            // create directories, because it cannot be cancelled.
            let done = source.is_some_and(|path| std::fs::copy(path, &job.target).is_ok())
                || (job.checksum.matches_file(&cached)
                    && std::fs::copy(&cached, &job.target).is_ok());
            (job, done)
        })
        .await
        .map_err(FetchError::from_join)?;
        if !done {
            progress(Progress::Expect(job.size.unwrap_or(0)));
            self.fetcher.file(&job, progress).await?;
        }
        *slot = Some(job.target);
        Ok(())
    }
}

async fn stage_repo(
    stager: &Arc<Stager>,
    repo: &RepoSource,
    report: &(impl Fn(Message) + Clone + Send + Sync + 'static),
) -> Result<Staged, FetchError> {
    let url = repo
        .url
        .as_deref()
        .ok_or(FetchError::Unsupported("repository URL"))?;
    let base =
        Url::parse(&format!("{}/", url.trim_end_matches('/'))).map_err(|_| FetchError::NoUrl)?;
    let resolve = |path: &str| base.join(path).map_err(|_| FetchError::NoUrl);

    let index_url = resolve("repodata/repomd.xml")?;
    let cached_index = repo.metadata_dir.join("repodata/repomd.xml");
    let index = if stager.force {
        stager.fetcher.bytes(&index_url, INDEX_LIMIT).await?
    } else {
        let modified = std::fs::metadata(&cached_index)
            .and_then(|metadata| metadata.modified())
            .ok();
        let Some(index) = stager
            .fetcher
            .bytes_if_modified_since(&index_url, INDEX_LIMIT, modified)
            .await?
        else {
            return Ok(Staged::Unchanged);
        };
        if std::fs::read(&cached_index).is_ok_and(|cached| cached == index) {
            return Ok(Staged::Unchanged);
        }
        index
    };
    let text =
        std::str::from_utf8(&index).map_err(|_| FetchError::Unsupported("repomd.xml encoding"))?;
    let repomd = Repomd::parse(text, &stager.locales)?;

    let staging = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(&stager.staging_root)?;
    std::fs::create_dir_all(staging.path().join("repodata"))?;
    std::fs::write(staging.path().join("repodata/repomd.xml"), &index)?;

    let mut tasks: JoinSet<Result<(), FetchError>> = JoinSet::new();

    // Signature, keys and media info may legitimately be absent. Any other
    // failure must not make the repository look unsigned, so it aborts staging.
    let optional = [
        "repodata/repomd.xml.asc",
        "repodata/repomd.xml.key",
        "media.1/media",
    ]
    .into_iter()
    .map(str::to_string)
    .chain(repomd.key_files);
    for path in optional {
        let (stager, url) = (stager.clone(), resolve(&path)?);
        let target = staging.path().join(&path);
        tasks.spawn(async move {
            match stager.fetcher.bytes(&url, INDEX_LIMIT).await {
                Ok(data) => {
                    std::fs::create_dir_all(target.parent().expect("inside staging"))?;
                    Ok(std::fs::write(target, data)?)
                }
                Err(FetchError::NotFound) => Ok(()),
                Err(err) => Err(err),
            }
        });
    }

    for file in repomd.files {
        let target = staging.path().join(&file.href);
        std::fs::create_dir_all(target.parent().expect("inside staging"))?;
        let cached = repo.metadata_dir.join(&file.href);
        let job = Job {
            name: format!(
                "{}: {}",
                repo.alias,
                file.href.rsplit('/').next().unwrap_or(&file.href)
            ),
            urls: vec![resolve(&file.href)?],
            target,
            checksum: file.checksum,
            size: file.size,
        };
        let (stager, report) = (stager.clone(), report.clone());
        tasks.spawn(async move {
            let progress = |progress| report(Message::Progress(progress));
            stager.file(job, cached, &progress).await
        });
    }

    // Configured signing keys. libzypp fetches what is missing here.
    for (index, url) in repo.gpg_keys.iter().enumerate() {
        let Some(url) = url.as_deref().and_then(|url| Url::parse(url).ok()) else {
            continue;
        };
        let target = staging.path().join("saku-keys").join(index.to_string());
        std::fs::create_dir_all(target.parent().expect("inside staging"))?;
        let stager = stager.clone();
        tasks.spawn(async move {
            if let Ok(key) = stager.fetcher.bytes(&url, INDEX_LIMIT).await {
                std::fs::write(target, key)?;
            }
            Ok(())
        });
    }

    while let Some(result) = tasks.join_next().await {
        if let Err(err) = result.map_err(FetchError::from_join).flatten() {
            // Wait for the other tasks to stop, so that none of them recreates
            // the staging directory after it was removed.
            tasks.shutdown().await;
            return Err(err);
        }
    }
    Ok(Staged::Ready(staging))
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    fn stage(set: RepoSet, force: bool, cache_dir: &Path) -> Vec<Staged> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let runtime = super::super::runtime().unwrap();
        start(&runtime, set, force, cache_dir, move |message| {
            let _ = sender.send(message);
        });
        let mut staged: Vec<(usize, Staged)> = receiver
            .iter()
            .filter_map(|message| match message {
                Message::Staged(index, staged) => Some((index, staged)),
                Message::Progress(_) => None,
            })
            .collect();
        staged.sort_by_key(|(index, _)| *index);
        staged.into_iter().map(|(_, staged)| staged).collect()
    }

    fn source(alias: &str, url: &Url, cache: &Path) -> RepoSource {
        RepoSource {
            alias: alias.into(),
            url: Some(url.to_string()),
            metadata_dir: cache.join("raw"),
            gpg_keys: Vec::new(),
        }
    }

    fn index(content: &[u8]) -> Vec<u8> {
        format!(
            r#"<repomd><data type="primary"><checksum type="sha256">{}</checksum>
               <location href="repodata/p.gz"/><size>{}</size></data></repomd>"#,
            sha256(content).hex,
            content.len()
        )
        .into_bytes()
    }

    fn stage_one(url: &Url, cache: &Path, force: bool) -> Staged {
        let set = RepoSet {
            settings: settings(),
            locales: Vec::new(),
            repos: vec![source("repo", url, cache)],
        };
        stage(set, force, &cache.join("staging")).remove(0)
    }

    #[test]
    fn identical_files_are_downloaded_once_and_keys_are_staged() {
        let (url, requests) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
            ("/key.asc", 200, b"key".to_vec()),
        ]);
        let cache = tempfile::tempdir().unwrap();
        let mut repos: Vec<RepoSource> = ["a", "b", "c"]
            .iter()
            .map(|alias| source(alias, &url, cache.path()))
            .collect();
        repos[0].gpg_keys = vec![None, Some(url.join("key.asc").unwrap().to_string())];
        let set = RepoSet {
            settings: settings(),
            locales: Vec::new(),
            repos,
        };

        let staged = stage(set, false, &cache.path().join("staging"));
        for staged in &staged {
            let Staged::Ready(dir) = staged else {
                panic!("expected staged metadata");
            };
            let primary = std::fs::read(dir.path().join("repodata/p.gz")).unwrap();
            assert_eq!(primary, b"primary");
        }
        let Staged::Ready(dir) = &staged[0] else {
            unreachable!()
        };
        assert_eq!(
            std::fs::read(dir.path().join("saku-keys/1")).unwrap(),
            b"key"
        );
        let requests = requests.lock().unwrap();
        let count = requests
            .iter()
            .filter(|path| *path == "/repodata/p.gz")
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn stages_changed_repository_with_signature() {
        let (url, _) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/repomd.xml.asc", 200, b"signature".to_vec()),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let cache = tempfile::tempdir().unwrap();

        let Staged::Ready(dir) = stage_one(&url, cache.path(), false) else {
            panic!("expected staged metadata");
        };
        let read = |path: &str| std::fs::read(dir.path().join(path)).unwrap();
        assert_eq!(read("repodata/p.gz"), b"primary");
        assert_eq!(read("repodata/repomd.xml.asc"), b"signature");
        assert!(!dir.path().join("repodata/repomd.xml.key").exists());
    }

    #[test]
    fn unchanged_repository_needs_one_request_unless_forced() {
        let (url, requests) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let cache = tempfile::tempdir().unwrap();
        let raw = cache.path().join("raw/repodata");
        std::fs::create_dir_all(&raw).unwrap();
        std::fs::write(raw.join("repomd.xml"), index(b"primary")).unwrap();

        assert!(matches!(
            stage_one(&url, cache.path(), false),
            Staged::Unchanged
        ));
        assert_eq!(*requests.lock().unwrap(), ["/repodata/repomd.xml"]);
        assert!(matches!(
            stage_one(&url, cache.path(), true),
            Staged::Ready(_)
        ));
    }

    #[test]
    fn conditional_get_uses_cached_mtime_and_accepts_not_modified() {
        let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let date = super::super::http_date(modified).unwrap();
        let (url, requests) = serve_with(vec![(
            "/repodata/repomd.xml",
            TestRoute::new(200, index(b"primary"))
                .header("Last-Modified", &date)
                .not_modified_if_since(&date),
        )]);
        let cache = tempfile::tempdir().unwrap();
        let raw = cache.path().join("raw/repodata");
        std::fs::create_dir_all(&raw).unwrap();
        let cached = raw.join("repomd.xml");
        std::fs::write(&cached, index(b"primary")).unwrap();
        std::fs::File::open(&cached)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();

        assert!(matches!(
            stage_one(&url, cache.path(), false),
            Staged::Unchanged
        ));
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/repodata/repomd.xml");
        assert_eq!(requests[0].header("if-modified-since"), Some(date.as_str()));
    }

    #[test]
    fn staging_root_removes_only_stale_directories() {
        let cache = tempfile::tempdir().unwrap();
        let fresh = cache.path().join("refresh-fresh");
        let stale = cache.path().join("refresh-stale");
        std::fs::create_dir_all(&fresh).unwrap();
        std::fs::create_dir_all(&stale).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 60 * 60);
        std::fs::File::open(&stale)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();

        assert_eq!(staging_root(cache.path()), cache.path());
        assert!(fresh.is_dir(), "recent staging directory must survive");
        assert!(!stale.exists(), "stale staging directory must be removed");
    }

    #[test]
    fn unavailable_signature_or_bad_metadata_is_left_to_libzypp() {
        let cache = tempfile::tempdir().unwrap();
        let (url, _) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/repomd.xml.asc", 503, Vec::new()),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        assert!(matches!(
            stage_one(&url, cache.path(), false),
            Staged::Skipped(Some(_))
        ));

        let (url, _) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/p.gz", 200, b"tampered".to_vec()),
        ]);
        assert!(matches!(
            stage_one(&url, cache.path(), false),
            Staged::Skipped(Some(_))
        ));
        // Nothing may be left behind.
        let staging = cache.path().join("staging");
        assert_eq!(std::fs::read_dir(staging).unwrap().count(), 0);
    }
}
