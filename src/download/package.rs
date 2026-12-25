//! Parallel package downloads ahead of a libzypp commit.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use rayon::prelude::*;
use reqwest::Url;
use serde::Deserialize;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

use super::mirrorlist;
use super::{Checksum, FetchError, Fetcher, Job, Meter, Progress, Settings, log, runtime};
use crate::backend::EventSink;

/// Packages a transaction needs, as reported by the bridge.
#[derive(Debug, Deserialize)]
pub struct PackageSet {
    pub settings: Settings,
    /// Per-repository download metadata, keyed by repository alias.
    #[serde(default)]
    pub repos: HashMap<String, PackageRepo>,
    pub files: Vec<PackageFile>,
}

/// Extra repository information needed to resolve mirrorlists for packages.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PackageRepo {
    /// Plain HTTP(S) mirrorlist or metalink URL, when configured and safe for
    /// the fast path.
    #[serde(default)]
    pub mirrorlist: Option<String>,
    /// Repository sub-path below each mirror origin.
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct PackageFile {
    pub name: String,
    pub urls: Vec<String>,
    /// Repository alias, for looking up mirrorlist information.
    #[serde(default)]
    pub repo: Option<String>,
    /// Package location relative to the repository root.
    #[serde(default)]
    pub location: Option<String>,
    /// Where libzypp keeps the package once it accepted it.
    pub cached: PathBuf,
    /// libzypp's pre-download location. Files placed here still go through
    /// libzypp's package signature check, unlike files placed in `cached`.
    pub target: PathBuf,
    pub checksum_type: String,
    pub checksum: String,
    pub size: u64,
}

/// A verified job with the repository metadata needed to append mirrors.
struct PendingJob {
    job: Job,
    mirrorlist: Option<String>,
    repo_path: String,
    location: String,
}

impl PackageFile {
    /// The pending job, or `None` if libzypp has to handle this file or
    /// already has it.
    fn pending(&self, repos: &HashMap<String, PackageRepo>) -> Option<PendingJob> {
        let checksum = Checksum::new(&self.checksum_type, &self.checksum)?;
        if checksum.matches_file(&self.cached) || checksum.matches_file(&self.target) {
            return None;
        }
        let urls: Vec<Url> = self
            .urls
            .iter()
            .filter_map(|url| Url::parse(url).ok())
            .collect();
        let repo = self.repo.as_ref().and_then(|alias| repos.get(alias));
        let mirrorlist = repo.and_then(|repo| repo.mirrorlist.clone());
        if urls.is_empty() && mirrorlist.is_none() {
            return None;
        }
        Some(PendingJob {
            job: Job {
                name: self.name.clone(),
                urls,
                target: self.target.clone(),
                checksum: Some(checksum),
                size: (self.size > 0).then_some(self.size),
            },
            mirrorlist,
            repo_path: repo.map(|repo| repo.path.clone()).unwrap_or_default(),
            location: self.location.clone().unwrap_or_else(|| self.name.clone()),
        })
    }
}

/// Acquire a download lane while continuing to drain progress events.
async fn wait_for_lane(
    lanes: &Arc<Semaphore>,
    receiver: &mut mpsc::UnboundedReceiver<Progress>,
    meter: &mut Meter,
    sink: &mut dyn EventSink,
) -> tokio::sync::OwnedSemaphorePermit {
    loop {
        match lanes.clone().try_acquire_owned() {
            Ok(permit) => return permit,
            Err(tokio::sync::TryAcquireError::NoPermits) => {
                tokio::select! {
                    permit = lanes.clone().acquire_owned() => {
                        return permit.expect("never closed");
                    }
                    progress = receiver.recv() => {
                        if let Some(progress) = progress {
                            meter.update(progress, sink);
                        }
                    }
                }
            }
            Err(tokio::sync::TryAcquireError::Closed) => {
                unreachable!("lane semaphore is never closed")
            }
        }
    }
}

/// Resolve every configured mirrorlist once and append its mirrors to the
/// matching package jobs. Failures keep any configured base URLs.
async fn resolve_mirrors(fetcher: &Arc<Fetcher>, pending: &mut [PendingJob]) {
    let mut unique: HashMap<String, ()> = HashMap::new();
    for item in pending.iter() {
        if let Some(raw) = &item.mirrorlist {
            unique.entry(raw.clone()).or_default();
        }
    }
    let mut resolved: HashMap<String, Result<Vec<Url>, FetchError>> = HashMap::new();
    let mut tasks = JoinSet::new();
    for raw in unique.into_keys() {
        let fetcher = fetcher.clone();
        tasks.spawn(async move {
            let result = mirrorlist::fetch_mirrors(&fetcher, &raw).await;
            (raw, result)
        });
    }
    while let Some(result) = tasks.join_next().await {
        if let Ok((raw, result)) = result {
            resolved.insert(raw, result);
        }
    }

    for item in pending.iter_mut() {
        let Some(raw) = &item.mirrorlist else {
            continue;
        };
        let Some(result) = resolved.get(raw) else {
            continue;
        };
        match result {
            Ok(mirrors) => {
                for base in mirrors {
                    let Some(url) =
                        mirrorlist::join_repo_path(base, &item.repo_path, &item.location)
                    else {
                        continue;
                    };
                    if !item
                        .job
                        .urls
                        .iter()
                        .any(|existing| existing.as_str() == url.as_str())
                    {
                        item.job.urls.push(url);
                    }
                }
            }
            Err(err) => log(format_args!("mirrorlist {raw} failed: {err}")),
        }
    }
}

/// Download what is missing. Files that fail are left for libzypp.
pub fn prefetch(set: PackageSet, sink: &mut dyn EventSink) -> Result<(), FetchError> {
    if !set.settings.enabled() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    // Verifying an already filled cache is CPU bound: use all cores.
    let mut pending: Vec<PendingJob> = set
        .files
        .par_iter()
        .filter_map(|file| file.pending(&set.repos))
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    // Largest first, so that no big file is left running alone at the end. But
    // start with the smallest ones to probe mirror speeds without putting a
    // large download at the mercy of one slow mirror.
    let max_connections = set.settings.max_connections.max(1);
    let fetcher = Arc::new(Fetcher::new(set.settings)?);
    let (count, failed) = runtime()?.block_on(async {
        resolve_mirrors(&fetcher, &mut pending).await;
        let mut jobs: Vec<Job> = pending
            .into_iter()
            .filter_map(|item| {
                if item.job.urls.is_empty() {
                    log(format_args!(
                        "{}: no usable URLs, left to libzypp",
                        item.job.name
                    ));
                    None
                } else {
                    Some(item.job)
                }
            })
            .collect();
        if jobs.is_empty() {
            return (0usize, 0usize);
        }
        jobs.sort_by_key(|job| std::cmp::Reverse(job.size));
        let probes = jobs.iter().map(|job| job.urls.len()).max().unwrap_or(0);
        let probes = probes.min(jobs.len());
        let probe_start = jobs.len() - probes;
        jobs[probe_start..].reverse();
        jobs.rotate_right(probes);
        let count = jobs.len();

        let (sender, mut receiver) = mpsc::unbounded_channel();
        let _ = sender.send(Progress::Expect(
            jobs.iter().filter_map(|job| job.size).sum(),
        ));
        let mut meter = Meter::default();
        let mut tasks = JoinSet::new();
        // Driving lane acquisition by hand keeps task start order deterministic
        // (the small probe files really go first, one per mirror) while still
        // consuming progress events as downloads run.
        let lanes = Arc::new(Semaphore::new(max_connections));
        for job in jobs {
            let permit = wait_for_lane(&lanes, &mut receiver, &mut meter, sink).await;
            let (fetcher, sender) = (fetcher.clone(), sender.clone());
            tasks.spawn(async move {
                let _permit = permit;
                let progress = |progress| drop(sender.send(progress));
                fetcher.file(&job, &progress).await.is_err()
            });
        }
        drop(sender);
        while let Some(progress) = receiver.recv().await {
            meter.update(progress, sink);
        }
        meter.flush(sink);
        let failed = tasks
            .join_all()
            .await
            .into_iter()
            .filter(|failed| *failed)
            .count();
        (count, failed)
    });
    log(format_args!(
        "{} of {count} packages in {} ms",
        count - failed,
        started.elapsed().as_millis()
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use crate::backend::Event;

    struct Recorder(Vec<Event>);

    impl EventSink for Recorder {
        fn emit(&mut self, event: &Event) {
            self.0.push(event.clone());
        }
    }

    #[test]
    fn downloads_missing_packages_and_skips_cached_ones() {
        let (base, requests) = serve(vec![
            ("/new.rpm", 200, b"new".to_vec()),
            ("/cached.rpm", 200, b"cached".to_vec()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, content: &[u8]| PackageFile {
            name: name.into(),
            urls: vec![base.join(name).unwrap().to_string()],
            repo: None,
            location: None,
            cached: dir.path().join(name),
            target: dir.path().join(".preload").join(name),
            checksum_type: "sha256".into(),
            checksum: sha256(content).hex,
            size: content.len() as u64,
        };
        std::fs::write(dir.path().join("cached.rpm"), b"cached").unwrap();
        let set = PackageSet {
            settings: settings(),
            repos: HashMap::new(),
            files: vec![
                file("new.rpm", b"new"),
                file("cached.rpm", b"cached"),
                file("gone.rpm", b"gone"),
            ],
        };

        let mut events = Recorder(Vec::new());
        prefetch(set, &mut events).unwrap();

        let preload = dir.path().join(".preload");
        assert_eq!(std::fs::read(preload.join("new.rpm")).unwrap(), b"new");
        assert!(!preload.join("gone.rpm").exists());
        assert!(
            !requests
                .lock()
                .unwrap()
                .contains(&"/cached.rpm".to_string())
        );
        assert!(events.0.iter().any(|event| matches!(
            event,
            Event::DownloadProgress {
                received: 3,
                total: 7,
                ..
            }
        )));
    }
    #[test]
    fn downloads_packages_through_metalink_mirrorlist_in_priority_order() {
        let (bad, bad_requests) = serve(vec![("/pkg.rpm", 200, b"wrong".to_vec())]);
        let (good, good_requests) = serve(vec![("/pkg.rpm", 200, b"pkg".to_vec())]);
        let bad_url = bad.join("repodata/repomd.xml").unwrap();
        let good_url = good.join("repodata/repomd.xml").unwrap();
        let metalink = format!(
            r#"<?xml version="1.0"?>
<metalink xmlns="urn:ietf:params:xml:ns:metalink">
  <file name="repomd.xml">
    <url priority="100">{bad_url}</url>
    <url priority="1">{good_url}</url>
  </file>
</metalink>"#
        );
        let (list, list_requests) = serve(vec![("/list.metalink", 200, metalink.into_bytes())]);
        let dir = tempfile::tempdir().unwrap();
        let mut repos = std::collections::HashMap::new();
        repos.insert(
            "repo".to_string(),
            PackageRepo {
                mirrorlist: Some(list.join("list.metalink").unwrap().to_string()),
                path: String::new(),
            },
        );
        let set = PackageSet {
            settings: settings(),
            repos,
            files: vec![PackageFile {
                name: "pkg.rpm".into(),
                urls: Vec::new(),
                repo: Some("repo".into()),
                location: Some("pkg.rpm".into()),
                cached: dir.path().join("pkg.rpm"),
                target: dir.path().join(".preload/pkg.rpm"),
                checksum_type: "sha256".into(),
                checksum: sha256(b"pkg").hex,
                size: 3,
            }],
        };

        let mut events = Recorder(Vec::new());
        prefetch(set, &mut events).unwrap();

        assert_eq!(
            std::fs::read(dir.path().join(".preload/pkg.rpm")).unwrap(),
            b"pkg"
        );
        assert_eq!(*list_requests.lock().unwrap(), ["/list.metalink"]);
        assert!(
            good_requests
                .lock()
                .unwrap()
                .contains(&"/pkg.rpm".to_string())
        );
        assert!(bad_requests.lock().unwrap().is_empty());
    }

    #[test]
    fn package_mirrorlist_failure_falls_back_to_base_urls() {
        let (base, base_requests) = serve(vec![("/pkg.rpm", 200, b"pkg".to_vec())]);
        let (list, list_requests) = serve(vec![]);
        let dir = tempfile::tempdir().unwrap();
        let mut repos = std::collections::HashMap::new();
        repos.insert(
            "repo".to_string(),
            PackageRepo {
                mirrorlist: Some(list.join("missing.txt").unwrap().to_string()),
                path: String::new(),
            },
        );
        let set = PackageSet {
            settings: settings(),
            repos,
            files: vec![PackageFile {
                name: "pkg.rpm".into(),
                urls: vec![base.join("pkg.rpm").unwrap().to_string()],
                repo: Some("repo".into()),
                location: Some("pkg.rpm".into()),
                cached: dir.path().join("pkg.rpm"),
                target: dir.path().join(".preload/pkg.rpm"),
                checksum_type: "sha256".into(),
                checksum: sha256(b"pkg").hex,
                size: 3,
            }],
        };

        let mut events = Recorder(Vec::new());
        prefetch(set, &mut events).unwrap();

        assert_eq!(
            std::fs::read(dir.path().join(".preload/pkg.rpm")).unwrap(),
            b"pkg"
        );
        assert_eq!(*list_requests.lock().unwrap(), ["/missing.txt"]);
        assert!(
            base_requests
                .lock()
                .unwrap()
                .contains(&"/pkg.rpm".to_string())
        );
    }

    #[test]
    fn package_mirrorlist_downloads_still_require_checksum() {
        let (mirror, _) = serve(vec![("/pkg.rpm", 200, b"tampered".to_vec())]);
        let content = format!("{}\n", mirror);
        let (list, _) = serve(vec![("/list.txt", 200, content.into_bytes())]);
        let dir = tempfile::tempdir().unwrap();
        let mut repos = std::collections::HashMap::new();
        repos.insert(
            "repo".to_string(),
            PackageRepo {
                mirrorlist: Some(list.join("list.txt").unwrap().to_string()),
                path: String::new(),
            },
        );
        let set = PackageSet {
            settings: settings(),
            repos,
            files: vec![PackageFile {
                name: "pkg.rpm".into(),
                urls: Vec::new(),
                repo: Some("repo".into()),
                location: Some("pkg.rpm".into()),
                cached: dir.path().join("pkg.rpm"),
                target: dir.path().join(".preload/pkg.rpm"),
                checksum_type: "sha256".into(),
                checksum: sha256(b"pkg").hex,
                size: 3,
            }],
        };

        let mut events = Recorder(Vec::new());
        prefetch(set, &mut events).unwrap();

        assert!(!dir.path().join(".preload/pkg.rpm").exists());
        assert_eq!(
            std::fs::read_dir(dir.path().join(".preload"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn corrupt_mirror_falls_back_to_next_mirror() {
        let (bad, bad_requests) = serve(vec![("/pkg.rpm", 200, b"bad".to_vec())]);
        let (good, good_requests) = serve(vec![("/pkg.rpm", 200, b"pkg".to_vec())]);
        let dir = tempfile::tempdir().unwrap();
        let checksum = sha256(b"pkg");
        let set = PackageSet {
            settings: settings(),
            repos: HashMap::new(),
            files: vec![PackageFile {
                name: "pkg.rpm".into(),
                urls: vec![
                    bad.join("pkg.rpm").unwrap().to_string(),
                    good.join("pkg.rpm").unwrap().to_string(),
                ],
                repo: None,
                location: None,
                cached: dir.path().join("pkg.rpm"),
                target: dir.path().join(".preload/pkg.rpm"),
                checksum_type: "sha256".into(),
                checksum: checksum.hex.clone(),
                size: 3,
            }],
        };

        let mut events = Recorder(Vec::new());
        prefetch(set, &mut events).unwrap();

        let target = dir.path().join(".preload/pkg.rpm");
        assert_eq!(std::fs::read(&target).unwrap(), b"pkg");
        assert!(checksum.matches_file(&target));
        assert_eq!(*bad_requests.lock().unwrap(), ["/pkg.rpm"]);
        assert_eq!(*good_requests.lock().unwrap(), ["/pkg.rpm"]);
    }

    #[test]
    fn failed_download_leaves_existing_target_and_cache_untouched() {
        let (base, requests) = serve(vec![("/pkg.rpm", 200, b"bad".to_vec())]);
        let dir = tempfile::tempdir().unwrap();
        let cached = dir.path().join("pkg.rpm");
        let preload = dir.path().join(".preload");
        let target = preload.join("pkg.rpm");
        std::fs::create_dir_all(&preload).unwrap();
        std::fs::write(&cached, b"cached-old").unwrap();
        std::fs::write(&target, b"target-old").unwrap();
        let set = PackageSet {
            settings: settings(),
            repos: HashMap::new(),
            files: vec![PackageFile {
                name: "pkg.rpm".into(),
                urls: vec![base.join("pkg.rpm").unwrap().to_string()],
                repo: None,
                location: None,
                cached: cached.clone(),
                target: target.clone(),
                checksum_type: "sha256".into(),
                checksum: sha256(b"pkg").hex,
                size: 3,
            }],
        };

        let mut events = Recorder(Vec::new());
        prefetch(set, &mut events).unwrap();

        assert_eq!(std::fs::read(&cached).unwrap(), b"cached-old");
        assert_eq!(std::fs::read(&target).unwrap(), b"target-old");
        assert_eq!(std::fs::read_dir(&preload).unwrap().count(), 1);
        assert_eq!(*requests.lock().unwrap(), ["/pkg.rpm"]);
    }
}
