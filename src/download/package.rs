//! Parallel package downloads ahead of a libzypp commit.

use std::path::PathBuf;
use std::sync::Arc;

use rayon::prelude::*;
use reqwest::Url;
use serde::Deserialize;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

use super::{Checksum, FetchError, Fetcher, Job, Meter, Progress, Settings, log, runtime};
use crate::backend::EventSink;

/// Packages a transaction needs, as reported by the bridge.
#[derive(Debug, Deserialize)]
pub struct PackageSet {
    pub settings: Settings,
    pub files: Vec<PackageFile>,
}

#[derive(Debug, Deserialize)]
pub struct PackageFile {
    pub name: String,
    pub urls: Vec<String>,
    /// Where libzypp keeps the package once it accepted it.
    pub cached: PathBuf,
    /// libzypp's pre-download location. Files placed here still go through
    /// libzypp's package signature check, unlike files placed in `cached`.
    pub target: PathBuf,
    pub checksum_type: String,
    pub checksum: String,
    pub size: u64,
}

impl PackageFile {
    /// The download job, or `None` if libzypp has to handle this file or
    /// already has it.
    fn job(&self) -> Option<Job> {
        let checksum = Checksum::new(&self.checksum_type, &self.checksum)?;
        if checksum.matches_file(&self.cached) || checksum.matches_file(&self.target) {
            return None;
        }
        let urls: Vec<Url> = self
            .urls
            .iter()
            .filter_map(|url| Url::parse(url).ok())
            .collect();
        (!urls.is_empty()).then(|| Job {
            name: self.name.clone(),
            urls,
            target: self.target.clone(),
            checksum,
            size: (self.size > 0).then_some(self.size),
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

/// Download what is missing. Files that fail are left for libzypp.
pub fn prefetch(set: PackageSet, sink: &mut dyn EventSink) -> Result<(), FetchError> {
    if !set.settings.enabled() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    // Verifying an already filled cache is CPU bound: use all cores.
    let mut jobs: Vec<Job> = set.files.par_iter().filter_map(PackageFile::job).collect();
    if jobs.is_empty() {
        return Ok(());
    }
    // Largest first, so that no big file is left running alone at the end. But
    // start with the smallest ones to probe mirror speeds without putting a
    // large download at the mercy of one slow mirror.
    jobs.sort_by_key(|job| std::cmp::Reverse(job.size));
    let probes = jobs.iter().map(|job| job.urls.len()).max().unwrap_or(0);
    let probes = probes.min(jobs.len());
    let probe_start = jobs.len() - probes;
    jobs[probe_start..].reverse();
    jobs.rotate_right(probes);
    let count = jobs.len();

    let max_connections = set.settings.max_connections.max(1);
    let fetcher = Arc::new(Fetcher::new(set.settings)?);
    let failed = runtime()?.block_on(async {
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
        tasks
            .join_all()
            .await
            .into_iter()
            .filter(|failed| *failed)
            .count()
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
            cached: dir.path().join(name),
            target: dir.path().join(".preload").join(name),
            checksum_type: "sha256".into(),
            checksum: sha256(content).hex,
            size: content.len() as u64,
        };
        std::fs::write(dir.path().join("cached.rpm"), b"cached").unwrap();
        let set = PackageSet {
            settings: settings(),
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
}
