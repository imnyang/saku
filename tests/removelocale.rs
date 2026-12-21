//! Locale package removal coverage for the mock backend.

#![cfg(feature = "mock")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

const REPOS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn temp_path(kind: &str, name: &str) -> PathBuf {
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "saku-removelocale-{kind}-{name}-{}-{sequence}",
        std::process::id()
    ))
}

fn temp_state(name: &str) -> PathBuf {
    let path = temp_path("state", name);
    let _ = std::fs::remove_file(&path);
    path
}

fn temp_root(name: &str) -> PathBuf {
    let path = temp_path("root", name);
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn write_locales(root: &Path, content: &str) {
    let file = root.join("var/lib/zypp/RequestedLocales");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, content).unwrap();
}

fn locale_file(root: &Path) -> String {
    std::fs::read_to_string(root.join("var/lib/zypp/RequestedLocales")).unwrap_or_default()
}

fn run_saku_env(args: &[&str], state: Option<&Path>, envs: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_saku"));
    command.args(args).env("SAKU_REPOS_DIR", REPOS_DIR);
    if let Some(state) = state {
        command.env("SAKU_MOCK_STATE", state);
    }
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("failed to run saku")
}

fn run_json(args: &[&str], state: Option<&Path>, envs: &[(&str, &str)]) -> Value {
    let output = run_saku_env(args, state, envs);
    assert!(
        output.status.success(),
        "saku {:?} failed\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON from saku {:?}: {}\nstdout: {}",
            args,
            err,
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn installed_names(value: &Value) -> Vec<String> {
    let mut names: Vec<String> = value["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .map(|package| package["name"].as_str().expect("package name").to_string())
        .collect();
    names.sort();
    names
}

#[cfg(unix)]
fn run_saku_pty(args: &[&str], input: &str, envs: &[(&str, &str)]) -> (bool, String) {
    use std::os::fd::FromRawFd;

    let mut master = -1;
    let mut slave = -1;
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());

    let stdin_fd = unsafe { libc::dup(slave) };
    let stdout_fd = unsafe { libc::dup(slave) };
    let stderr_fd = unsafe { libc::dup(slave) };
    assert!(stdin_fd >= 0 && stdout_fd >= 0 && stderr_fd >= 0);

    let mut command = Command::new(env!("CARGO_BIN_EXE_saku"));
    command
        .args(args)
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .stdin(unsafe { Stdio::from_raw_fd(stdin_fd) })
        .stdout(unsafe { Stdio::from_raw_fd(stdout_fd) })
        .stderr(unsafe { Stdio::from_raw_fd(stderr_fd) });
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("failed to spawn saku");
    drop(command);
    unsafe { libc::close(slave) };

    let mut output = Vec::new();
    let mut buffer = [0u8; 4096];
    let mut answered = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            unsafe { libc::close(master) };
            panic!(
                "timed out waiting for pty command; output: {}",
                String::from_utf8_lossy(&output)
            );
        }
        let mut pollfd = libc::pollfd {
            fd: master,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pollfd, 1, 100) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            panic!("poll pty failed: {err}");
        }
        if ready == 0 || pollfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
            continue;
        }
        let read = unsafe { libc::read(master, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read > 0 {
            output.extend_from_slice(&buffer[..read as usize]);
            if !answered && String::from_utf8_lossy(&output).contains("[y/N]") {
                let mut remaining = input.as_bytes();
                while !remaining.is_empty() {
                    let written =
                        unsafe { libc::write(master, remaining.as_ptr().cast(), remaining.len()) };
                    if written > 0 {
                        remaining = &remaining[written as usize..];
                    } else {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        panic!("write pty failed: {err}");
                    }
                }
                answered = true;
            }
        } else if read == 0 {
            break;
        } else {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
    }
    let status = child.wait().expect("failed to wait for saku");
    unsafe { libc::close(master) };
    assert!(
        answered,
        "command never displayed a confirmation prompt; output: {}",
        String::from_utf8_lossy(&output)
    );
    (
        status.success(),
        String::from_utf8_lossy(&output).into_owned(),
    )
}

#[test]
fn no_packages_updates_only_requested_locales() {
    let root = temp_root("no-packages");
    let root_arg = root.to_str().unwrap();
    write_locales(&root, "de\nfr\n");
    let state = temp_state("no-packages");
    let envs = [("SAKU_MOCK_LOCALE_PACKAGE_MAP", "de=vim+libzypp;fr=libzypp")];

    let value = run_json(
        &[
            "--json",
            "--root",
            root_arg,
            "removelocale",
            "de",
            "--no-packages",
            "--no-refresh",
        ],
        Some(&state),
        &envs,
    );
    assert_eq!(value["removed"], serde_json::json!(["de"]));
    assert_eq!(value["locales"], serde_json::json!(["fr"]));
    assert_eq!(locale_file(&root), "fr\n");

    let installed = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
        &envs,
    ));
    assert!(installed.contains(&"vim".to_string()));
    assert!(installed.contains(&"libzypp".to_string()));

    // Clearing the last requested locale removes the file contents.
    let value = run_json(
        &[
            "--json",
            "--root",
            root_arg,
            "rloc",
            "fr",
            "--no-packages",
            "--no-refresh",
        ],
        Some(&state),
        &envs,
    );
    assert_eq!(value["removed"], serde_json::json!(["fr"]));
    assert_eq!(value["locales"], serde_json::json!([]));
    assert_eq!(locale_file(&root), "");

    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn removal_without_locale_packages_preserves_json_and_human_output() {
    let root = temp_root("no-locale-packages");
    let root_arg = root.to_str().unwrap();
    write_locales(&root, "de\nfr\n");

    let value = run_json(
        &[
            "--json",
            "--root",
            root_arg,
            "removelocale",
            "de",
            "--yes",
            "--no-refresh",
        ],
        None,
        &[],
    );
    assert_eq!(value["removed"], serde_json::json!(["de"]));
    assert_eq!(value["locales"], serde_json::json!(["fr"]));
    assert_eq!(locale_file(&root), "fr\n");

    let output = run_saku_env(
        &[
            "--root",
            root_arg,
            "removelocale",
            "fr",
            "--yes",
            "--no-refresh",
        ],
        None,
        &[],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Removed locale(s): fr"), "stdout: {stdout}");
    assert_eq!(locale_file(&root), "");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn plans_and_commits_locale_package_removal() {
    let root = temp_root("commit");
    let root_arg = root.to_str().unwrap();
    write_locales(&root, "de\nfr\n");
    let state = temp_state("commit");
    let envs = [("SAKU_MOCK_LOCALE_PACKAGE_MAP", "de=vim+libzypp;fr=libzypp")];

    let value = run_json(
        &[
            "--json",
            "--root",
            root_arg,
            "removelocale",
            "de",
            "--yes",
            "--no-refresh",
        ],
        Some(&state),
        &envs,
    );
    assert_eq!(value["dry_run"], false);
    assert_eq!(value["result"]["actions"], 1);
    let actions = value["plan"]["actions"].as_array().unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0]["name"], "vim");
    assert_eq!(actions[0]["kind"], "remove");
    assert_eq!(locale_file(&root), "fr\n");

    let installed = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
        &envs,
    ));
    assert!(!installed.contains(&"vim".to_string()));
    assert!(installed.contains(&"libzypp".to_string()));

    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn locale_fallbacks_keep_needed_packages_and_remove_orphaned_ones() {
    let root = temp_root("fallbacks");
    let root_arg = root.to_str().unwrap();
    write_locales(&root, "de_DE\nfr\n");
    let state = temp_state("fallbacks");
    let envs = [(
        "SAKU_MOCK_LOCALE_PACKAGE_MAP",
        "de_DE=vim;de=zypper;en=libzypp;fr=kernel-default",
    )];

    // `fr` still needs the `en` fallback, so `libzypp` stays even though
    // `de_DE` is removed along with its `de` fallback.
    let value = run_json(
        &[
            "--json",
            "--root",
            root_arg,
            "removelocale",
            "de_DE",
            "--yes",
            "--no-refresh",
        ],
        Some(&state),
        &envs,
    );
    let names: Vec<&str> = value["plan"]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|action| action["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["vim", "zypper"]);
    assert_eq!(locale_file(&root), "fr\n");

    // Removing the last locale also drops its `en` fallback packages.
    write_locales(&root, "de\n");
    let state = temp_state("fallbacks-en");
    let value = run_json(
        &[
            "--json",
            "--root",
            root_arg,
            "removelocale",
            "de",
            "--yes",
            "--no-refresh",
        ],
        Some(&state),
        &[(
            "SAKU_MOCK_LOCALE_PACKAGE_MAP",
            "de=vim;en=libzypp;fr=kernel-default",
        )],
    );
    let mut names: Vec<&str> = value["plan"]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|action| action["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["libzypp", "vim"]);
    assert_eq!(locale_file(&root), "");

    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn dry_run_plans_removal_without_changing_locales_or_packages() {
    let root = temp_root("dry-run");
    let root_arg = root.to_str().unwrap();
    write_locales(&root, "de\nfr\n");
    let state = temp_state("dry-run");
    let envs = [("SAKU_MOCK_LOCALE_PACKAGE_MAP", "de=vim;fr=libzypp")];

    let value = run_json(
        &[
            "--json",
            "--root",
            root_arg,
            "removelocale",
            "de",
            "--dry-run",
            "--no-refresh",
        ],
        Some(&state),
        &envs,
    );
    assert_eq!(value["dry_run"], true);
    assert!(value["result"].is_null());
    assert_eq!(value["plan"]["actions"][0]["name"], "vim");
    assert_eq!(locale_file(&root), "de\nfr\n");

    let installed = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
        &envs,
    ));
    assert!(installed.contains(&"vim".to_string()));

    // `--no-packages` honors dry-run as well.
    let value = run_json(
        &[
            "--json",
            "--root",
            root_arg,
            "removelocale",
            "de",
            "--no-packages",
            "--dry-run",
            "--no-refresh",
        ],
        Some(&state),
        &envs,
    );
    assert_eq!(value["removed"], serde_json::json!(["de"]));
    assert_eq!(locale_file(&root), "de\nfr\n");

    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn aborted_or_failed_removal_keeps_locales_unchanged() {
    let root = temp_root("abort");
    let root_arg = root.to_str().unwrap();
    write_locales(&root, "de\nfr\n");
    let state = temp_state("abort");
    let envs = [("SAKU_MOCK_LOCALE_PACKAGE_MAP", "de=vim;fr=libzypp")];

    // JSON mode refuses to commit without --yes.
    let refused = run_saku_env(
        &[
            "--json",
            "--root",
            root_arg,
            "removelocale",
            "de",
            "--no-refresh",
        ],
        Some(&state),
        &envs,
    );
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("without --yes"),
        "stderr: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(locale_file(&root), "de\nfr\n");

    // A failed package commit must not persist the locale removal.
    let failed = run_saku_env(
        &[
            "--json",
            "--root",
            root_arg,
            "removelocale",
            "de",
            "--yes",
            "--no-refresh",
        ],
        Some(&state),
        &[
            ("SAKU_MOCK_LOCALE_PACKAGE_MAP", "de=vim;fr=libzypp"),
            ("SAKU_MOCK_FAIL_COMMIT", "1"),
        ],
    );
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("mock commit failure"),
        "stderr: {}",
        String::from_utf8_lossy(&failed.stderr)
    );
    assert_eq!(locale_file(&root), "de\nfr\n");

    #[cfg(unix)]
    {
        // Declining the interactive transaction prompt aborts before persisting.
        let state_arg = state.to_str().unwrap();
        let (pty_success, pty_output) = run_saku_pty(
            &["--root", root_arg, "removelocale", "de", "--no-refresh"],
            "n\n",
            &[
                ("SAKU_MOCK_STATE", state_arg),
                ("SAKU_MOCK_LOCALE_PACKAGE_MAP", "de=vim;fr=libzypp"),
            ],
        );
        assert!(pty_success, "pty output: {pty_output}");
        assert!(pty_output.contains("Aborted."), "pty output: {pty_output}");
        assert_eq!(locale_file(&root), "de\nfr\n");
    }

    let installed = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
        &envs,
    ));
    assert!(installed.contains(&"vim".to_string()));

    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn human_output_removes_old_warning() {
    let root = temp_root("human");
    let root_arg = root.to_str().unwrap();
    write_locales(&root, "de\nfr\n");
    let state = temp_state("human");
    let envs = [("SAKU_MOCK_LOCALE_PACKAGE_MAP", "de=vim;fr=libzypp")];

    let output = run_saku_env(
        &[
            "--root",
            root_arg,
            "removelocale",
            "de",
            "--yes",
            "--no-refresh",
        ],
        Some(&state),
        &envs,
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("Transaction plan:"), "stdout: {stdout}");
    assert!(stdout.contains("Removed locale(s): de"), "stdout: {stdout}");
    assert!(
        !stderr.contains("locale packages are not removed automatically"),
        "stderr: {stderr}"
    );
    assert!(!stderr.contains("left unchanged"), "stderr: {stderr}");
    assert_eq!(locale_file(&root), "fr\n");

    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_dir_all(&root);
}
