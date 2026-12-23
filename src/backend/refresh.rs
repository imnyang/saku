//! Refreshes many repositories at once.
//!
//! Every repository passes through three steps on its own: metadata download
//! (async), import and verification by libzypp (this thread, because libzypp is
//! not thread-safe), and building the solv cache (helper processes). Whichever
//! repository is done first is reported first.

use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::{Semaphore, mpsc};

use crate::backend::{Event, EventSink, RefreshReport, RepoRefresh};
use crate::download::metadata::{self, Message, RepoSet, Staged};
use crate::download::{Meter, runtime};
use crate::error::{Error, Result};

/// Package counts reported after loading a refreshed repository.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepoLoad {
    pub packages: usize,
    pub updated_packages: usize,
}

/// The libzypp operations a refresh needs, one repository at a time.
pub trait RepoImporter {
    /// Verify and import new metadata, from `staged` or else from the network.
    fn import(&self, alias: &str, staged: Option<&Path>, sink: &mut dyn EventSink) -> Result<()>;
    /// Load the repository, returning its package counts.
    fn load(&self, alias: &str, sink: &mut dyn EventSink) -> Result<RepoLoad>;
    /// A process that builds the solv cache ahead of `load`. If it fails,
    /// `load` builds the cache and reports the problem.
    fn cache_builder(&self, alias: &str) -> Option<Command>;
}

/// Whether a repository should be refreshed automatically now. A missing or
/// unreadable index file, a timestamp older than `delay`, or a timestamp in
/// the future all require a refresh. A zero delay always refreshes, matching
/// libzypp's `repo.refresh.delay = 0`.
pub fn is_refresh_due(metadata_dir: &Path, now: SystemTime, delay: Duration) -> bool {
    let index = metadata_dir.join("repodata/repomd.xml");
    match std::fs::metadata(index)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
    {
        Some(age) => age >= delay,
        None => true,
    }
}

enum Step {
    Download(Message),
    CacheBuilt(usize),
}

pub fn run(
    importer: &dyn RepoImporter,
    sources: RepoSet,
    force: bool,
    cache_dir: &Path,
    sink: &mut dyn EventSink,
) -> Result<RefreshReport> {
    let repos: Vec<(String, PathBuf)> = sources
        .repos
        .iter()
        .map(|repo| {
            (
                repo.alias.clone(),
                repo.metadata_dir.join("repodata/repomd.xml"),
            )
        })
        .collect();
    sink.emit(&Event::RefreshStarted {
        aliases: repos.iter().map(|(alias, _)| alias.clone()).collect(),
    });

    let runtime = runtime()?;
    let (sender, mut steps) = mpsc::unbounded_channel();
    let downloads = sender.clone();
    metadata::start(&runtime, sources, force, cache_dir, move |message| {
        let _ = downloads.send(Step::Download(message));
    });

    let cores = std::thread::available_parallelism().map_or(2, |count| count.get().min(8));
    let builders = Arc::new(Semaphore::new(cores));
    let mut meter = Meter::default();
    let mut results: Vec<Option<RepoRefresh>> = vec![None; repos.len()];
    let mut finished = vec![false; repos.len()];
    let mut updated = vec![false; repos.len()];
    let mut downloading = repos.len();
    // Staged files may be copied to other repositories: keep them to the end.
    let mut staging = Vec::new();
    // libzypp's own downloads block this thread, so they come last.
    let mut deferred = VecDeque::new();

    while finished.iter().any(|done| !done) {
        let step = if downloading == 0 && !deferred.is_empty() {
            steps.try_recv().ok()
        } else {
            steps.blocking_recv()
        };
        let (index, staged) = match step {
            Some(Step::Download(Message::Progress(progress))) => {
                meter.update(progress, sink);
                continue;
            }
            Some(Step::Download(Message::Staged(index, staged))) => {
                downloading -= 1;
                match staged {
                    Staged::Skipped(reason) => {
                        deferred.push_back((index, reason));
                        continue;
                    }
                    Staged::Filtered => {
                        finished[index] = true;
                        continue;
                    }
                    staged => (index, staged),
                }
            }
            Some(Step::CacheBuilt(index)) => {
                let loaded = importer.load(&repos[index].0, sink);
                finish(
                    &mut results[index],
                    &repos[index].0,
                    updated[index],
                    loaded,
                    sink,
                );
                finished[index] = true;
                continue;
            }
            None => match deferred.pop_front() {
                Some((index, reason)) => (index, Staged::Skipped(reason)),
                None => break,
            },
        };

        let (alias, index_file) = &repos[index];
        let before = (matches!(staged, Staged::Skipped(_)) && !force)
            .then(|| std::fs::read(index_file).ok());
        let imported = match &staged {
            Staged::Filtered => unreachable!("filtered repositories are skipped before import"),
            Staged::Unchanged => Ok(()),
            Staged::Ready(dir) => importer.import(alias, Some(dir.path()), sink),
            Staged::Skipped(reason) => {
                importer
                    .import(alias, None, sink)
                    .map_err(|err| match reason {
                        Some(reason) => Error::Backend(format!("{} ({reason})", describe(&err))),
                        None => err,
                    })
            }
        };
        if let Err(err) = imported {
            finish(&mut results[index], alias, false, Err(err), sink);
            finished[index] = true;
            continue;
        }
        updated[index] = matches!(staged, Staged::Ready(_))
            || force
            || before.is_some_and(|before| before != std::fs::read(index_file).ok());
        // Unchanged repositories already have their cache; loading them will
        // still build it if needed, without spawning a helper process.
        let command = if matches!(staged, Staged::Unchanged) {
            None
        } else {
            importer.cache_builder(alias)
        };
        // Remember when this repository was last checked (also for changed
        // metadata), so the automatic refresh delay starts now.
        let _ = File::open(index_file).and_then(|file| file.set_modified(SystemTime::now()));
        staging.push(staged);

        let (builders, sender) = (builders.clone(), sender.clone());
        runtime.spawn(async move {
            let _permit = builders.acquire_owned().await;
            if let Some(mut command) = command {
                let _ = tokio::task::spawn_blocking(move || {
                    command
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                })
                .await;
            }
            let _ = sender.send(Step::CacheBuilt(index));
        });
    }

    Ok(RefreshReport {
        repos: results.into_iter().flatten().collect(),
    })
}

/// The message without prefixes repeating what the report already says:
/// libzypp starts repository errors with `[alias|url] `.
fn describe(err: &Error) -> String {
    let text = match err {
        Error::Backend(message)
        | Error::NotFound(message)
        | Error::InvalidArgs(message)
        | Error::Zypp(message)
        | Error::AlreadyExists(message)
        | Error::CommitFailed(message)
        | Error::Privileges(message)
        | Error::NoRepos(message) => message.clone(),
        err => err.to_string(),
    };
    match text
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
    {
        Some((source, message)) if source.contains('|') => message.trim().to_string(),
        _ => text.trim().to_string(),
    }
}

fn finish(
    slot: &mut Option<RepoRefresh>,
    alias: &str,
    updated: bool,
    loaded: Result<RepoLoad>,
    sink: &mut dyn EventSink,
) {
    let (packages, updated_packages, error) = match loaded {
        Ok(load) => (load.packages, load.updated_packages, None),
        Err(err) => (0, 0, Some(describe(&err))),
    };
    let updated = updated && error.is_none();
    let report = RepoRefresh {
        alias: alias.to_string(),
        packages,
        updated_packages: if updated { updated_packages } else { 0 },
        updated,
        error,
    };
    sink.emit(&Event::Refreshed(report.clone()));
    *slot = Some(report);
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::config::DEFAULT_AUTO_REFRESH_DELAY;
    use crate::download::metadata::RepoSource;
    use crate::download::testing::{serve, settings};

    #[derive(Default)]
    struct FakeImporter(RefCell<Vec<String>>);

    impl RepoImporter for FakeImporter {
        fn import(
            &self,
            alias: &str,
            staged: Option<&Path>,
            _sink: &mut dyn EventSink,
        ) -> Result<()> {
            if alias == "slow" {
                assert!(staged.is_some());
            } else {
                assert!(staged.is_none());
            }
            self.0.borrow_mut().push(alias.to_string());
            match alias {
                "broken" => Err(Error::Backend("[broken|http://x] no metadata".into())),
                _ => Ok(()),
            }
        }
        fn load(&self, _alias: &str, _sink: &mut dyn EventSink) -> Result<RepoLoad> {
            Ok(RepoLoad {
                packages: 7,
                updated_packages: 3,
            })
        }
        fn cache_builder(&self, alias: &str) -> Option<Command> {
            let mut command = Command::new("sleep");
            command.arg(if alias == "slow" { "0.5" } else { "0" });
            Some(command)
        }
    }

    struct Finished(Vec<String>);

    impl EventSink for Finished {
        fn emit(&mut self, event: &Event) {
            if let Event::Refreshed(repo) = event {
                self.0.push(repo.alias.clone());
            }
        }
    }

    #[test]
    fn automatic_refresh_respects_delay() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("repodata/repomd.xml");
        std::fs::create_dir_all(index.parent().unwrap()).unwrap();
        let now = SystemTime::now();
        let delay = DEFAULT_AUTO_REFRESH_DELAY;

        // Missing metadata always needs a refresh.
        assert!(is_refresh_due(dir.path(), now, delay));
        std::fs::write(&index, b"index").unwrap();

        File::open(&index)
            .unwrap()
            .set_modified(now - Duration::from_secs(5 * 60))
            .unwrap();
        assert!(!is_refresh_due(dir.path(), now, delay));
        // `repo.refresh.delay = 0` means always check.
        assert!(is_refresh_due(dir.path(), now, Duration::ZERO));

        File::open(&index)
            .unwrap()
            .set_modified(now - Duration::from_secs(11 * 60))
            .unwrap();
        assert!(is_refresh_due(dir.path(), now, delay));

        File::open(&index)
            .unwrap()
            .set_modified(now + Duration::from_secs(60))
            .unwrap();
        assert!(is_refresh_due(dir.path(), now, delay));
    }

    #[test]
    fn filtered_plus_content_probe_is_not_imported_or_loaded() {
        use sha2::{Digest, Sha256};

        let digest = Sha256::digest(b"primary");
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let index = format!(
            r#"<repomd><tags><content>other</content></tags>
               <data type="primary"><checksum type="sha256">{hex}</checksum>
               <location href="repodata/p.gz"/><size>7</size></data></repomd>"#
        )
        .into_bytes();
        let (url, _) = serve(vec![
            ("/repodata/repomd.xml", 200, index),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let cache = tempfile::tempdir().unwrap();
        let source = RepoSource {
            alias: "probe".into(),
            urls: vec![url.to_string()],
            mirrorlist: None,
            metadata_dir: cache.path().join("raw-probe"),
            gpg_keys: Vec::new(),
            plus_content_keywords: vec!["debug".into()],
        };
        let sources = RepoSet {
            settings: settings(),
            locales: Vec::new(),
            repos: vec![source],
        };
        let importer = FakeImporter::default();
        let mut sink = Finished(Vec::new());
        let report = run(&importer, sources, false, cache.path(), &mut sink).unwrap();

        assert!(report.repos.is_empty());
        assert!(sink.0.is_empty());
        assert!(importer.0.borrow().is_empty());
    }

    #[test]
    fn reports_in_order_of_completion_and_survives_failures() {
        use sha2::{Digest, Sha256};

        let digest = Sha256::digest(b"primary");
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let index = format!(
            r#"<repomd><data type="primary"><checksum type="sha256">{hex}</checksum>
               <location href="repodata/p.gz"/><size>7</size></data></repomd>"#
        )
        .into_bytes();
        let (url, _) = serve(vec![
            ("/repodata/repomd.xml", 200, index),
            ("/repodata/p.gz", 200, b"primary".to_vec()),
        ]);
        let cache = tempfile::tempdir().unwrap();
        let slow_metadata = cache.path().join("raw-slow");
        std::fs::create_dir_all(slow_metadata.join("repodata")).unwrap();
        std::fs::write(slow_metadata.join("repodata/repomd.xml"), b"old").unwrap();
        let source = |alias: &str, url: Option<String>, metadata_dir: &Path| RepoSource {
            alias: alias.into(),
            urls: url.into_iter().collect(),
            mirrorlist: None,
            metadata_dir: metadata_dir.to_path_buf(),
            gpg_keys: Vec::new(),
            plus_content_keywords: Vec::new(),
        };
        let sources = RepoSet {
            settings: settings(),
            locales: Vec::new(),
            repos: vec![
                source("slow", Some(url.to_string()), &slow_metadata),
                source("broken", None, &cache.path().join("raw")),
                source("zypp-only", None, &cache.path().join("raw")),
            ],
        };
        let importer = FakeImporter::default();
        let mut sink = Finished(Vec::new());
        let report = run(&importer, sources, false, cache.path(), &mut sink).unwrap();

        let mut imported = importer.0.borrow().clone();
        imported.sort();
        assert_eq!(imported, ["broken", "slow", "zypp-only"]);
        assert_eq!(sink.0.len(), 3);
        assert_eq!(sink.0[2], "slow");
        let order: Vec<&str> = report
            .repos
            .iter()
            .map(|repo| repo.alias.as_str())
            .collect();
        assert_eq!(order, ["slow", "broken", "zypp-only"]);
        assert_eq!(report.repos[1].error.as_deref(), Some("no metadata"));
        assert_eq!(
            (
                report.repos[0].packages,
                report.repos[0].updated_packages,
                report.repos[0].updated
            ),
            (7, 3, true)
        );
    }
}
