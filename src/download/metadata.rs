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

use super::mirrorlist;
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
    /// Plain HTTP(S) base URLs, in configured order. Empty when the repository
    /// is only reachable through a mirrorlist or only libzypp supports it.
    #[serde(default)]
    pub urls: Vec<String>,
    /// Optional mirrorlist or metalink URL. If fetching it fails while base
    /// URLs are present, the base URLs are used as fallback.
    #[serde(default)]
    pub mirrorlist: Option<String>,
    /// libzypp's cached metadata of this repository.
    pub metadata_dir: PathBuf,
    /// Configured signing keys; `None` if only libzypp can access one.
    #[serde(default)]
    pub gpg_keys: Vec<Option<String>>,
    /// `--plus-content` keywords a disabled repository has to announce in
    /// its repomd `<tags><content>` metadata. Empty for regular refreshes.
    /// If none matches, the repository is skipped before downloading the rest
    /// of its metadata.
    #[serde(default)]
    pub plus_content_keywords: Vec<String>,
}

/// Written by content-only probes so the bridge recognises the repository's
/// cached content keywords without importing its metadata.
pub const CONTENT_KEYWORDS_FILE: &str = ".saku-content-keywords";

#[derive(Debug)]
pub enum Staged {
    /// Let libzypp refresh from the network. Holds the error, if this was not
    /// skipped by design.
    Skipped(Option<String>),
    /// The cached metadata is current.
    Unchanged,
    /// New metadata, ready to be verified and imported by libzypp.
    Ready(TempDir),
    /// A disabled repository whose repomd content keywords do not match
    /// `--plus-content`; it stays disabled and its other files are not fetched.
    Filtered,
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
            let mut downloaded = self
                .downloaded
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let checksum = job
                .checksum
                .as_ref()
                .expect("metadata files have checksums");
            downloaded.entry(checksum.hex.clone()).or_default().clone()
        };
        // Others needing the same file wait here until it is complete.
        let mut slot = slot.lock().await;
        let source = slot.clone();
        let (job, done) = tokio::task::spawn_blocking(move || {
            // Parts of the old metadata are often still valid. This must not
            // create directories, because it cannot be cancelled.
            let done = source.is_some_and(|path| std::fs::copy(path, &job.target).is_ok())
                || (job
                    .checksum
                    .as_ref()
                    .is_some_and(|checksum| checksum.matches_file(&cached))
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
    if repo.urls.is_empty() && repo.mirrorlist.is_none() {
        return Err(FetchError::Unsupported("repository URL"));
    }
    let bases =
        mirrorlist::origins(&stager.fetcher, &repo.urls, repo.mirrorlist.as_deref()).await?;
    let resolve_all = |path: &str| -> Result<Vec<Url>, FetchError> {
        let urls: Vec<Url> = bases
            .iter()
            .filter_map(|base| base.join(path).ok())
            .collect();
        if urls.is_empty() {
            Err(FetchError::NoUrl)
        } else {
            Ok(urls)
        }
    };

    let index_urls = resolve_all("repodata/repomd.xml")?;
    let cached_index = repo.metadata_dir.join("repodata/repomd.xml");
    let index = if stager.force {
        stager.fetcher.bytes_from(&index_urls, INDEX_LIMIT).await?
    } else {
        let modified = std::fs::metadata(&cached_index)
            .and_then(|metadata| metadata.modified())
            .ok();
        let Some(index) = stager
            .fetcher
            .bytes_if_modified_since_from(&index_urls, INDEX_LIMIT, modified)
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

    if !repo.plus_content_keywords.is_empty()
        && !repo.plus_content_keywords.iter().any(|wanted| {
            repomd
                .content_keywords
                .iter()
                .any(|keyword| keyword.trim() == wanted.trim())
        })
    {
        // Remember what this disabled repository announces so it is not
        // probed again on every automatic refresh. Only the keywords are
        // cached; libzypp still imports and verifies everything if the
        // repository is enabled later.
        let _ = std::fs::create_dir_all(&repo.metadata_dir);
        let mut keywords = repomd.content_keywords.join("\n");
        if !keywords.is_empty() {
            keywords.push('\n');
        }
        let _ = std::fs::write(
            repo.metadata_dir.join(CONTENT_KEYWORDS_FILE),
            keywords.as_bytes(),
        );
        return Ok(Staged::Filtered);
    }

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
        let (stager, urls) = (stager.clone(), resolve_all(&path)?);
        let target = staging.path().join(&path);
        tasks.spawn(async move {
            match stager.fetcher.bytes_from(&urls, INDEX_LIMIT).await {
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
            urls: resolve_all(&file.href)?,
            target,
            checksum: Some(file.checksum),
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
            urls: vec![url.to_string()],
            mirrorlist: None,
            metadata_dir: cache.join("raw"),
            gpg_keys: Vec::new(),
            plus_content_keywords: Vec::new(),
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

    fn index_with_content(content: &[u8], keyword: &str) -> Vec<u8> {
        format!(
            r#"<repomd><tags><content>{keyword}</content></tags>
               <data type="primary"><checksum type="sha256">{}</checksum>
               <location href="repodata/p.gz"/><size>{}</size></data></repomd>"#,
            sha256(content).hex,
            content.len()
        )
        .into_bytes()
    }

    #[test]
    fn plus_content_probe_skips_nonmatching_metadata() {
        let (url, requests) = serve(vec![
            (
                "/repodata/repomd.xml",
                200,
                index_with_content(b"primary", "other"),
            ),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let cache = tempfile::tempdir().unwrap();
        let mut repo = source("repo", &url, cache.path());
        repo.plus_content_keywords = vec!["debug".into()];
        let set = RepoSet {
            settings: settings(),
            locales: Vec::new(),
            repos: vec![repo],
        };

        let staged = stage(set, false, &cache.path().join("staging"));
        assert!(matches!(staged[0], Staged::Filtered));
        assert_eq!(*requests.lock().unwrap(), ["/repodata/repomd.xml"]);
        let cached =
            std::fs::read_to_string(cache.path().join("raw").join(CONTENT_KEYWORDS_FILE)).unwrap();
        assert_eq!(cached, "other\n");
    }

    #[test]
    fn plus_content_probe_stages_matching_metadata() {
        let (url, requests) = serve(vec![
            (
                "/repodata/repomd.xml",
                200,
                index_with_content(b"primary", "debug"),
            ),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let cache = tempfile::tempdir().unwrap();
        let mut repo = source("repo", &url, cache.path());
        repo.plus_content_keywords = vec!["debug".into(), "debuginfo".into()];
        let set = RepoSet {
            settings: settings(),
            locales: Vec::new(),
            repos: vec![repo],
        };

        let staged = stage(set, false, &cache.path().join("staging"));
        assert!(matches!(staged[0], Staged::Ready(_)));
        assert!(
            requests
                .lock()
                .unwrap()
                .contains(&"/repodata/p.gz".to_string())
        );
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
    fn stage_repos(repos: Vec<RepoSource>, cache: &Path, force: bool) -> Vec<Staged> {
        let set = RepoSet {
            settings: settings(),
            locales: Vec::new(),
            repos,
        };
        stage(set, force, &cache.join("staging"))
    }

    fn source_with(
        alias: &str,
        urls: Vec<String>,
        mirrorlist: Option<String>,
        cache: &Path,
    ) -> RepoSource {
        RepoSource {
            alias: alias.into(),
            urls,
            mirrorlist,
            metadata_dir: cache.join("raw"),
            gpg_keys: Vec::new(),
            plus_content_keywords: Vec::new(),
        }
    }

    #[test]
    fn multiple_base_urls_fall_back_to_working_mirror() {
        let (bad, bad_requests) = serve(vec![]);
        let (good, good_requests) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let cache = tempfile::tempdir().unwrap();
        let repo = source_with(
            "repo",
            vec![bad.to_string(), good.to_string()],
            None,
            cache.path(),
        );

        let staged = stage_repos(vec![repo], cache.path(), false);
        let Staged::Ready(dir) = &staged[0] else {
            panic!("expected staged metadata");
        };
        assert_eq!(
            std::fs::read(dir.path().join("repodata/p.gz")).unwrap(),
            b"primary"
        );
        assert!(
            good_requests
                .lock()
                .unwrap()
                .contains(&"/repodata/repomd.xml".to_string())
        );
        assert!(!bad_requests.lock().unwrap().is_empty());
    }

    #[test]
    fn metalink_mirrorlist_is_fetched_once_and_honors_priority() {
        let (wrong, _) = serve(vec![("/repodata/repomd.xml", 200, b"<garbage/>".to_vec())]);
        let (good, _) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let wrong_url = wrong.join("repodata/repomd.xml").unwrap();
        let good_url = good.join("repodata/repomd.xml").unwrap();
        let metalink = format!(
            r#"<?xml version="1.0"?>
<metalink xmlns="urn:ietf:params:xml:ns:metalink">
  <file name="repomd.xml">
    <url priority="100">{wrong_url}</url>
    <url priority="1">{good_url}</url>
  </file>
</metalink>"#
        );
        let (list, list_requests) = serve(vec![("/list.metalink", 200, metalink.into_bytes())]);
        let mirrorlist = list.join("list.metalink").unwrap().to_string();
        let cache = tempfile::tempdir().unwrap();
        let repo = source_with("repo", Vec::new(), Some(mirrorlist), cache.path());

        let staged = stage_repos(vec![repo], cache.path(), false);
        let Staged::Ready(dir) = &staged[0] else {
            panic!("expected staged metadata");
        };
        assert_eq!(
            std::fs::read(dir.path().join("repodata/p.gz")).unwrap(),
            b"primary"
        );
        assert_eq!(*list_requests.lock().unwrap(), ["/list.metalink"]);
    }

    #[test]
    fn text_mirrorlist_is_used_for_metadata() {
        let (mirror, requests) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let content = format!("# mirrors\n{}\n", mirror);
        let (list, list_requests) = serve(vec![("/list.txt", 200, content.into_bytes())]);
        let mirrorlist = list.join("list.txt").unwrap().to_string();
        let cache = tempfile::tempdir().unwrap();
        let repo = source_with("repo", Vec::new(), Some(mirrorlist), cache.path());

        let staged = stage_repos(vec![repo], cache.path(), false);
        assert!(matches!(staged[0], Staged::Ready(_)));
        assert_eq!(*list_requests.lock().unwrap(), ["/list.txt"]);
        assert!(
            requests
                .lock()
                .unwrap()
                .contains(&"/repodata/repomd.xml".to_string())
        );
    }

    #[test]
    fn corrupt_metadata_mirror_falls_back_to_working_base_url() {
        let (bad, bad_requests) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/p.gz", 200, b"bad".to_vec()),
        ]);
        let (good, good_requests) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let cache = tempfile::tempdir().unwrap();
        let repo = source_with(
            "repo",
            vec![bad.to_string(), good.to_string()],
            None,
            cache.path(),
        );

        let staged = stage_repos(vec![repo], cache.path(), false);
        let Staged::Ready(dir) = &staged[0] else {
            panic!("expected staged metadata");
        };
        assert_eq!(
            std::fs::read(dir.path().join("repodata/p.gz")).unwrap(),
            b"primary"
        );
        assert!(
            bad_requests
                .lock()
                .unwrap()
                .contains(&"/repodata/p.gz".to_string())
        );
        assert!(
            good_requests
                .lock()
                .unwrap()
                .contains(&"/repodata/p.gz".to_string())
        );
    }

    #[test]
    fn failed_refresh_leaves_existing_metadata_cache_untouched() {
        let (url, _) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"new")),
            ("/repodata/p.gz", 200, b"bad".to_vec()),
        ]);
        let cache = tempfile::tempdir().unwrap();
        let raw = cache.path().join("raw/repodata");
        std::fs::create_dir_all(&raw).unwrap();
        let old_index = index(b"old");
        std::fs::write(raw.join("repomd.xml"), &old_index).unwrap();
        std::fs::write(raw.join("p.gz"), b"old").unwrap();

        let staged = stage_one(&url, cache.path(), true);
        assert!(matches!(staged, Staged::Skipped(Some(_))));
        assert_eq!(std::fs::read(raw.join("repomd.xml")).unwrap(), old_index);
        assert_eq!(std::fs::read(raw.join("p.gz")).unwrap(), b"old");
        let staging = cache.path().join("staging");
        assert_eq!(std::fs::read_dir(staging).unwrap().count(), 0);
    }

    #[test]
    fn mirrorlist_failure_falls_back_to_base_urls_or_libzypp() {
        let (good, _) = serve(vec![
            ("/repodata/repomd.xml", 200, index(b"primary")),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let (list, _) = serve(vec![]);
        let mirrorlist = list.join("missing.txt").unwrap().to_string();
        let cache = tempfile::tempdir().unwrap();

        let with_base = source_with(
            "with-base",
            vec![good.to_string()],
            Some(mirrorlist.clone()),
            cache.path(),
        );
        let staged = stage_repos(vec![with_base], cache.path(), false);
        assert!(matches!(staged[0], Staged::Ready(_)));

        let mirrorlist_only = source_with("only-list", Vec::new(), Some(mirrorlist), cache.path());
        let staged = stage_repos(vec![mirrorlist_only], cache.path(), false);
        assert!(matches!(staged[0], Staged::Skipped(Some(_))));
    }
}
