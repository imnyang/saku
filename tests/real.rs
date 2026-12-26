//! Real-backend (libzypp) integration tests.
//!
//! Two groups:
//!
//! - **chroot tests**: offline, work as any user. They pass `--root <tmp>`
//!   so nothing outside the sandbox is touched.
//! - **dry-run tests**: read-only transactions (`--dry-run`, `search`) against
//!   the live system. They need an openSUSE system with refreshed repository
//!   metadata (run `sudo saku refresh` once first). Assertions stay
//!   structural so they survive normal repo churn.
//!
//! Everything is gated by `SAKU_REAL=1` so a plain `cargo test` stays fast
//! and offline:
//!
//! ```sh
//! SAKU_REAL=1 cargo test --test real
//! # optional: which package the dry-run/search tests use (default: htop)
//! SAKU_REAL=1 SAKU_REAL_PKG=vim cargo test --test real
//! ```

#![cfg(feature = "zypp")]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn real_enabled() -> bool {
    std::env::var("SAKU_REAL").is_ok_and(|value| value == "1")
}

fn skip_real() {
    eprintln!("skipped: set SAKU_REAL=1 to run real-backend tests");
}

fn real_pkg() -> String {
    std::env::var("SAKU_REAL_PKG").unwrap_or_else(|_| "htop".into())
}

fn run_saku(args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(args)
        .output()
        .expect("failed to run saku");

    assert!(
        output.status.success(),
        "saku {:?} failed\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON from saku {:?}: {err}\nstdout: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
        )
    })
}

fn run_saku_raw(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(args)
        .output()
        .expect("failed to run saku")
}

/// Fresh sandbox root with the fixture repositories pre-seeded, matching the
/// layout the real backend reads: `<root>/etc/zypp/repos.d`.
fn chroot(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("saku-real-{name}-{}", std::process::id()));
    let repos_dir = root.join("etc/zypp/repos.d");
    std::fs::create_dir_all(&repos_dir).unwrap();
    for fixture in ["repo-oss.repo", "repo-update.repo"] {
        let source = PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/repos.d"
        ))
        .join(fixture);
        std::fs::copy(&source, repos_dir.join(fixture)).unwrap();
    }
    root
}

fn cleanup(root: &PathBuf) {
    let _ = std::fs::remove_dir_all(root);
}

fn write_plus_content_repo(dir: &Path, keyword: &str) {
    use sha2::{Digest, Sha256};

    let repodata = dir.join("repodata");
    std::fs::create_dir_all(&repodata).unwrap();
    let primary = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/plus-content-repo/repodata/primary.xml.gz"
    ))
    .unwrap();
    let digest = Sha256::digest(&primary);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    std::fs::write(repodata.join("primary.xml.gz"), &primary).unwrap();
    let repomd = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<repomd xmlns="http://linux.duke.edu/metadata/repo">
  <tags><content>{keyword}</content></tags>
  <data type="primary">
    <location href="repodata/primary.xml.gz"/>
    <checksum type="sha256">{hex}</checksum>
    <size>{}</size>
  </data>
</repomd>"#,
        primary.len()
    );
    std::fs::write(repodata.join("repomd.xml"), repomd).unwrap();
}

/// Serializes tests that start saku refreshes: libzypp's process lock is not
/// rooted, so two concurrent saku invocations on different roots would still
/// collide.
static REFRESH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct TestRepoServer {
    base: String,
    shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
    addr: std::net::SocketAddr,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestRepoServer {
    fn start(keywords: &[(&str, &str)]) -> Self {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let primary = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/plus-content-repo/repodata/primary.xml.gz"
        ))
        .unwrap();
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(&primary);
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for (prefix, keyword) in keywords {
            let repomd = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<repomd xmlns="http://linux.duke.edu/metadata/repo">
  <tags><content>{keyword}</content></tags>
  <data type="primary">
    <location href="repodata/primary.xml.gz"/>
    <checksum type="sha256">{hex}</checksum>
    <size>{}</size>
  </data>
</repomd>"#,
                primary.len()
            );
            files.push((
                format!("/{prefix}/repodata/repomd.xml"),
                repomd.into_bytes(),
            ));
            files.push((
                format!("/{prefix}/repodata/primary.xml.gz"),
                primary.clone(),
            ));
        }
        let files = Arc::new(files);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let thread = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(accepted) => accepted,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                let mut request = [0u8; 4096];
                let Ok(count) = stream.read(&mut request) else {
                    continue;
                };
                let request = String::from_utf8_lossy(&request[..count]);
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let response = match files.iter().find(|(name, _)| name == path) {
                    Some((_, body)) => {
                        let mut out = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        out.extend_from_slice(body);
                        out
                    }
                    None => {
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec()
                    }
                };
                let _ = stream.write_all(&response);
            }
        });
        Self {
            base: format!("http://{addr}"),
            shutdown,
            addr,
            thread: Some(thread),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{path}/", self.base)
    }
}

impl Drop for TestRepoServer {
    fn drop(&mut self) {
        self.shutdown
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Minimal HTTP server that serves one file path for remote RPM URL tests.
struct TestFileServer {
    base: String,
    shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
    addr: std::net::SocketAddr,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestFileServer {
    fn start(path: &str, body: Vec<u8>) -> Self {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let route = format!("/{path}");
        let body = Arc::new(body);
        let thread = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(accepted) => accepted,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                let mut request = [0u8; 4096];
                let Ok(count) = stream.read(&mut request) else {
                    continue;
                };
                let request = String::from_utf8_lossy(&request[..count]);
                let requested = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let response = if requested == route {
                    let mut out = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .into_bytes();
                    out.extend_from_slice(&body);
                    out
                } else {
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec()
                };
                let _ = stream.write_all(&response);
            }
        });
        Self {
            base: format!("http://{addr}"),
            shutdown,
            addr,
            thread: Some(thread),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.base)
    }
}

impl Drop for TestFileServer {
    fn drop(&mut self) {
        self.shutdown
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn plus_content_chroot(name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("saku-real-{name}-{}", std::process::id()));
    cleanup(&root);
    let repos_dir = root.join("etc/zypp/repos.d");
    std::fs::create_dir_all(&repos_dir).unwrap();
    let debug_repo = root.join("repos/debug-repo");
    let other_repo = root.join("repos/other-repo");
    write_plus_content_repo(&debug_repo, "debug");
    write_plus_content_repo(&other_repo, "other");
    std::fs::write(
        repos_dir.join("disabled.repo"),
        format!(
            "[repo-oss]\n\
             name=Main Repository (OSS)\n\
             baseurl=file://{}/\n\
             enabled=0\n\
             gpgcheck=0\n\
             autorefresh=1\n\
             [repo-update]\n\
             name=Main Update Repository\n\
             baseurl=file://{}/\n\
             enabled=0\n\
             gpgcheck=0\n\
             autorefresh=1\n",
            debug_repo.display(),
            other_repo.display()
        ),
    )
    .unwrap();
    (root, debug_repo, other_repo)
}

#[test]
fn real_repos_chroot_lists_fixtures() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("repos");
    let value = run_saku(&["--json", "--root", root.to_str().unwrap(), "repos"]);

    let repos = value["repos"].as_array().expect("repos array");
    assert!(repos.iter().any(|repo| repo["alias"] == "repo-oss"));
    assert!(repos.iter().any(|repo| repo["alias"] == "repo-update"));
    // Sandbox repos only: the live system's repositories must not leak in.
    assert_eq!(repos.len(), 2);

    cleanup(&root);
}

#[test]
fn real_repo_filter_hides_other_repositories() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("repo-filter");
    let value = run_saku(&[
        "--json",
        "--root",
        root.to_str().unwrap(),
        "--repo",
        "repo-oss",
        "repos",
    ]);
    let repos = value["repos"].as_array().expect("repos array");
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["alias"], "repo-oss");

    cleanup(&root);
}

#[test]
fn real_needs_rebooting_chroot_reads_root_flag() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("reboot");
    std::fs::create_dir_all(root.join("run")).unwrap();

    let output = run_saku_raw(&[
        "--json",
        "--root",
        root.to_str().unwrap(),
        "needs-rebooting",
    ]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["reboot_required"], false);

    std::fs::write(root.join("run/reboot-needed"), "").unwrap();
    let output = run_saku_raw(&[
        "--json",
        "--root",
        root.to_str().unwrap(),
        "needs-rebooting",
    ]);
    assert_eq!(output.status.code(), Some(102));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["reboot_required"], true);

    cleanup(&root);
}

#[test]
fn real_plus_content_scans_unrefreshed_disabled_repositories() {
    if !real_enabled() {
        return skip_real();
    }
    let _guard = REFRESH_LOCK.lock().unwrap();

    let (root, _debug_repo, _other_repo) = plus_content_chroot("plus-content");
    let root_arg = root.to_str().unwrap();

    let listed = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "--plus-content",
        "debug",
        "repos",
    ]);
    let listed_repos = listed["repos"].as_array().unwrap();
    let oss = listed_repos
        .iter()
        .find(|repo| repo["alias"] == "repo-oss")
        .unwrap();
    let update = listed_repos
        .iter()
        .find(|repo| repo["alias"] == "repo-update")
        .unwrap();
    assert_eq!(oss["enabled"], false);
    assert_eq!(update["enabled"], false);

    let refreshed = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "--plus-content",
        "debug",
        "refresh",
    ]);
    let reports = refreshed["refresh"]["repos"].as_array().unwrap();
    assert_eq!(reports.len(), 1, "reports: {reports:?}");
    assert_eq!(reports[0]["alias"], "repo-oss");
    assert_eq!(reports[0]["packages"], 1);

    let repos = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "--plus-content",
        "debug",
        "repos",
    ]);
    let repos = repos["repos"].as_array().unwrap();
    assert_eq!(
        repos
            .iter()
            .find(|repo| repo["alias"] == "repo-oss")
            .unwrap()["enabled"],
        true
    );
    assert_eq!(
        repos
            .iter()
            .find(|repo| repo["alias"] == "repo-update")
            .unwrap()["enabled"],
        false
    );

    let searched = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "--plus-content",
        "debug",
        "packages",
        "--available",
    ]);
    let packages = searched["packages"].as_array().unwrap();
    assert!(
        packages
            .iter()
            .any(|package| package["name"] == "htop" && package["repo"] == "repo-oss"),
        "packages: {packages:?}"
    );
    assert!(packages.iter().all(|package| package["name"] != "firefox"));

    cleanup(&root);
}

#[test]
fn real_plus_content_auto_refresh_before_install() {
    if !real_enabled() {
        return skip_real();
    }
    let _guard = REFRESH_LOCK.lock().unwrap();

    let (root, _debug_repo, _other_repo) = plus_content_chroot("plus-content-auto");
    let root_arg = root.to_str().unwrap();
    let installed = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "--plus-content",
        "debug",
        "install",
        "htop",
        "--dry-run",
    ]);
    let actions = installed["plan"]["actions"].as_array().unwrap();
    assert!(
        actions
            .iter()
            .any(|action| action["name"] == "htop" && action["repo"] == "repo-oss"),
        "actions: {actions:?}"
    );

    // A non-matching disabled repository remains ignored after automatic
    // refresh.
    let nonmatching = run_saku_raw(&[
        "--json",
        "--root",
        root_arg,
        "--plus-content",
        "debug",
        "install",
        "firefox",
        "--dry-run",
    ]);
    assert!(!nonmatching.status.success());

    cleanup(&root);
}

#[test]
fn real_plus_content_http_probe_and_auto_refresh() {
    if !real_enabled() {
        return skip_real();
    }
    let _guard = REFRESH_LOCK.lock().unwrap();

    let server = TestRepoServer::start(&[("debug", "debug"), ("other", "other")]);
    let root = chroot("plus-content-http");
    let repos_dir = root.join("etc/zypp/repos.d");
    std::fs::remove_dir_all(&repos_dir).unwrap();
    std::fs::create_dir_all(&repos_dir).unwrap();
    std::fs::write(
        repos_dir.join("disabled.repo"),
        format!(
            "[repo-oss]\n\
             name=Main Repository (OSS)\n\
             baseurl={}\n\
             enabled=0\n\
             gpgcheck=0\n\
             autorefresh=1\n\
             [repo-update]\n\
             name=Main Update Repository\n\
             baseurl={}\n\
             enabled=0\n\
             gpgcheck=0\n\
             autorefresh=1\n",
            server.url("debug"),
            server.url("other")
        ),
    )
    .unwrap();
    let root_arg = root.to_str().unwrap();

    let refreshed = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "--plus-content",
        "debug",
        "refresh",
    ]);
    let reports = refreshed["refresh"]["repos"].as_array().unwrap();
    assert_eq!(reports.len(), 1, "reports: {reports:?}");
    assert_eq!(reports[0]["alias"], "repo-oss");

    let installed = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "--plus-content",
        "debug",
        "install",
        "htop",
        "--dry-run",
        "--no-refresh",
    ]);
    let actions = installed["plan"]["actions"].as_array().unwrap();
    assert!(actions.iter().any(|action| action["name"] == "htop"));

    let auto_root = chroot("plus-content-http-auto");
    let auto_repos = auto_root.join("etc/zypp/repos.d");
    std::fs::remove_dir_all(&auto_repos).unwrap();
    std::fs::create_dir_all(&auto_repos).unwrap();
    std::fs::copy(
        repos_dir.join("disabled.repo"),
        auto_repos.join("disabled.repo"),
    )
    .unwrap();
    let auto = run_saku(&[
        "--json",
        "--root",
        auto_root.to_str().unwrap(),
        "--plus-content",
        "debug",
        "install",
        "htop",
        "--dry-run",
    ]);
    let actions = auto["plan"]["actions"].as_array().unwrap();
    assert!(actions.iter().any(|action| action["name"] == "htop"));

    cleanup(&root);
    cleanup(&auto_root);
}

#[test]
fn real_releasever_and_plus_repo_chroot() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("releasever-plus");
    std::fs::write(
        root.join("etc/zypp/repos.d/vars.repo"),
        "[vars]\nname=Vars\nbaseurl=http://example.test/$releasever/repo/\nenabled=1\n",
    )
    .unwrap();
    let root_arg = root.to_str().unwrap();

    let value = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "--releasever",
        "15.6",
        "repos",
    ]);
    let repos = value["repos"].as_array().expect("repos array");
    let vars = repos
        .iter()
        .find(|repo| repo["alias"] == "vars")
        .expect("vars repository");
    assert_eq!(vars["url"], "http://example.test/15.6/repo/");

    let plus = "https://example.test/plus/";
    let value = run_saku(&["--json", "--root", root_arg, "--plus-repo", plus, "repos"]);
    let repos = value["repos"].as_array().expect("repos array");
    let temporary = repos
        .iter()
        .find(|repo| repo["alias"] == "~plus-repo-1")
        .expect("temporary plus repository");
    assert_eq!(temporary["name"], plus);
    assert_eq!(temporary["url"], plus);
    assert_eq!(temporary["enabled"], true);
    assert_eq!(temporary["autorefresh"], true);
    assert!(
        !root
            .join("etc/zypp/repos.d")
            .read_dir()
            .unwrap()
            .any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("plus-repo")
            })
    );

    let value = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "--plus-repo",
        plus,
        "--repo",
        "~plus-repo-1",
        "repos",
    ]);
    let repos = value["repos"].as_array().expect("repos array");
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["alias"], "~plus-repo-1");

    let value = run_saku(&["--json", "--root", root_arg, "repos"]);
    assert!(
        !value["repos"]
            .as_array()
            .unwrap()
            .iter()
            .any(|repo| repo["alias"] == "~plus-repo-1")
    );

    cleanup(&root);
}

#[test]
fn real_unknown_from_repository_fails_early() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("from-unknown");
    let output = run_saku_raw(&[
        "--json",
        "--root",
        root.to_str().unwrap(),
        "install",
        "htop",
        "--from",
        "no-such-repo",
        "--dry-run",
    ]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no-such-repo"));

    cleanup(&root);
}

#[test]
fn real_addrepo_and_export_round_trip_in_chroot() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("addrepo");
    let repo_file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/gitea.repo");

    let added = run_saku(&[
        "--json",
        "--root",
        root.to_str().unwrap(),
        "addrepo",
        repo_file,
    ]);
    assert_eq!(added["repo"]["alias"], "gitea-imnyang");

    let exported = root.join("exported");
    let value = run_saku(&[
        "--json",
        "--root",
        root.to_str().unwrap(),
        "repos",
        "--export",
        exported.to_str().unwrap(),
    ]);
    assert_eq!(value["exported"], 3);

    let text = std::fs::read_to_string(root.join("exported.repo")).unwrap();
    assert!(text.contains("[gitea-imnyang]"));
    assert!(text.contains("[repo-oss]"));
    assert!(text.contains("gpgkey = https://git.mizuki.guru"));

    cleanup(&root);
}

#[test]
fn real_locks_round_trip_respects_chroot() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("locks");
    let prefix = ["--json", "--root", root.to_str().unwrap()];

    let added = run_saku(&[&prefix[..], &["addlock", "vim"]].concat());
    assert_eq!(added["added"], "vim");

    let locks = run_saku(&[&prefix[..], &["locks"]].concat());
    let entries = locks["locks"].as_array().expect("locks array");
    assert!(
        entries
            .iter()
            .any(|entry| entry.as_str() == Some("package:vim")),
        "expected 'package:vim' in {entries:?}"
    );

    let removed = run_saku(&[&prefix[..], &["removelock", "vim"]].concat());
    assert_eq!(removed["removed"], "vim");

    let locks = run_saku(&[&prefix[..], &["locks"]].concat());
    assert_eq!(
        locks["locks"].as_array().unwrap().len(),
        0,
        "lock file must live in the chroot, not the live system"
    );

    cleanup(&root);
}

#[test]
fn real_install_dry_run_resolves_real_plan() {
    if !real_enabled() {
        return skip_real();
    }

    let pkg = real_pkg();
    let value = run_saku(&["--json", "install", &pkg, "--dry-run"]);

    assert_eq!(value["dry_run"], true);
    assert!(value["result"].is_null(), "dry-run must not commit");
    assert!(value["plan"]["id"].is_string(), "plan must have an id");

    let actions = value["plan"]["actions"].as_array().expect("actions array");
    for action in actions {
        assert!(action["name"].is_string());
        assert!(action["repo"].is_string());
        assert!(action["kind"].is_string());
    }
    // When the package is not yet installed the solver must have planned an
    // install of exactly the requested package.
    if let Some(requested) = actions.iter().find(|action| action["requested"] == true) {
        assert_eq!(requested["name"], pkg);
        assert_eq!(requested["kind"], "install");
    }
}

#[test]
fn real_download_dry_run_reports_package_cache() {
    if !real_enabled() {
        return skip_real();
    }

    let pkg = real_pkg();
    let value = run_saku(&["--json", "download", &pkg, "--dry-run", "--no-refresh"]);
    assert_eq!(value["dry_run"], true);
    assert!(value["result"].is_null());
    let directory = value["directory"].as_str().expect("directory string");
    assert!(
        Path::new(directory).ends_with("zypp/packages"),
        "download must default to libzypp's package cache, got {directory}"
    );
    assert!(
        value["plan"]["actions"]
            .as_array()
            .expect("actions array")
            .iter()
            .any(|action| action["name"] == pkg),
        "{value}"
    );
}

#[test]
fn real_source_install_and_removeptf_ignore_unknown() {
    if !real_enabled() {
        return skip_real();
    }

    let source = run_saku(&[
        "--json",
        "--ignore-unknown",
        "source-install",
        "saku-no-such-source",
        "--dry-run",
        "--no-refresh",
    ]);
    assert_eq!(source["dry_run"], true);
    assert!(source["plan"]["actions"].as_array().unwrap().is_empty());
    assert!(
        source["plan"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning
                .as_str()
                .unwrap_or_default()
                .contains("saku-no-such-source")),
        "{source}"
    );

    let ptf = run_saku(&[
        "--json",
        "--ignore-unknown",
        "removeptf",
        "saku-no-such-ptf",
        "--dry-run",
        "--no-refresh",
    ]);
    assert_eq!(ptf["dry_run"], true);
    assert!(ptf["plan"]["actions"].as_array().unwrap().is_empty());
    assert!(
        ptf["plan"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning
                .as_str()
                .unwrap_or_default()
                .contains("saku-no-such-ptf")),
        "{ptf}"
    );
}

#[test]
fn real_search_finds_available_package() {
    if !real_enabled() {
        return skip_real();
    }

    let pkg = real_pkg();
    let value = run_saku(&["--json", "search", &pkg]);

    let packages = value["packages"].as_array().expect("packages array");
    let found = packages
        .iter()
        .find(|package| package["name"] == pkg)
        .unwrap_or_else(|| panic!("{pkg} not in search results"));
    assert!(found["version"].is_string());
    assert!(
        !found["repo"].as_str().unwrap_or_default().is_empty(),
        "available packages must name their repo"
    );
}

#[test]
fn real_installed_listing_reports_installed_versions() {
    if !real_enabled() {
        return skip_real();
    }

    let value = run_saku(&["--json", "packages", "--installed"]);
    let packages = value["packages"].as_array().expect("packages array");
    assert!(!packages.is_empty(), "live system must have packages");
    for package in packages {
        assert_eq!(
            package["version"], package["installed_version"],
            "installed listing must show the installed version: {package}"
        );
        assert!(
            !package["repo"].as_str().unwrap_or_default().is_empty(),
            "installed package must name a repository: {package}"
        );
    }
}

#[test]
fn real_updates_are_installable_candidates() {
    if !real_enabled() {
        return skip_real();
    }

    let value = run_saku(&["--json", "packages", "--updates"]);
    let packages = value["packages"].as_array().expect("packages array");
    for package in packages {
        assert!(package["installed_version"].is_string(), "{package}");
        assert_ne!(
            package["version"], package["installed_version"],
            "update must differ from installed version: {package}"
        );
        assert!(
            !package["repo"].as_str().unwrap_or_default().is_empty(),
            "update must name its repository: {package}"
        );
    }
}

#[test]
fn real_installed_search_and_batched_info() {
    if !real_enabled() {
        return skip_real();
    }

    let value = run_saku(&["--json", "search", "bash", "--installed-only"]);
    let packages = value["packages"].as_array().expect("packages array");
    assert!(!packages.is_empty(), "bash is part of a live system");
    assert!(
        packages
            .iter()
            .all(|package| package["installed_version"].is_string())
    );

    let value = run_saku(&["--json", "info", "bash", "rpm"]);
    let names: Vec<&str> = value["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .map(|package| package["name"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(names, ["bash", "rpm"]);
}

#[test]
fn real_locales_all_lists_available_locales() {
    if !real_enabled() {
        return skip_real();
    }

    let value = run_saku(&["--json", "locales", "-a"]);
    let locales = value["locales"].as_array().expect("locales array");
    assert!(
        !locales.is_empty(),
        "refreshed repositories must advertise at least one locale"
    );

    let mut previous: Option<&str> = None;
    for locale in locales {
        let code = locale["code"]
            .as_str()
            .unwrap_or_else(|| panic!("locale code must be a string: {locale}"));
        assert!(!code.is_empty(), "locale code must not be empty: {locale}");
        assert!(
            locale["requested"].is_boolean(),
            "locale row must carry a requested flag: {locale}"
        );
        let packages = locale["packages"].as_array().expect("packages array");
        assert!(
            packages.is_empty(),
            "`locales -a` without -p must not populate packages: {locale}"
        );
        if let Some(previous) = previous {
            assert!(
                previous < code,
                "locales must be sorted and unique: {previous} >= {code}"
            );
        }
        previous = Some(code);
    }
}

#[test]
fn real_locales_packages_batched_query() {
    if !real_enabled() {
        return skip_real();
    }

    let value = run_saku(&["--json", "locales", "-p", "en", "en_US"]);
    let locales = value["locales"].as_array().expect("locales array");
    let codes: Vec<&str> = locales
        .iter()
        .map(|locale| {
            locale["code"]
                .as_str()
                .unwrap_or_else(|| panic!("locale code must be a string: {locale}"))
        })
        .collect();
    assert_eq!(
        codes,
        ["en", "en_US"],
        "must return exactly the requested locale rows: {value}"
    );

    let mut any_packages = false;
    for locale in locales {
        assert!(
            locale["requested"].is_boolean(),
            "locale row must carry a requested flag: {locale}"
        );
        let packages = locale["packages"].as_array().expect("packages array");
        any_packages |= !packages.is_empty();

        // The CLI projects the backend's package entries to sorted, unique names.
        let mut previous: Option<&str> = None;
        for package in packages {
            let name = package
                .as_str()
                .unwrap_or_else(|| panic!("locale package must be a package name: {package}"));
            assert!(!name.is_empty(), "package name must not be empty");
            if let Some(previous) = previous {
                assert!(
                    previous < name,
                    "locale packages must be sorted and unique: {previous} >= {name}"
                );
            }
            previous = Some(name);
        }
    }
    assert!(
        any_packages,
        "expected at least one requested locale to list packages: {value}"
    );
}

#[test]
fn real_dup_dry_run_shape() {
    if !real_enabled() {
        return skip_real();
    }

    let value = run_saku(&["--json", "dup", "--dry-run"]);
    assert_eq!(value["dry_run"], true);
    assert!(value["result"].is_null());
    assert!(value["plan"]["actions"].is_array());
}

#[test]
fn real_dry_run_never_commits_even_without_yes() {
    if !real_enabled() {
        return skip_real();
    }

    // Regression guard: a dry-run must be a no-op on the system even though
    // resolve() ran for real. Compare installed set before/after.
    let pkg = real_pkg();
    let before = run_saku(&["--json", "packages", "--installed"]);
    let _ = run_saku(&["--json", "install", &pkg, "--dry-run"]);
    let after = run_saku(&["--json", "packages", "--installed"]);

    assert_eq!(
        before["packages"].as_array().map(Vec::len),
        after["packages"].as_array().map(Vec::len),
        "dry-run must not change installed package count"
    );
}

#[test]
fn real_export_refuses_overwrite_in_chroot() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("export-clash");
    let target = root.join("clash.repo");
    std::fs::write(&target, b"existing").unwrap();

    let output = run_saku_raw(&[
        "--json",
        "--root",
        root.to_str().unwrap(),
        "repos",
        "--export",
        target.to_str().unwrap(),
    ]);
    assert!(
        !output.status.success(),
        "export must refuse to overwrite\nstdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "existing",
        "previous export must stay untouched"
    );

    cleanup(&root);
}

/// Writes `size` bytes to `<root>/var/cache/zypp/<relative>`.
fn cache_file(root: &Path, relative: &str, size: usize) -> PathBuf {
    let path = root.join("var/cache/zypp").join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, vec![0u8; size]).unwrap();
    path
}

fn freed_bytes(root: &Path, args: &[&str]) -> u64 {
    let mut full = vec!["--json", "--root", root.to_str().unwrap(), "clean"];
    full.extend_from_slice(args);
    run_saku(&full)["clean"]["freed_bytes"].as_u64().unwrap()
}

#[test]
fn real_clean_removes_what_each_option_selects() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("clean");
    let seed = |root: &Path| {
        [
            cache_file(root, "packages/repo-oss/x86_64/a.rpm", 1000),
            cache_file(root, "packages/repo-oss/.preload/b.rpm", 200),
            cache_file(root, "packages/repo-update/c.rpm", 30),
            cache_file(root, "solv/repo-oss/solv", 4000),
            cache_file(root, "raw/repo-oss/repomd.xml", 50000),
        ]
    };
    let [pkg, preload, other_pkg, solv, raw] = seed(&root);
    // A symlink must be neither followed nor counted.
    let outside = root.join("outside");
    std::fs::write(&outside, vec![0u8; 7777]).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("var/cache/zypp/packages/repo-oss/link"))
        .unwrap();

    // Packages of the named repository only, `.preload` included.
    assert_eq!(freed_bytes(&root, &["repo-oss"]), 1200);
    assert!(!pkg.exists() && !preload.exists());
    assert!(other_pkg.exists() && solv.exists() && raw.exists());
    assert!(outside.exists(), "the symlink target must survive");

    // Packages of all repositories by default.
    assert_eq!(freed_bytes(&root, &[]), 30);
    assert!(!other_pkg.exists());

    // -m: the parsed cache only.
    seed(&root);
    assert_eq!(freed_bytes(&root, &["-m"]), 4000);
    assert!(!solv.exists() && pkg.exists() && raw.exists());

    // -M: the raw cache only.
    seed(&root);
    assert_eq!(freed_bytes(&root, &["-M", "repo-oss"]), 50000);
    assert!(!raw.exists() && pkg.exists() && solv.exists());

    // -a and -m -M: everything.
    seed(&root);
    assert_eq!(freed_bytes(&root, &["-a"]), 1230 + 4000 + 50000);
    assert!(!pkg.exists() && !solv.exists() && !raw.exists());
    seed(&root);
    assert_eq!(freed_bytes(&root, &["-m", "-M"]), 1230 + 4000 + 50000);

    // Nothing left, and a missing cache directory is fine.
    assert_eq!(freed_bytes(&root, &[]), 0);

    cleanup(&root);
}

#[test]
fn real_clean_unknown_repository_fails() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("clean-unknown");
    let output = run_saku_raw(&["--root", root.to_str().unwrap(), "clean", "no-such-repo"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no-such-repo"));

    cleanup(&root);
}

#[test]
fn real_clean_reports_a_cache_it_cannot_remove() {
    use std::os::unix::fs::PermissionsExt;

    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("clean-denied");
    let file = cache_file(&root, "packages/repo-oss/a.rpm", 10);
    let dir = file.parent().unwrap();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();

    let output = run_saku_raw(&["--root", root.to_str().unwrap(), "clean"]);
    let denied = !output.status.success();
    // Root ignores directory permissions and may have removed the whole
    // repository cache directory along with the file.
    if dir.exists() {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Root ignores directory permissions, so only a normal user can see this.
    if !is_root() {
        assert!(denied, "a failed removal must not be reported as success");
        assert!(String::from_utf8_lossy(&output.stderr).contains("cannot remove"));
        assert!(file.exists());
    }

    cleanup(&root);
}

fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .is_ok_and(|output| output.stdout == b"0\n")
}

/// The bundled dummy rpm (tests/fixtures/rpms) used to exercise local rpm
/// installs offline. Its package must stay out of the configured repositories
/// and installed set for the assertions below to hold.
fn local_rpm_fixture() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/rpms/saku-fixture-1.0-1.noarch.rpm"
    ))
}

/// Returns the local rpm fixture, or `None` after printing a clear skip
/// message when it has not been built yet.
fn local_rpm_fixture_or_skip(test: &str) -> Option<PathBuf> {
    let rpm = local_rpm_fixture();
    if rpm.is_file() {
        return Some(rpm);
    }
    eprintln!(
        "skipped {test}: fixture rpm not found at {}; build it with \
         tests/fixtures/build-fixture-rpm.sh (requires rpm-build)",
        rpm.display()
    );
    None
}

/// Returns the two fixture source RPMs, or `None` after printing a clear skip
/// message when they have not been built yet.
fn source_rpm_fixtures_or_skip(test: &str) -> Option<(PathBuf, PathBuf)> {
    let directory = local_rpm_fixture().parent().unwrap().to_path_buf();
    let first = directory.join("saku-fixture-1.0-1.src.rpm");
    let extra = directory.join("saku-fixture-extra-2.0-1.src.rpm");
    if first.is_file() && extra.is_file() {
        return Some((first, extra));
    }
    eprintln!(
        "skipped {test}: source fixture rpms not found in {}; build them with \
         tests/fixtures/build-fixture-rpm.sh (requires rpm-build)",
        directory.display()
    );
    None
}

#[test]
fn real_local_rpm_dry_run_resolves_staged_plan() {
    if !real_enabled() {
        return skip_real();
    }
    let Some(rpm) = local_rpm_fixture_or_skip("real_local_rpm_dry_run_resolves_staged_plan") else {
        return;
    };
    assert!(!saku_fixture_installed(), "fixture must not be installed");

    let value = run_saku(&["--json", "install", "--dry-run", rpm.to_str().unwrap()]);

    assert!(value["result"].is_null(), "dry-run must not commit");
    let actions = value["plan"]["actions"].as_array().expect("actions array");
    let action = actions
        .iter()
        .find(|action| action["requested"] == true)
        .unwrap_or_else(|| panic!("local rpm not in plan: {actions:?}"));
    assert_eq!(action["name"], "saku-fixture");
    assert_eq!(action["kind"], "install");
    assert_eq!(
        action["repo"], "_tmpRPMcache_",
        "the plan must install from the staged local rpm"
    );
}

#[test]
fn real_remote_rpm_dry_run_resolves_staged_plan() {
    if !real_enabled() {
        return skip_real();
    }
    let Some(rpm) = local_rpm_fixture_or_skip("real_remote_rpm_dry_run_resolves_staged_plan")
    else {
        return;
    };
    assert!(!saku_fixture_installed(), "fixture must not be installed");

    let filename = rpm.file_name().unwrap().to_str().unwrap();
    let server = TestFileServer::start(filename, std::fs::read(&rpm).unwrap());
    let url = server.url(filename);
    let value = run_saku(&["--json", "install", "--dry-run", &url]);

    assert!(value["result"].is_null(), "dry-run must not commit");
    let actions = value["plan"]["actions"].as_array().expect("actions array");
    let action = actions
        .iter()
        .find(|action| action["requested"] == true)
        .unwrap_or_else(|| panic!("remote rpm not in plan: {actions:?}"));
    assert_eq!(action["name"], "saku-fixture");
    assert_eq!(action["kind"], "install");
    assert_eq!(
        action["repo"], "_tmpRPMcache_",
        "the plan must install from the staged remote rpm"
    );
}

#[test]
fn real_file_url_rpm_dry_run_resolves_staged_plan() {
    if !real_enabled() {
        return skip_real();
    }
    let Some(rpm) = local_rpm_fixture_or_skip("real_file_url_rpm_dry_run_resolves_staged_plan")
    else {
        return;
    };
    assert!(!saku_fixture_installed(), "fixture must not be installed");

    let url = format!("file://{}", rpm.display());
    let value = run_saku(&["--json", "install", "--dry-run", &url]);

    assert!(value["result"].is_null(), "dry-run must not commit");
    let actions = value["plan"]["actions"].as_array().expect("actions array");
    let action = actions
        .iter()
        .find(|action| action["requested"] == true)
        .unwrap_or_else(|| panic!("file URL rpm not in plan: {actions:?}"));
    assert_eq!(action["name"], "saku-fixture");
    assert_eq!(action["repo"], "_tmpRPMcache_");
}

#[test]
fn real_local_source_rpm_dry_run_resolves_staged_plan() {
    if !real_enabled() {
        return skip_real();
    }
    let Some((source, _)) =
        source_rpm_fixtures_or_skip("real_local_source_rpm_dry_run_resolves_staged_plan")
    else {
        return;
    };

    let value = run_saku(&[
        "--json",
        "--no-refresh",
        "source-install",
        "--dry-run",
        "--no-build-deps",
        source.to_str().unwrap(),
    ]);

    assert!(value["result"].is_null(), "dry-run must not commit");
    let actions = value["plan"]["actions"].as_array().expect("actions array");
    let action = actions
        .iter()
        .find(|action| action["requested"] == true)
        .unwrap_or_else(|| panic!("local source rpm not in plan: {actions:?}"));
    assert_eq!(action["name"], "saku-fixture");
    assert_eq!(action["kind"], "install");
    assert_eq!(
        action["repo"], "_tmpRPMcache_",
        "the plan must install from the staged local source rpm"
    );
}

#[test]
fn real_remote_source_rpm_dry_run_resolves_staged_plan() {
    if !real_enabled() {
        return skip_real();
    }
    let Some((source, _)) =
        source_rpm_fixtures_or_skip("real_remote_source_rpm_dry_run_resolves_staged_plan")
    else {
        return;
    };
    let filename = source.file_name().unwrap().to_str().unwrap();
    let server = TestFileServer::start(filename, std::fs::read(&source).unwrap());
    let url = server.url(filename);

    let value = run_saku(&[
        "--json",
        "--no-refresh",
        "source-install",
        "--dry-run",
        "--no-build-deps",
        &url,
    ]);

    assert!(value["result"].is_null(), "dry-run must not commit");
    let actions = value["plan"]["actions"].as_array().expect("actions array");
    let action = actions
        .iter()
        .find(|action| action["requested"] == true)
        .unwrap_or_else(|| panic!("remote source rpm not in plan: {actions:?}"));
    assert_eq!(action["name"], "saku-fixture");
    assert_eq!(action["repo"], "_tmpRPMcache_");
}

#[test]
fn real_source_install_wildcard_selects_all_matching_sources() {
    if !real_enabled() {
        return skip_real();
    }
    let Some((_, _)) =
        source_rpm_fixtures_or_skip("real_source_install_wildcard_selects_all_matching_sources")
    else {
        return;
    };
    let root = chroot("source-wildcard");
    for fixture in ["repo-oss.repo", "repo-update.repo"] {
        std::fs::remove_file(root.join("etc/zypp/repos.d").join(fixture)).unwrap();
    }
    let fixtures_dir = local_rpm_fixture().parent().unwrap().to_path_buf();
    std::fs::write(
        root.join("etc/zypp/repos.d/src-fixtures.repo"),
        format!(
            "[src-fixtures]\n\
             name=Source Fixtures\n\
             baseurl=file://{}/\n\
             enabled=1\n\
             gpgcheck=0\n\
             autorefresh=0\n",
            fixtures_dir.display()
        ),
    )
    .unwrap();
    let root_arg = root.to_str().unwrap();

    let value = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "--no-refresh",
        "source-install",
        "--dry-run",
        "--no-build-deps",
        "saku-fixture*",
    ]);
    let actions = value["plan"]["actions"].as_array().expect("actions array");
    let names: Vec<&str> = actions
        .iter()
        .filter(|action| action["requested"] == true)
        .map(|action| action["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"saku-fixture"), "{actions:?}");
    assert!(names.contains(&"saku-fixture-extra"), "{actions:?}");
    assert_eq!(names.len(), 2, "{actions:?}");

    // removeptf accepts the install options and --from resolves in the chroot.
    let ptf = run_saku(&[
        "--json",
        "--ignore-unknown",
        "--root",
        root_arg,
        "--no-refresh",
        "removeptf",
        "--dry-run",
        "--from",
        "src-fixtures",
        "--force",
        "--oldpackage",
        "--force-resolution",
        "--replacefiles",
        "--allow-vendor-change",
        "--allow-unsigned-rpm",
        "saku-no-such-ptf",
    ]);
    assert!(ptf["plan"]["actions"].as_array().unwrap().is_empty());
    assert!(
        ptf["plan"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning
                .as_str()
                .unwrap_or_default()
                .contains("saku-no-such-ptf")),
        "{ptf}"
    );

    cleanup(&root);
}

#[test]
fn real_remote_rpm_missing_file_fails_cleanly() {
    if !real_enabled() {
        return skip_real();
    }
    let server = TestFileServer::start("present.rpm", b"not fetched".to_vec());
    let url = server.url("missing.rpm");
    let output = run_saku_raw(&["--json", "install", "--dry-run", &url]);

    assert!(
        !output.status.success(),
        "installing a missing remote rpm must fail"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to download"),
        "must report the download failure, got: {stderr}"
    );
    assert!(
        stderr.contains(&url),
        "must mention the failing URL, got: {stderr}"
    );
}

#[test]
fn real_local_rpm_missing_file_fails_cleanly() {
    if !real_enabled() {
        return skip_real();
    }

    let output = run_saku_raw(&["--json", "install", "--dry-run", "./nonexistent.rpm"]);
    assert!(
        !output.status.success(),
        "installing a missing rpm must fail"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("rpm file not found"),
        "must report the missing file, got: {stderr}"
    );
}

#[test]
fn real_local_rpm_bad_header_fails_cleanly() {
    if !real_enabled() {
        return skip_real();
    }

    let fake = std::env::temp_dir().join(format!("saku-fake-{}.rpm", std::process::id()));
    std::fs::write(&fake, b"this is not an rpm").unwrap();

    let output = run_saku_raw(&["--json", "install", "--dry-run", fake.to_str().unwrap()]);
    assert!(
        !output.status.success(),
        "installing a non-rpm must fail\nstdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot read rpm header"),
        "must report the bad header, got: {stderr}"
    );

    std::fs::remove_file(&fake).unwrap();
}

fn saku_fixture_installed() -> bool {
    let installed = run_saku(&["--json", "packages", "--installed"]);
    installed["packages"]
        .as_array()
        .map(|packages| {
            packages
                .iter()
                .any(|package| package["name"] == "saku-fixture")
        })
        .unwrap_or(false)
}

#[test]
fn real_empty_chroot_reports_no_repositories() {
    if !real_enabled() {
        return skip_real();
    }

    let root = std::env::temp_dir().join(format!("saku-real-norepos-{}", std::process::id()));
    std::fs::create_dir_all(root.join("etc/zypp/repos.d")).unwrap();
    let root_arg = root.to_str().unwrap();

    let listed = run_saku_raw(&["--json", "--root", root_arg, "repos"]);
    assert_eq!(
        listed.status.code(),
        Some(6),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&listed.stdout),
        String::from_utf8_lossy(&listed.stderr)
    );
    let value: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(value["repos"].as_array().unwrap().is_empty());

    let refreshed = run_saku_raw(&["--json", "--root", root_arg, "refresh"]);
    assert_eq!(
        refreshed.status.code(),
        Some(6),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&refreshed.stdout),
        String::from_utf8_lossy(&refreshed.stderr)
    );

    cleanup(&root);
}

#[test]
fn real_duplicate_repository_reports_libzypp_error() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("duplicate-repo");
    let output = run_saku_raw(&[
        "--json",
        "--root",
        root.to_str().unwrap(),
        "addrepo",
        "https://example.test/repo/",
        "repo-oss",
    ]);
    assert_eq!(
        output.status.code(),
        Some(4),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    cleanup(&root);
}

#[test]
fn real_unknown_capability_and_empty_search_exit_104() {
    if !real_enabled() {
        return skip_real();
    }

    let package = "saku-no-such-package-xyz";
    let info = run_saku_raw(&["--json", "info", package]);
    assert_eq!(
        info.status.code(),
        Some(104),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&info.stdout),
        String::from_utf8_lossy(&info.stderr)
    );
    assert!(
        String::from_utf8_lossy(&info.stderr).contains(package),
        "stderr: {}",
        String::from_utf8_lossy(&info.stderr)
    );

    let search = run_saku_raw(&["--json", "search", package]);
    assert_eq!(
        search.status.code(),
        Some(104),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&search.stdout),
        String::from_utf8_lossy(&search.stderr)
    );
    let value: Value = serde_json::from_slice(&search.stdout).unwrap();
    assert!(value["packages"].as_array().unwrap().is_empty());

    let ignored = run_saku_raw(&["--ignore-unknown", "--json", "search", package]);
    assert!(
        ignored.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ignored.stdout),
        String::from_utf8_lossy(&ignored.stderr)
    );
}

#[test]
fn real_plus_repo_ignored_by_refresh_and_clean() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("plus-repo-ignored");
    let root_arg = root.to_str().unwrap();
    let plus = "https://example.invalid/plus/";

    let clean = run_saku_raw(&["--json", "--root", root_arg, "--plus-repo", plus, "clean"]);
    assert!(
        clean.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&clean.stdout),
        String::from_utf8_lossy(&clean.stderr)
    );

    let refresh = run_saku_raw(&["--json", "--root", root_arg, "--plus-repo", plus, "refresh"]);
    assert!(
        !String::from_utf8_lossy(&refresh.stdout).contains("~plus-repo-1")
            && !String::from_utf8_lossy(&refresh.stderr).contains("~plus-repo-1"),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&refresh.stdout),
        String::from_utf8_lossy(&refresh.stderr)
    );

    cleanup(&root);
}

#[test]
fn real_modifyservice_legacy_short_flags() {
    if !real_enabled() {
        return skip_real();
    }

    let root = chroot("ms-short-flags");
    let root_arg = root.to_str().unwrap();
    let svc_dir = root.join("svc-source");
    std::fs::create_dir_all(&svc_dir).unwrap();
    let svc_uri = format!("dir://{}", svc_dir.display());

    let added = run_saku_raw(&[
        "--json",
        "--root",
        root_arg,
        "addservice",
        &svc_uri,
        "test-svc",
    ]);
    assert!(
        added.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&added.stdout),
        String::from_utf8_lossy(&added.stderr)
    );

    let disabled = run_saku(&["--json", "--root", root_arg, "ms", "-R", "-l", "test-svc"]);
    let svc = disabled["services"]
        .as_array()
        .and_then(|arr| arr.first())
        .expect("modified service");
    assert_eq!(svc["autorefresh"], false);

    let enabled = run_saku(&[
        "--json",
        "--root",
        root_arg,
        "modifyservice",
        "-r",
        "test-svc",
    ]);
    let svc = enabled["services"]
        .as_array()
        .and_then(|arr| arr.first())
        .expect("modified service");
    assert_eq!(svc["autorefresh"], true);

    cleanup(&root);
}
