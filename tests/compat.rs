//! Additional mock-backend CLI compatibility tests.
//!
//! Complements `tests/cli.rs` with coverage for global output flags, shell
//! error handling, locale/service edge cases, and transaction commands whose
//! commit paths were not exercised there.

#![cfg(feature = "mock")]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

const REPOS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn temp_path(kind: &str, name: &str) -> PathBuf {
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "saku-compat-{kind}-{name}-{}-{sequence}",
        std::process::id()
    ))
}

fn temp_state(name: &str) -> PathBuf {
    let path = temp_path("state", name);
    let _ = std::fs::remove_file(&path);
    path
}

fn temp_dir(name: &str) -> PathBuf {
    let path = temp_path("dir", name);
    let _ = std::fs::remove_dir_all(&path);
    path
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

fn run_saku(args: &[&str], state: Option<&Path>) -> Output {
    run_saku_env(args, state, &[])
}

fn run_json(args: &[&str], state: Option<&Path>) -> Value {
    let output = run_saku(args, state);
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

fn run_json_with_code(args: &[&str], state: Option<&Path>, code: i32) -> Value {
    let output = run_saku(args, state);
    assert_eq!(
        output.status.code(),
        Some(code),
        "saku {args:?} exited with {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON from saku {args:?}: {err}\nstdout: {}",
            String::from_utf8_lossy(&output.stdout),
        )
    })
}

fn run_shell_stdin(args: &[&str], input: &str, state: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_saku"));
    command
        .args(args)
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(state) = state {
        command.env("SAKU_MOCK_STATE", state);
    }
    let mut child = command.spawn().expect("failed to spawn saku");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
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

#[test]
fn install_accepts_zypper_install_modifiers() {
    for spec in ["+htop", "~htop"] {
        let value = run_json(
            &["--json", "install", spec, "--dry-run", "--no-refresh"],
            None,
        );
        let actions = value["plan"]["actions"].as_array().unwrap();
        assert!(
            actions
                .iter()
                .any(|action| action["name"] == "htop" && action["kind"] == "install"),
            "{spec}: {value}"
        );
    }

    let invalid = run_saku(
        &["--json", "install", "+", "--dry-run", "--no-refresh"],
        None,
    );
    assert_eq!(invalid.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("install modifier must not be used"),
        "{}",
        String::from_utf8_lossy(&invalid.stderr)
    );

    // Flags emitted by Ansible's community.general.zypper module for its
    // transaction options work on install/update/dup/patch.
    let install = run_json(
        &[
            "--json",
            "install",
            "+htop",
            "--dry-run",
            "--no-refresh",
            "--oldpackage",
            "--force-resolution",
            "--replacefiles",
            "--recommends",
            "--allow-vendor-change",
        ],
        None,
    );
    assert!(
        install["plan"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action["name"] == "htop"),
        "{install}"
    );
    for command in ["update", "dup", "patch"] {
        let value = run_json(
            &[
                "--json",
                command,
                "--dry-run",
                "--no-refresh",
                "--force",
                "--oldpackage",
                "--force-resolution",
                "--replacefiles",
                "--recommends",
                "--allow-vendor-change",
            ],
            None,
        );
        assert!(value["plan"].is_object(), "{command}: {value}");
    }
}

#[test]
fn quiet_short_flag_suppresses_output_but_not_side_effects_or_errors() {
    let repos = run_saku(&["-q", "repos"], None);
    assert!(repos.status.success());
    assert!(
        repos.stdout.is_empty(),
        "stdout: {}",
        String::from_utf8_lossy(&repos.stdout)
    );

    let json = run_saku(&["-q", "--json", "repos"], None);
    assert!(json.status.success());
    let value: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert!(!value["repos"].as_array().unwrap().is_empty());

    let state = temp_state("quiet");
    let install = run_saku(
        &["-q", "install", "htop", "--yes", "--no-refresh"],
        Some(&state),
    );
    assert!(
        install.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    assert!(install.stdout.is_empty());
    assert!(
        install.stderr.is_empty(),
        "quiet should suppress notes: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let installed = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert!(installed.contains(&"htop".to_string()));

    let error = run_saku(&["-q", "clean", "no-such-repo"], None);
    assert!(!error.status.success());
    assert!(error.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&error.stderr).contains("no-such-repo"),
        "stderr: {}",
        String::from_utf8_lossy(&error.stderr)
    );

    let _ = std::fs::remove_file(&state);
}

#[test]
fn commit_prints_persistent_action_lines() {
    let state = temp_state("commit-action-lines");
    let output = run_saku(
        &["--no-color", "install", "htop", "--yes", "--no-refresh"],
        Some(&state),
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Committing 1 action(s)..."), "{stderr}");
    assert!(
        stderr.contains("Installing: htop 3.3.0-1.1 (1/1)"),
        "{stderr}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Committed 1 action(s): downloaded 512.0 KiB"),
        "{stdout}"
    );
    let _ = std::fs::remove_file(&state);
}

#[test]
fn color_and_no_color_are_global_and_mutually_exclusive() {
    let conflict = run_saku(&["--color", "--no-color", "repos"], None);
    assert!(!conflict.status.success());
    assert_eq!(conflict.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&conflict.stderr);
    assert!(
        stderr.contains("--color") && stderr.contains("--no-color"),
        "stderr: {stderr}"
    );

    // Global flags are accepted after the subcommand too.
    let colored = run_saku(
        &["install", "htop", "--dry-run", "--no-refresh", "--color"],
        None,
    );
    assert!(colored.status.success());
    assert!(
        String::from_utf8_lossy(&colored.stdout).contains("\x1b["),
        "expected ANSI escape in colored plan"
    );

    let plain = run_saku(
        &["install", "htop", "--dry-run", "--no-refresh", "--no-color"],
        None,
    );
    assert!(plain.status.success());
    assert!(!String::from_utf8_lossy(&plain.stdout).contains("\x1b["));

    // An explicit --color overrides the NO_COLOR environment convention.
    let forced = run_saku_env(
        &["install", "htop", "--dry-run", "--no-refresh", "--color"],
        None,
        &[("NO_COLOR", "1")],
    );
    assert!(forced.status.success());
    assert!(String::from_utf8_lossy(&forced.stdout).contains("\x1b["));
}

#[test]
fn terse_output_formats_packages_patches_locales_and_services() {
    let search = run_saku(&["--terse", "search", "htop"], None);
    assert!(search.status.success());
    let stdout = String::from_utf8_lossy(&search.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line == "-|htop|3.3.0-1.1|x86_64|repo-oss|Interactive process viewer"),
        "stdout: {stdout}"
    );
    assert!(!stdout.contains("Summary"));

    let installed = run_saku(&["--terse", "packages", "-i"], None);
    assert!(installed.status.success());
    let stdout = String::from_utf8_lossy(&installed.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("i|libzypp|17.38.17-1.1|x86_64|repo-oss|")),
        "stdout: {stdout}"
    );
    assert!(!stdout.lines().any(|line| line.starts_with("-|")));

    let patches = run_saku(&["--terse", "list-patches"], None);
    assert!(patches.status.success());
    let stdout = String::from_utf8_lossy(&patches.stdout);
    assert!(
        stdout.lines().any(|line| {
            line == "repo-update|openSUSE-2026-1|security|critical|needed|1-1|Security update for kernel-default"
        }),
        "stdout: {stdout}"
    );
    assert!(!stdout.contains("Severity"));

    let root = temp_dir("terse-locales");
    let root_arg = root.to_str().unwrap();
    let added = run_saku(
        &["--root", root_arg, "addlocale", "de", "--no-packages"],
        None,
    );
    assert!(added.status.success());
    let locales = run_saku(&["--terse", "--root", root_arg, "locales"], None);
    assert!(locales.status.success());
    let stdout = String::from_utf8_lossy(&locales.stdout);
    assert_eq!(stdout.trim(), "de|Yes");
    assert!(!stdout.contains("Requested"));
    let _ = std::fs::remove_dir_all(&root);

    let state = temp_state("terse-services");
    let add = run_saku(
        &[
            "--json",
            "addservice",
            "https://example.test/repo/repoindex.xml",
            "mycap",
            "--name",
            "Caption",
            "-f",
        ],
        Some(&state),
    );
    assert!(add.status.success());
    let services = run_saku(&["--terse", "services"], Some(&state));
    assert!(services.status.success());
    let stdout = String::from_utf8_lossy(&services.stdout);
    assert_eq!(
        stdout.trim(),
        "mycap|Caption|Yes|Yes|RIS|https://example.test/repo/repoindex.xml"
    );
    assert!(!stdout.contains("Alias"));
    let _ = std::fs::remove_file(&state);

    // Terse output never emits color escapes, even when forced.
    let forced = run_saku(
        &[
            "--terse",
            "--color",
            "install",
            "htop",
            "--dry-run",
            "--no-refresh",
        ],
        None,
    );
    assert!(forced.status.success());
    assert!(!String::from_utf8_lossy(&forced.stdout).contains("\x1b["));
}

#[test]
fn no_abbrev_and_no_gpg_checks_work_in_global_positions() {
    let plan = run_saku(
        &["-A", "install", "htop", "--dry-run", "--no-refresh"],
        None,
    );
    assert!(plan.status.success());
    assert!(String::from_utf8_lossy(&plan.stdout).contains("Transaction plan"));

    let before = run_saku(&["--no-gpg-checks", "-A", "repos"], None);
    assert!(before.status.success());
    assert!(String::from_utf8_lossy(&before.stdout).contains("repo-oss"));

    let after = run_saku(&["repos", "--no-gpg-checks", "--no-abbrev"], None);
    assert!(after.status.success());
    assert!(String::from_utf8_lossy(&after.stdout).contains("repo-oss"));
}

#[test]
fn help_alias_works_before_and_after_a_subcommand() {
    let root = run_saku(&["?"], None);
    assert!(root.status.success());
    assert!(String::from_utf8_lossy(&root.stdout).contains("Usage:"));

    let after = run_saku(&["repos", "?"], None);
    assert!(
        after.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&after.stderr)
    );
    let stdout = String::from_utf8_lossy(&after.stdout);
    assert!(
        stdout.contains("Usage:") && stdout.contains("repos"),
        "{stdout}"
    );

    let before = run_saku(&["?", "repos"], None);
    assert!(
        before.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&before.stderr)
    );
    let stdout = String::from_utf8_lossy(&before.stdout);
    assert!(
        stdout.contains("Usage:") && stdout.contains("repos"),
        "{stdout}"
    );
}

#[test]
fn shell_errors_set_exit_status_and_do_not_abort_the_session() {
    let failure = run_shell_stdin(&["shell"], "clean no-such-repo\nquit\n", None);
    assert_eq!(failure.status.code(), Some(3));
    assert!(failure.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&failure.stderr).contains("no-such-repo"),
        "stderr: {}",
        String::from_utf8_lossy(&failure.stderr)
    );

    let parse_error = run_shell_stdin(&["shell"], "not-a-command\nexit\n", None);
    assert_eq!(parse_error.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&parse_error.stderr).contains("not-a-command"),
        "stderr: {}",
        String::from_utf8_lossy(&parse_error.stderr)
    );

    // A later successful command becomes the final shell exit status.
    let recovered = run_shell_stdin(&["shell"], "clean no-such-repo\nlocks\nexit\n", None);
    assert!(recovered.status.success());
    assert!(String::from_utf8_lossy(&recovered.stdout).contains("No locks."));

    let nested = run_shell_stdin(&["shell"], "shell\nexit\n", None);
    assert_eq!(nested.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&nested.stderr).contains("nested shell is not supported"),
        "stderr: {}",
        String::from_utf8_lossy(&nested.stderr)
    );

    let early_exit = run_shell_stdin(&["shell"], "exit\nrepos\n", None);
    assert!(early_exit.status.success());
    assert!(early_exit.stdout.is_empty());
}

#[test]
fn shell_inherits_outer_options_and_supports_help_and_comments() {
    let quiet = run_shell_stdin(&["-q", "--no-refresh", "shell"], "repos\nexit\n", None);
    assert!(quiet.status.success());
    assert!(quiet.stdout.is_empty());

    let terse = run_shell_stdin(&["--terse", "--no-refresh", "shell"], "repos\nexit\n", None);
    assert!(terse.status.success());
    assert!(String::from_utf8_lossy(&terse.stdout).contains("repo-oss|Yes|Yes|"));

    let filtered = run_shell_stdin(
        &["--json", "--repo", "repo-oss", "--no-refresh", "shell"],
        "repos\nexit\n",
        None,
    );
    assert!(filtered.status.success());
    let value: Value = serde_json::from_slice(&filtered.stdout).unwrap();
    let repos = value["repos"].as_array().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["alias"], "repo-oss");

    let root = temp_dir("shell-root");
    let root_arg = root.to_str().unwrap();
    let rooted = run_shell_stdin(
        &["--json", "--root", root_arg, "--no-refresh", "shell"],
        "addlocale de --no-packages\nexit\n",
        None,
    );
    assert!(rooted.status.success());
    let value: Value = serde_json::from_slice(&rooted.stdout).unwrap();
    assert_eq!(value["added"], serde_json::json!(["de"]));
    assert!(root.join("var/lib/zypp/RequestedLocales").is_file());
    let _ = std::fs::remove_dir_all(&root);

    let help = run_shell_stdin(&["shell"], "?\n# a comment\n\nhelp\nexit\n", None);
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.matches("Usage:").count() >= 2, "stdout: {stdout}");
}

#[test]
fn locales_handle_human_output_duplicates_errors_and_existing_files() {
    let root = temp_dir("locales");
    let root_arg = root.to_str().unwrap();

    let empty = run_saku(&["--root", root_arg, "locales"], None);
    assert!(empty.status.success());
    assert!(String::from_utf8_lossy(&empty.stdout).contains("No locales requested."));

    let added = run_saku(
        &["--root", root_arg, "addlocale", "de", "--no-packages"],
        None,
    );
    assert!(added.status.success());
    assert!(String::from_utf8_lossy(&added.stdout).contains("Added locale(s): de"));

    // Re-adding an existing locale is a no-op, and the default package path
    // works even when the mock has no locale packages.
    let value = run_json(&["--json", "--root", root_arg, "aloc", "de", "fr"], None);
    assert_eq!(value["added"], serde_json::json!(["fr"]));
    assert_eq!(value["locales"], serde_json::json!(["de", "fr"]));

    let value = run_json(
        &[
            "--json",
            "--root",
            root_arg,
            "addlocale",
            "de",
            "--no-packages",
        ],
        None,
    );
    assert_eq!(value["added"], serde_json::json!([]));
    assert_eq!(value["locales"], serde_json::json!(["de", "fr"]));

    let removed = run_saku(
        &["--root", root_arg, "removelocale", "de", "--no-packages"],
        None,
    );
    assert!(removed.status.success());
    assert!(String::from_utf8_lossy(&removed.stdout).contains("Removed locale(s): de"));

    let value = run_json(
        &["--json", "--root", root_arg, "rloc", "de", "--no-packages"],
        None,
    );
    assert_eq!(value["removed"], serde_json::json!([]));
    assert_eq!(value["locales"], serde_json::json!(["fr"]));

    let listing = run_saku(&["--root", root_arg, "locales"], None);
    assert!(listing.status.success());
    let stdout = String::from_utf8_lossy(&listing.stdout);
    assert!(
        stdout.contains("fr") && stdout.contains("Yes"),
        "stdout: {stdout}"
    );

    let blank = run_saku(&["--root", root_arg, "addlocale", " "], None);
    assert!(!blank.status.success());
    assert!(String::from_utf8_lossy(&blank.stderr).contains("locale must not be empty"));

    let removed = run_saku(
        &["--root", root_arg, "removelocale", "fr", "--no-packages"],
        None,
    );
    assert!(removed.status.success());
    let empty = run_saku(&["--root", root_arg, "locales"], None);
    assert!(String::from_utf8_lossy(&empty.stdout).contains("No locales requested."));
    let _ = std::fs::remove_dir_all(&root);

    // Existing RequestedLocales files may contain comments, whitespace and
    // duplicates; reads normalize them and writes produce sorted unique lines.
    let root = temp_dir("locales-parse");
    let root_arg = root.to_str().unwrap();
    let file = root.join("var/lib/zypp/RequestedLocales");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "# leading comment\n  de  \nfr # trailing\nde\n\n").unwrap();

    let value = run_json(&["--json", "--root", root_arg, "locales"], None);
    let codes: Vec<&str> = value["locales"]
        .as_array()
        .unwrap()
        .iter()
        .map(|locale| locale["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["de", "fr"]);
    assert!(
        value["locales"]
            .as_array()
            .unwrap()
            .iter()
            .all(|locale| locale["requested"] == true)
    );

    let value = run_json(
        &[
            "--json",
            "--root",
            root_arg,
            "addlocale",
            "ja",
            "--no-packages",
        ],
        None,
    );
    assert_eq!(value["added"], serde_json::json!(["ja"]));
    let content = std::fs::read_to_string(&file).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines, ["de", "fr", "ja"]);
    let _ = std::fs::remove_dir_all(&root);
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
fn addlocale_persists_locales_only_after_package_transaction_succeeds() {
    let root = temp_dir("addlocale-transaction");
    let root_arg = root.to_str().unwrap();
    let locale_file = root.join("var/lib/zypp/RequestedLocales");
    std::fs::create_dir_all(locale_file.parent().unwrap()).unwrap();
    std::fs::write(&locale_file, "fr\n").unwrap();

    let envs = [("SAKU_MOCK_LOCALE_PACKAGES", "htop")];

    // Planning fails when the configured locale package is unavailable.
    let planning = run_saku_env(
        &[
            "--json",
            "--root",
            root_arg,
            "addlocale",
            "es",
            "--yes",
            "--no-refresh",
        ],
        None,
        &[("SAKU_MOCK_LOCALE_PACKAGES", "missing-locale-pkg")],
    );
    assert!(!planning.status.success());
    assert!(String::from_utf8_lossy(&planning.stderr).contains("missing-locale-pkg"));
    assert_eq!(std::fs::read_to_string(&locale_file).unwrap(), "fr\n");

    // JSON mode refuses to commit without --yes.
    let refused = run_saku_env(
        &[
            "--json",
            "--root",
            root_arg,
            "addlocale",
            "es",
            "--no-refresh",
        ],
        None,
        &envs,
    );
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("without --yes"));
    assert_eq!(std::fs::read_to_string(&locale_file).unwrap(), "fr\n");

    // A failed package commit must not persist the requested locales.
    let commit_failed = run_saku_env(
        &[
            "--json",
            "--root",
            root_arg,
            "addlocale",
            "es",
            "--yes",
            "--no-refresh",
        ],
        None,
        &[
            ("SAKU_MOCK_LOCALE_PACKAGES", "htop"),
            ("SAKU_MOCK_FAIL_COMMIT", "1"),
        ],
    );
    assert!(!commit_failed.status.success());
    assert_eq!(commit_failed.status.code(), Some(8));
    assert!(String::from_utf8_lossy(&commit_failed.stderr).contains("mock commit failure"));
    assert_eq!(std::fs::read_to_string(&locale_file).unwrap(), "fr\n");

    // Declining the transaction prompt aborts before persisting locales.
    let (pty_success, pty_output) = run_saku_pty(
        &["--root", root_arg, "addlocale", "es", "--no-refresh"],
        "n\n",
        &envs,
    );
    assert!(pty_success, "pty output: {pty_output}");
    assert!(pty_output.contains("Aborted."), "pty output: {pty_output}");
    assert_eq!(std::fs::read_to_string(&locale_file).unwrap(), "fr\n");

    // A successful package transaction installs the package and persists locales.
    let state = temp_state("addlocale-transaction");
    let committed = run_saku_env(
        &[
            "--json",
            "--root",
            root_arg,
            "addlocale",
            "es",
            "--yes",
            "--no-refresh",
        ],
        Some(&state),
        &envs,
    );
    assert!(
        committed.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&committed.stdout),
        String::from_utf8_lossy(&committed.stderr)
    );
    let value: Value = serde_json::from_slice(&committed.stdout).unwrap();
    assert_eq!(value["result"]["actions"], 1);
    assert_eq!(value["plan"]["actions"][0]["name"], "htop");
    assert_eq!(std::fs::read_to_string(&locale_file).unwrap(), "es\nfr\n");
    let installed = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert!(installed.contains(&"htop".to_string()));

    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn addlocale_honors_global_no_refresh() {
    let envs = [("SAKU_MOCK_LOCALE_PACKAGES", "htop")];

    let root = temp_dir("addlocale-refresh-default");
    let root_arg = root.to_str().unwrap();
    let state = temp_state("addlocale-refresh-default");
    let refreshed = run_saku_env(
        &["--root", root_arg, "addlocale", "es", "--yes"],
        Some(&state),
        &envs,
    );
    assert!(
        refreshed.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&refreshed.stdout),
        String::from_utf8_lossy(&refreshed.stderr)
    );
    let stdout = String::from_utf8_lossy(&refreshed.stdout);
    assert!(
        stdout.contains("up to date"),
        "expected automatic refresh output:\n{stdout}"
    );
    assert!(stdout.contains("Added locale(s): es"), "stdout: {stdout}");
    let installed = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert!(installed.contains(&"htop".to_string()));
    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_dir_all(&root);

    for (name, args) in [
        (
            "addlocale-refresh-disabled-leading",
            ["--no-refresh", "--root", "", "addlocale", "es", "--yes"],
        ),
        (
            "addlocale-refresh-disabled-trailing",
            ["--root", "", "addlocale", "es", "--yes", "--no-refresh"],
        ),
    ] {
        let root = temp_dir(name);
        let root_arg = root.to_str().unwrap().to_string();
        let args: Vec<&str> = args
            .into_iter()
            .map(|arg| {
                if arg.is_empty() {
                    root_arg.as_str()
                } else {
                    arg
                }
            })
            .collect();
        let disabled = run_saku_env(&args, None, &envs);
        assert!(
            disabled.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&disabled.stdout),
            String::from_utf8_lossy(&disabled.stderr)
        );
        let stdout = String::from_utf8_lossy(&disabled.stdout);
        assert!(
            !stdout.contains("up to date"),
            "automatic refresh should be disabled:\n{stdout}"
        );
        assert!(stdout.contains("Added locale(s): es"), "stdout: {stdout}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[test]
fn locale_patterns_match_prefixes_and_question_wildcards() {
    let root = temp_dir("locale-patterns");
    let root_arg = root.to_str().unwrap();

    let value = run_json(&["--json", "--root", root_arg, "locales", "-a"], None);
    let codes: Vec<&str> = value["locales"]
        .as_array()
        .unwrap()
        .iter()
        .map(|locale| locale["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["de", "en", "en_US", "fr", "ja"]);

    let value = run_json(
        &["--json", "--root", root_arg, "locales", "-p", "en_"],
        None,
    );
    let codes: Vec<&str> = value["locales"]
        .as_array()
        .unwrap()
        .iter()
        .map(|locale| locale["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["en_US"]);

    let value = run_json(&["--json", "--root", root_arg, "locales", "-p", "?a"], None);
    let codes: Vec<&str> = value["locales"]
        .as_array()
        .unwrap()
        .iter()
        .map(|locale| locale["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["ja"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn services_handle_errors_spec_resolution_and_verbose_listing() {
    let state = temp_state("services");
    let empty = run_saku(&["services"], Some(&state));
    assert!(empty.status.success());
    assert!(String::from_utf8_lossy(&empty.stdout).contains("No services defined."));

    let added = run_json(
        &[
            "--json",
            "addservice",
            "https://example.test/repo/repoindex.xml",
            "mycap",
            "--name",
            "Caption",
            "-f",
        ],
        Some(&state),
    );
    assert_eq!(added["service"]["alias"], "mycap");
    let local = run_json(
        &[
            "--json",
            "addservice",
            "file:///srv/local/repo.repo",
            "loccap",
            "--disable",
        ],
        Some(&state),
    );
    assert_eq!(local["service"]["alias"], "loccap");
    assert_eq!(local["service"]["enabled"], false);

    let duplicate = run_saku(
        &[
            "--json",
            "addservice",
            "https://example.test/dup.xml",
            "mycap",
        ],
        Some(&state),
    );
    assert!(!duplicate.status.success());
    assert_eq!(duplicate.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("service already exists: mycap"));

    let enable_disable = run_saku(
        &[
            "addservice",
            "https://example.test/x.xml",
            "xcap",
            "--enable",
            "--disable",
        ],
        Some(&state),
    );
    assert!(!enable_disable.status.success());
    assert_eq!(enable_disable.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&enable_disable.stderr).contains("--enable and --disable"));

    let refresh_conflict = run_saku(
        &[
            "addservice",
            "https://example.test/y.xml",
            "ycap",
            "-f",
            "-F",
        ],
        Some(&state),
    );
    assert!(!refresh_conflict.status.success());
    assert_eq!(refresh_conflict.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&refresh_conflict.stderr);
    assert!(
        stderr.contains("--refresh") && stderr.contains("--no-refresh"),
        "stderr: {stderr}"
    );

    let listing = run_saku(&["services", "-u", "-p", "-d"], Some(&state));
    assert!(listing.status.success());
    let stdout = String::from_utf8_lossy(&listing.stdout);
    for expected in [
        "Alias",
        "URI",
        "Priority",
        "mycap",
        "loccap",
        "https://example.test/repo/repoindex.xml",
        "99",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in:\n{stdout}"
        );
    }

    let by_name = run_json(&["--json", "services", "Caption"], Some(&state));
    assert_eq!(by_name["services"].as_array().unwrap().len(), 1);
    assert_eq!(by_name["services"][0]["alias"], "mycap");

    let by_number = run_json(&["--json", "services", "#1"], Some(&state));
    assert_eq!(by_number["services"].as_array().unwrap().len(), 1);
    assert_eq!(by_number["services"][0]["alias"], "loccap");

    let by_uri = run_json(
        &["--json", "services", "file:///srv/local/repo.repo"],
        Some(&state),
    );
    assert_eq!(by_uri["services"][0]["alias"], "loccap");

    let no_changes = run_saku(&["modifyservice", "mycap"], Some(&state));
    assert!(!no_changes.status.success());
    assert_eq!(no_changes.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&no_changes.stderr).contains("no service changes requested"));

    let missing = run_saku(&["modifyservice", "nope", "--enable"], Some(&state));
    assert!(!missing.status.success());
    assert_eq!(missing.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("service not found: nope"));

    let all_enabled = run_json(
        &["--json", "modifyservice", "--all", "--enable"],
        Some(&state),
    );
    let modified = all_enabled["services"].as_array().unwrap();
    assert_eq!(modified.len(), 2);
    assert!(modified.iter().all(|service| service["enabled"] == true));

    let remote = run_json(
        &["--json", "modifyservice", "--remote", "--disable"],
        Some(&state),
    );
    assert_eq!(remote["service"]["alias"], "mycap");
    assert_eq!(remote["service"]["enabled"], false);

    let local = run_json(
        &["--json", "modifyservice", "--local", "--name", "Local"],
        Some(&state),
    );
    assert_eq!(local["service"]["alias"], "loccap");
    assert_eq!(local["service"]["name"], "Local");

    let unmatched = run_saku(
        &["modifyservice", "--medium-type", "other", "--enable"],
        Some(&state),
    );
    assert!(!unmatched.status.success());
    assert_eq!(unmatched.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&unmatched.stderr).contains("no matching services found"));

    let refreshed = run_json(
        &["--json", "refresh-services", "--with-repos"],
        Some(&state),
    );
    assert_eq!(refreshed["refreshed"], true);
    assert_eq!(refreshed["refresh"]["repos"].as_array().unwrap().len(), 2);

    let removed = run_json(&["--json", "rs", "Caption"], Some(&state));
    assert_eq!(removed["removed"], "mycap");
    let remaining = run_json(&["--json", "services"], Some(&state));
    let remaining = remaining["services"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["alias"], "loccap");

    let missing = run_saku(&["removeservice", "nope"], Some(&state));
    assert!(!missing.status.success());
    assert_eq!(missing.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("service not found: nope"));

    let _ = std::fs::remove_file(&state);
}

#[test]
fn cleanlocks_default_removes_both_kinds_and_is_idempotent() {
    let state = temp_state("cleanlocks-default");
    std::fs::write(
        &state,
        r#"{"installed":{},"locks":["package:bash","package:bash","package:","package:vim","package:"]}"#,
    )
    .unwrap();

    let cleaned = run_saku(&["cleanlocks"], Some(&state));
    assert!(cleaned.status.success());
    assert!(String::from_utf8_lossy(&cleaned.stdout).contains("Removed 3 locks."));

    let locks = run_json(&["--json", "locks"], Some(&state));
    assert_eq!(
        locks["locks"],
        serde_json::json!(["package:bash", "package:vim"])
    );

    let again = run_json(&["--json", "cleanlocks"], Some(&state));
    assert_eq!(again["cleanlocks"]["removed"], 0);
    let both = run_json(&["--json", "cleanlocks", "-d", "-e"], Some(&state));
    assert_eq!(both["cleanlocks"]["removed"], 0);

    let _ = std::fs::remove_file(&state);
}

#[test]
fn verify_inr_purge_and_removeptf_commit_paths() {
    let state = temp_state("transactions");

    let verified = run_saku(&["--no-refresh", "ve"], Some(&state));
    assert!(verified.status.success());
    assert!(
        String::from_utf8_lossy(&verified.stdout)
            .contains("Dependencies of all installed packages are satisfied.")
    );

    let verified = run_json(&["--json", "verify", "--no-refresh"], Some(&state));
    assert_eq!(verified["dry_run"], false);
    assert!(verified["result"].is_null());
    assert!(verified["plan"]["actions"].as_array().unwrap().is_empty());

    let inr = run_json(
        &["--json", "install-new-recommends", "--yes", "--no-refresh"],
        Some(&state),
    );
    assert_eq!(inr["dry_run"], false);
    assert!(inr["result"].is_null());
    assert!(inr["plan"]["actions"].as_array().unwrap().is_empty());

    let purge = run_saku(&["purge-kernels", "--yes", "--no-refresh"], Some(&state));
    assert!(purge.status.success());
    assert!(String::from_utf8_lossy(&purge.stdout).contains("Nothing to do."));
    let purge = run_json(
        &["--json", "purge-kernels", "-D", "--no-refresh"],
        Some(&state),
    );
    assert_eq!(purge["dry_run"], true);

    let before = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert!(before.contains(&"vim".to_string()));

    let dry = run_json(
        &["--json", "removeptf", "vim", "--dry-run", "--no-refresh"],
        Some(&state),
    );
    assert_eq!(dry["dry_run"], true);
    let still = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert!(still.contains(&"vim".to_string()));

    let committed = run_json(
        &["--json", "removeptf", "vim", "--yes", "--no-refresh"],
        Some(&state),
    );
    assert_eq!(committed["dry_run"], false);
    assert_eq!(committed["result"]["actions"], 1);
    assert_eq!(committed["plan"]["actions"][0]["kind"], "remove");
    let after = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert!(!after.contains(&"vim".to_string()));

    let not_installed = run_json(
        &["--json", "rmptf", "firefox", "--dry-run", "--no-refresh"],
        Some(&state),
    );
    assert!(
        not_installed["plan"]["actions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        !not_installed["plan"]["warnings"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let _ = std::fs::remove_file(&state);
}

#[test]
fn source_install_options_and_ignore_unknown() {
    let conflict = run_saku(&["source-install", "vim", "-d", "-D", "--no-refresh"], None);
    assert_eq!(conflict.status.code(), Some(2));

    let value = run_json(
        &[
            "--json",
            "--ignore-unknown",
            "source-install",
            "vim",
            "htop",
            "--dry-run",
            "--no-refresh",
        ],
        None,
    );
    assert_eq!(value["dry_run"], true);
    assert!(value["plan"]["actions"].as_array().unwrap().is_empty());
    let warnings: Vec<&str> = value["plan"]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|warning| warning.as_str().unwrap())
        .collect();
    assert!(
        warnings.iter().any(|warning| warning.contains("vim")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|warning| warning.contains("htop")),
        "{warnings:?}"
    );

    let output = run_saku(&["source-install", "vim", "--no-refresh"], None);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("source package not found: vim"));
}

#[test]
fn plus_repo_is_temporary_and_works_with_repo_selection() {
    let url = "https://example.test/plus/";
    let second = "https://example.test/second/";
    let base = run_json(&["--json", "repos"], None);
    assert_eq!(base["repos"].as_array().unwrap().len(), 2);

    let value = run_json(&["--json", "-p", url, "--plus-repo", second, "repos"], None);
    let repos = value["repos"].as_array().expect("repos array");
    assert_eq!(repos.len(), 4);
    let plus = repos
        .iter()
        .find(|repo| repo["alias"] == "~plus-repo-1")
        .expect("first temporary repository");
    assert_eq!(plus["name"], url);
    assert_eq!(plus["url"], url);
    assert_eq!(plus["enabled"], true);
    assert_eq!(plus["gpg_check"], true);
    assert_eq!(plus["priority"], 99);
    assert_eq!(plus["autorefresh"], true);
    assert_eq!(plus["keeppackages"], false);
    let second_plus = repos
        .iter()
        .find(|repo| repo["alias"] == "~plus-repo-2")
        .expect("second temporary repository");
    assert_eq!(second_plus["name"], second);
    assert_eq!(second_plus["url"], second);

    for args in [
        &["--json", "repos", "--plus-repo", url][..],
        &["--json", "repos", "-p", url][..],
        &["--json", "--plus-repo", url, "repos"][..],
    ] {
        let value = run_json(args, None);
        assert!(
            value["repos"]
                .as_array()
                .unwrap()
                .iter()
                .any(|repo| repo["alias"] == "~plus-repo-1"),
            "{args:?}"
        );
    }

    let after = run_json(&["--json", "repos"], None);
    assert_eq!(after["repos"].as_array().unwrap().len(), 2);

    let filtered = run_json(
        &[
            "--json",
            "--repo",
            "~plus-repo-1",
            "--plus-repo",
            url,
            "repos",
        ],
        None,
    );
    let repos = filtered["repos"].as_array().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["alias"], "~plus-repo-1");
    assert_eq!(repos[0]["url"], url);

    let filtered_by_uri = run_json(
        &["--json", "--repo", second, "--plus-repo", second, "repos"],
        None,
    );
    assert_eq!(filtered_by_uri["repos"][0]["alias"], "~plus-repo-1");

    let searched = run_json_with_code(
        &[
            "--json",
            "--plus-repo",
            url,
            "--repo",
            "~plus-repo-1",
            "search",
            "vim",
        ],
        None,
        104,
    );
    assert!(searched["packages"].as_array().unwrap().is_empty());

    let refreshed = run_json(
        &["--json", "--plus-repo", url, "refresh", "~plus-repo-1"],
        None,
    );
    let repos = refreshed["refresh"]["repos"].as_array().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["alias"], "~plus-repo-1");
}

#[test]
fn plus_repo_does_not_shadow_subcommand_short_p() {
    let value = run_json(&["--json", "modifyrepo", "repo-oss", "-p", "42"], None);
    assert_eq!(value["repo"]["alias"], "repo-oss");
    assert_eq!(value["repo"]["priority"], 42);

    let value = run_json(&["--json", "locales", "-p"], None);
    assert!(value["locales"].is_array());

    let value = run_json(&["--json", "services", "-p"], None);
    assert!(value["services"].is_array());
}

#[test]
fn releasever_expands_repository_variables_and_keeps_targetos() {
    let repos = temp_dir("releasever-repos");
    std::fs::create_dir_all(&repos).unwrap();
    std::fs::write(
        repos.join("vars.repo"),
        "[vars]\n\
         name=Vars $releasever\n\
         baseurl=http://example.test/$releasever/repo/${releasever_major}.${releasever_minor}\n\
         gpgkey=http://example.test/key/$releasever\n\
         enabled=1\n\
         gpgcheck=0\n",
    )
    .unwrap();
    let repos_str = repos.to_str().unwrap();
    let output = run_saku_env(
        &["--json", "--releasever", "15.6", "repos"],
        None,
        &[("SAKU_REPOS_DIR", repos_str)],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let repo = &value["repos"][0];
    assert_eq!(repo["name"], "Vars $releasever");
    assert_eq!(repo["url"], "http://example.test/15.6/repo/15.6");
    assert_eq!(repo["gpgkey"], "http://example.test/key/15.6");

    let output = run_saku_env(
        &["--json", "repos", "--releasever", "16.0"],
        None,
        &[("SAKU_REPOS_DIR", repos_str)],
    );
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value["repos"][0]["url"],
        "http://example.test/16.0/repo/16.0"
    );

    let plain = run_saku_env(
        &["--json", "targetos"],
        None,
        &[("SAKU_REPOS_DIR", repos_str)],
    );
    let with_releasever = run_saku_env(
        &["--json", "--releasever", "15.6", "targetos"],
        None,
        &[("SAKU_REPOS_DIR", repos_str)],
    );
    assert!(plain.status.success());
    assert!(with_releasever.status.success());
    let plain: Value = serde_json::from_slice(&plain.stdout).unwrap();
    let with_releasever: Value = serde_json::from_slice(&with_releasever.stdout).unwrap();
    assert_eq!(plain["target_os"], with_releasever["target_os"]);

    let root = temp_dir("releasever-root");
    let root_repos = root.join("etc/zypp/repos.d");
    std::fs::create_dir_all(&root_repos).unwrap();
    std::fs::write(root.join("etc/os-release"), "VERSION_ID=\"42.1\"\n").unwrap();
    std::fs::write(
        root_repos.join("vars.repo"),
        "[vars]\nbaseurl=http://example.test/$releasever/repo/\nenabled=1\n",
    )
    .unwrap();
    let run_root = |extra: &[&str]| -> Value {
        let mut args = vec!["--json", "--root", root.to_str().unwrap()];
        args.extend_from_slice(extra);
        args.push("repos");
        let output = Command::new(env!("CARGO_BIN_EXE_saku"))
            .args(args)
            .env_remove("SAKU_REPOS_DIR")
            .env_remove("SAKU_ZYPP_CONF")
            .output()
            .expect("failed to run saku");
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    assert_eq!(
        run_root(&[])["repos"][0]["url"],
        "http://example.test/42.1/repo/"
    );
    assert_eq!(
        run_root(&["--releasever", "15.6"])["repos"][0]["url"],
        "http://example.test/15.6/repo/"
    );

    let _ = std::fs::remove_dir_all(&repos);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn download_aliases_installed_packages_and_all_matches() {
    let matched = run_json(
        &[
            "--json",
            "download",
            "htop",
            "--all-matches",
            "--dry-run",
            "--no-refresh",
        ],
        None,
    );
    assert_eq!(matched["dry_run"], true);
    assert!(
        matched["plan"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action["name"] == "htop")
    );

    let state = temp_state("download");
    let before = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));

    let short_dir = temp_dir("download-short");
    let short = run_json(
        &[
            "--json",
            "download",
            "libzypp",
            "-d",
            short_dir.to_str().unwrap(),
            "--no-refresh",
        ],
        Some(&state),
    );
    let downloaded = short["downloaded"].as_array().unwrap();
    assert_eq!(downloaded.len(), 1);
    let path = PathBuf::from(downloaded[0].as_str().unwrap());
    assert!(path.starts_with(&short_dir));
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        "libzypp-17.38.17-1.1.x86_64.rpm"
    );
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("mock rpm: libzypp 17.38.17-1.1"));

    let alias_dir = temp_dir("download-alias");
    let alias = run_json(
        &[
            "--json",
            "download",
            "htop",
            "--download-dir",
            alias_dir.to_str().unwrap(),
            "--no-refresh",
        ],
        Some(&state),
    );
    let downloaded = alias["downloaded"].as_array().unwrap();
    assert_eq!(downloaded.len(), 1);
    let path = PathBuf::from(downloaded[0].as_str().unwrap());
    assert!(path.starts_with(&alias_dir));
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        "htop-3.3.0-1.1.x86_64.rpm"
    );

    let after = installed_names(&run_json(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert_eq!(after, before);

    let _ = std::fs::remove_dir_all(&short_dir);
    let _ = std::fs::remove_dir_all(&alias_dir);
    let _ = std::fs::remove_file(&state);
}

#[test]
fn download_defaults_to_package_cache_and_supports_directory() {
    // Default destination follows --pkg-cache-dir directly.
    let pkg_cache = temp_dir("download-default-pkg");
    let dry = run_json(
        &[
            "--json",
            "--pkg-cache-dir",
            pkg_cache.to_str().unwrap(),
            "download",
            "htop",
            "--dry-run",
            "--no-refresh",
        ],
        None,
    );
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["directory"], pkg_cache.to_string_lossy().as_ref());
    assert!(
        !pkg_cache.join("mock").exists(),
        "dry-run must not write package cache files"
    );

    let value = run_json(
        &[
            "--json",
            "--pkg-cache-dir",
            pkg_cache.to_str().unwrap(),
            "download",
            "htop",
            "--no-refresh",
        ],
        None,
    );
    assert_eq!(value["directory"], pkg_cache.to_string_lossy().as_ref());
    let downloaded = value["downloaded"].as_array().unwrap();
    assert_eq!(downloaded.len(), 1);
    let path = PathBuf::from(downloaded[0].as_str().unwrap());
    assert!(path.starts_with(&pkg_cache), "{}", path.display());
    assert!(path.is_file(), "missing {}", path.display());
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        "htop-3.3.0-1.1.x86_64.rpm"
    );
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("mock rpm: htop 3.3.0-1.1")
    );

    // --cache-dir is a base directory and puts packages below packages/.
    let cache_base = temp_dir("download-default-cache");
    let value = run_json(
        &[
            "--json",
            "--cache-dir",
            cache_base.to_str().unwrap(),
            "download",
            "libzypp",
            "--no-refresh",
        ],
        None,
    );
    let expected = cache_base.join("packages");
    assert_eq!(value["directory"], expected.to_string_lossy().as_ref());
    let path = PathBuf::from(value["downloaded"][0].as_str().unwrap());
    assert!(path.starts_with(&expected), "{}", path.display());
    assert!(path.is_file());

    // --root places the default under <root>/var/cache/zypp/packages.
    let root = temp_dir("download-default-root");
    let value = run_json(
        &[
            "--json",
            "--root",
            root.to_str().unwrap(),
            "download",
            "vim",
            "--no-refresh",
        ],
        None,
    );
    let expected = root.join("var/cache/zypp/packages");
    assert_eq!(value["directory"], expected.to_string_lossy().as_ref());
    let path = PathBuf::from(value["downloaded"][0].as_str().unwrap());
    assert!(path.starts_with(&expected), "{}", path.display());
    assert!(path.is_file());

    // --directory still copies into an explicit flat destination, even when
    // another package cache is configured.
    let explicit = temp_dir("download-explicit-dir");
    let value = run_json(
        &[
            "--json",
            "--pkg-cache-dir",
            pkg_cache.to_str().unwrap(),
            "download",
            "vim",
            "--directory",
            explicit.to_str().unwrap(),
            "--no-refresh",
        ],
        None,
    );
    assert_eq!(value["directory"], explicit.to_string_lossy().as_ref());
    let path = PathBuf::from(value["downloaded"][0].as_str().unwrap());
    assert_eq!(path.parent(), Some(explicit.as_path()));
    assert!(path.is_file(), "missing {}", path.display());

    // Human output reports the cached path.
    let human = run_saku(
        &[
            "--pkg-cache-dir",
            pkg_cache.to_str().unwrap(),
            "download",
            "vim",
            "--no-refresh",
        ],
        None,
    );
    assert!(
        human.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&human.stderr)
    );
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(stdout.contains("Downloaded "), "stdout: {stdout}");
    assert!(
        stdout.contains("vim-9.1.0-1.1.x86_64.rpm"),
        "stdout: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&pkg_cache);
    let _ = std::fs::remove_dir_all(&cache_base);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&explicit);
}

#[test]
fn download_non_root_falls_back_to_xdg_cache() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let root = temp_dir("download-xdg-root");
    std::fs::create_dir_all(&root).unwrap();
    let xdg = temp_dir("download-xdg-cache");
    let xdg_arg = xdg.to_str().unwrap();
    // Make the default root-relative cache unusable by a normal user.
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();

    let output = run_saku_env(
        &[
            "--json",
            "--root",
            root.to_str().unwrap(),
            "download",
            "htop",
            "--no-refresh",
        ],
        None,
        &[("XDG_CACHE_HOME", xdg_arg)],
    );
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let expected = xdg.join("zypp/packages");
    assert_eq!(value["directory"], expected.to_string_lossy().as_ref());
    let path = PathBuf::from(value["downloaded"][0].as_str().unwrap());
    assert!(path.starts_with(&expected), "{}", path.display());
    assert!(path.is_file());

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&xdg);
}

#[test]
fn table_styles_shape_tables_and_preserve_command_short_flags() {
    let default = run_saku(&["repos"], None);
    assert!(default.status.success());
    let stdout = String::from_utf8_lossy(&default.stdout);
    assert!(
        stdout.contains("Alias") && stdout.contains(" | "),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("-+-"),
        "default ASCII rule should use '+': {stdout}"
    );

    let light = run_saku(&["--table-style", "1", "repos"], None);
    assert!(light.status.success());
    let stdout = String::from_utf8_lossy(&light.stdout);
    assert!(stdout.contains("│") && stdout.contains("─") && stdout.contains("┼"));

    let colon = run_saku(&["repos", "-s", "10"], None);
    assert!(colon.status.success());
    let stdout = String::from_utf8_lossy(&colon.stdout);
    assert!(
        stdout.contains(" : ") && stdout.contains("-+-"),
        "stdout: {stdout}"
    );

    let none = run_saku(&["--table-style", "11", "repos"], None);
    assert!(none.status.success());
    let stdout = String::from_utf8_lossy(&none.stdout);
    assert!(!stdout.contains('|') && !stdout.contains('+') && !stdout.contains('─'));

    let heavy = run_saku(&["--table-style=2", "packages"], None);
    assert!(heavy.status.success());
    let stdout = String::from_utf8_lossy(&heavy.stdout);
    assert!(
        stdout.contains("┃") && stdout.contains("╋"),
        "stdout: {stdout}"
    );

    let invalid = run_saku(&["--table-style", "12", "repos"], None);
    assert_eq!(invalid.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&invalid.stderr);
    assert!(stderr.contains("Invalid table style 12"));
    assert!(stderr.contains("0 to 11"));

    // info/short keeps its own -s; the long form still selects table style.
    let info = run_saku(&["info", "-s", "vim"], None);
    assert!(
        info.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&info.stderr)
    );
    assert!(String::from_utf8_lossy(&info.stdout).contains("Information for package:"));
    let info_style = run_saku(&["info", "--table-style", "1", "vim"], None);
    assert!(info_style.status.success());
}

#[test]
fn source_download_status_downloads_and_deletes_source_rpms() {
    let state = temp_state("source-download");
    let directory = temp_dir("source-download");
    let dir_arg = directory.to_str().unwrap();

    let status = run_json(
        &[
            "--json",
            "source-download",
            "--status",
            "-d",
            dir_arg,
            "--no-refresh",
        ],
        Some(&state),
    );
    assert_eq!(status["status"], true);
    assert_eq!(status["dry_run"], true);
    assert_eq!(status["summary"]["installed_packages"], 4);
    assert_eq!(status["summary"]["required_source_packages"], 4);
    assert_eq!(status["summary"]["available"], 0);
    assert_eq!(status["summary"]["missing"], 4);
    assert_eq!(status["summary"]["superfluous"], 0);
    assert!(directory.is_dir());
    assert!(status["packages"].as_array().unwrap().iter().any(|entry| {
        entry["source_package"] == "libzypp-17.38.17-1.1.src"
            && entry["status"] == "missing"
            && entry["installed_packages"][0] == "libzypp-17.38.17-1.1.x86_64"
    }));

    let existing = directory.join("libzypp-17.38.17-1.1.src.rpm");
    let extra = directory.join("extra-1.0-1.src.rpm");
    std::fs::write(&existing, "existing\n").unwrap();
    std::fs::write(&extra, "extra\n").unwrap();

    let status = run_json(
        &[
            "--json",
            "source-download",
            "--directory",
            dir_arg,
            "--status",
            "--no-refresh",
        ],
        Some(&state),
    );
    assert_eq!(status["summary"]["available"], 1);
    assert_eq!(status["summary"]["missing"], 3);
    assert_eq!(status["summary"]["superfluous"], 1);
    let packages = status["packages"].as_array().unwrap();
    assert!(packages.iter().any(|entry| {
        entry["source_package"] == "libzypp-17.38.17-1.1.src"
            && entry["status"] == "ok"
            && entry["local_file"] == "libzypp-17.38.17-1.1.src.rpm"
    }));
    assert!(packages.iter().any(|entry| {
        entry["source_package"] == "extra-1.0-1.src"
            && entry["status"] == "superfluous"
            && entry["local_file"] == "extra-1.0-1.src.rpm"
    }));

    // --dry-run is an alias for --status and changes nothing.
    let dry = run_json(
        &[
            "--json",
            "source-download",
            "--dry-run",
            "-d",
            dir_arg,
            "--no-refresh",
        ],
        Some(&state),
    );
    assert_eq!(dry["dry_run"], true);
    assert_eq!(std::fs::read_to_string(&extra).unwrap(), "extra\n");
    assert!(!directory.join("vim-9.0.1-1.1.src.rpm").exists());

    // Download work is suppressed in status mode.
    let downloaded = run_json(
        &[
            "--json",
            "source-download",
            "--download-dir",
            dir_arg,
            "--no-delete",
            "--no-refresh",
        ],
        Some(&state),
    );
    let downloaded_paths = downloaded["downloaded"].as_array().unwrap();
    assert_eq!(downloaded_paths.len(), 3);
    for path in downloaded_paths {
        assert!(Path::new(path.as_str().unwrap()).is_file());
    }
    assert!(downloaded["deleted"].as_array().unwrap().is_empty());
    assert!(extra.is_file());
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "existing\n");
    let kernel_source =
        std::fs::read_to_string(directory.join("kernel-default-6.12.6-1.1.src.rpm")).unwrap();
    assert!(kernel_source.contains("mock source rpm: kernel-default-6.12.6-1.1.src"));

    // Default --delete removes extraneous source rpms; nothing is downloaded.
    let human = run_saku(
        &["source-download", "-d", dir_arg, "--no-refresh"],
        Some(&state),
    );
    assert!(
        human.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&human.stderr)
    );
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(
        stdout.contains("Using download directory"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("Installed packages:"), "stdout: {stdout}");
    assert!(
        stdout.contains("No source packages to download."),
        "stdout: {stdout}"
    );
    assert!(!extra.exists());
    assert!(existing.is_file());

    let final_status = run_json(
        &[
            "--json",
            "source-download",
            "--status",
            "-d",
            dir_arg,
            "--no-refresh",
        ],
        Some(&state),
    );
    assert_eq!(final_status["summary"]["available"], 4);
    assert_eq!(final_status["summary"]["missing"], 0);
    assert_eq!(final_status["summary"]["superfluous"], 0);

    let _ = std::fs::remove_dir_all(&directory);
    let _ = std::fs::remove_file(&state);
}

#[test]
fn source_download_reports_source_packages_missing_from_repositories() {
    let state = temp_state("source-missing");
    std::fs::write(&state, r#"{"installed":{"ghost-pkg":"1.0-1.1"}}"#).unwrap();
    let directory = temp_dir("source-missing-dir");
    let dir_arg = directory.to_str().unwrap();

    let status = run_json(
        &[
            "--json",
            "source-download",
            "--status",
            "-d",
            dir_arg,
            "--no-refresh",
        ],
        Some(&state),
    );
    assert_eq!(status["summary"]["installed_packages"], 1);
    assert_eq!(status["summary"]["missing"], 1);
    assert_eq!(
        status["packages"][0]["source_package"],
        "ghost-pkg-1.0-1.1.src"
    );

    let failed = run_saku(
        &["--json", "source-download", "-d", dir_arg, "--no-refresh"],
        Some(&state),
    );
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("not provided by any repository"),
        "stderr: {}",
        String::from_utf8_lossy(&failed.stderr)
    );

    let _ = std::fs::remove_dir_all(&directory);
    let _ = std::fs::remove_file(&state);
}

#[test]
fn global_short_t_and_i_keep_command_local_meanings() {
    // -t before and after a command without its own -t is global --terse.
    for args in [
        &["-t", "repos"][..],
        &["repos", "-t"][..],
        &["--terse", "repos"][..],
    ] {
        let output = run_saku(args, None);
        assert!(
            output.status.success(),
            "saku {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("repo-oss|Yes|Yes|"), "stdout: {stdout}");
        assert!(!stdout.contains("Alias"), "stdout: {stdout}");
    }

    // Commands that own -t (package/service type) keep it.
    let typed = run_json(&["--json", "packages", "-t", "package"], None);
    assert!(!typed["packages"].as_array().unwrap().is_empty());
    let search_type = run_json(&["--json", "search", "-t", "package", "vim"], None);
    assert!(
        search_type["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|package| package["name"] == "vim")
    );
    // Invalid local -t values are still rejected by the command option.
    let invalid = run_saku(&["search", "-t", "not-a-kind", "vim"], None);
    assert!(!invalid.status.success());

    // -i before a command is global --ignore-unknown.
    let ignored = run_saku(&["-i", "info", "no-such-package"], None);
    assert!(
        ignored.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ignored.stderr)
    );
    assert!(String::from_utf8_lossy(&ignored.stdout).contains("No matching items found."));

    // After `info` (no local -i), -i is still --ignore-unknown.
    let ignored_after = run_json(&["--json", "info", "-i", "vim", "no-such-package"], None);
    let names: Vec<&str> = after_names(&ignored_after);
    assert_eq!(names, ["vim"]);

    // Commands owning -i keep it for their local meaning.
    let search_installed = run_json_with_code(&["--json", "search", "-i", "htm"], None, 104);
    assert!(search_installed["packages"].as_array().unwrap().is_empty());
    let packages_installed = run_json(&["--json", "packages", "-i"], None);
    assert!(
        packages_installed["packages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|package| package["installed_version"].is_string())
    );
    // Explicit --ignore-unknown still works alongside command-local -i.
    let combined = run_json(
        &[
            "--json",
            "--ignore-unknown",
            "search",
            "-i",
            "vim",
            "nosuch",
        ],
        None,
    );
    assert!(combined["packages"].is_array());

    // Shell input goes through the same normalization.
    let shell = run_shell_stdin(&["shell"], "-t repos\nexit\n", None);
    assert!(shell.status.success());
    let stdout = String::from_utf8_lossy(&shell.stdout);
    assert!(stdout.contains("repo-oss|Yes|Yes|"), "stdout: {stdout}");
}

fn after_names(value: &Value) -> Vec<&str> {
    value["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .map(|package| package["name"].as_str().expect("package name"))
        .collect()
}

#[test]
fn ignore_unknown_skips_unknown_packages_in_transactions_and_downloads() {
    let without = run_saku(
        &[
            "--json",
            "install",
            "htop",
            "no-such-package",
            "--dry-run",
            "--no-refresh",
        ],
        None,
    );
    assert!(!without.status.success());
    assert_eq!(without.status.code(), Some(104));

    for args in [
        &[
            "--json",
            "--ignore-unknown",
            "install",
            "htop",
            "no-such-package",
            "--dry-run",
            "--no-refresh",
        ][..],
        &[
            "--json",
            "install",
            "htop",
            "no-such-package",
            "-i",
            "--dry-run",
            "--no-refresh",
        ][..],
    ] {
        let value = run_json(args, None);
        let actions = value["plan"]["actions"].as_array().unwrap();
        assert!(
            actions.iter().any(|action| action["name"] == "htop"),
            "{args:?}: {value}"
        );
        assert!(
            value["plan"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning.as_str().unwrap().contains("no-such-package")),
            "{args:?}: {value}"
        );
    }

    let downloaded = run_json(
        &[
            "--json",
            "-i",
            "download",
            "htop",
            "no-such-package",
            "--dry-run",
        ],
        None,
    );
    assert!(
        downloaded["plan"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action["name"] == "htop")
    );

    let update = run_json(
        &[
            "--json",
            "--ignore-unknown",
            "update",
            "vim",
            "no-such-package",
            "--dry-run",
            "--no-refresh",
        ],
        None,
    );
    assert!(
        update["plan"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action["name"] == "vim")
    );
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

#[test]
fn plus_content_scans_unrefreshed_disabled_repository_on_refresh_and_auto_refresh() {
    let base = temp_dir("plus-content-unrefreshed");
    let debug_repo = base.join("debug-repo");
    let other_repo = base.join("other-repo");
    write_plus_content_repo(&debug_repo, "debug");
    write_plus_content_repo(&other_repo, "other");
    let repos = base.join("repos.d");
    std::fs::create_dir_all(&repos).unwrap();
    std::fs::write(
        repos.join("disabled.repo"),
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
    let repos_str = repos.to_str().unwrap();
    let env = [("SAKU_REPOS_DIR", repos_str)];

    // Before a refresh the disabled repository has no cached content info, so
    // it is not enabled yet.
    let listed = run_saku_env(&["--json", "--plus-content", "debug", "repos"], None, &env);
    assert!(listed.status.success());
    let value: Value = serde_json::from_slice(&listed.stdout).unwrap();
    let entries = value["repos"].as_array().unwrap();
    assert!(entries.iter().all(|repo| repo["enabled"] == false));
    let searched = run_saku_env(
        &["--json", "--plus-content", "debug", "search", "htop"],
        None,
        &env,
    );
    assert_eq!(searched.status.code(), Some(104));
    let value: Value = serde_json::from_slice(&searched.stdout).unwrap();
    assert!(value["packages"].as_array().unwrap().is_empty());

    // Explicit refresh probes both unrefreshed disabled repositories, but only
    // the one whose content keywords match is refreshed/enabled.
    let refreshed = run_saku_env(
        &["--json", "--plus-content", "debug", "refresh"],
        None,
        &env,
    );
    assert!(
        refreshed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&refreshed.stderr)
    );
    let value: Value = serde_json::from_slice(&refreshed.stdout).unwrap();
    let aliases: Vec<&str> = value["refresh"]["repos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|repo| repo["alias"].as_str().unwrap())
        .collect();
    assert_eq!(aliases, ["repo-oss"]);

    // Automatic refresh before a transaction scans the unrefreshed repository
    // and makes its packages available for resolution.
    let install = run_saku_env(
        &[
            "--json",
            "--plus-content",
            "debug",
            "install",
            "htop",
            "--dry-run",
        ],
        None,
        &env,
    );
    assert!(
        install.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let value: Value = serde_json::from_slice(&install.stdout).unwrap();
    let actions = value["plan"]["actions"].as_array().unwrap();
    assert!(
        actions
            .iter()
            .any(|action| action["name"] == "htop" && action["repo"] == "repo-oss"),
        "actions: {actions:?}"
    );

    // Without automatic refresh the disabled repository is still ignored.
    let no_refresh = run_saku_env(
        &[
            "--json",
            "--plus-content",
            "debug",
            "--no-refresh",
            "install",
            "htop",
            "--dry-run",
        ],
        None,
        &env,
    );
    assert!(!no_refresh.status.success());

    // The non-matching disabled repository stays ignored before and after
    // automatic refresh.
    let nonmatching = run_saku_env(
        &[
            "--json",
            "--plus-content",
            "debug",
            "install",
            "firefox",
            "--dry-run",
        ],
        None,
        &env,
    );
    assert!(!nonmatching.status.success());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn plus_content_known_nonmatching_disabled_repository_stays_ignored() {
    let base = temp_dir("plus-content-nonmatching");
    let repos = base.join("repos.d");
    std::fs::create_dir_all(&repos).unwrap();
    // The repository name contains the keyword as a word, but only exact
    // repository specs or content keywords match.
    std::fs::write(
        repos.join("disabled.repo"),
        "[repo-oss]\n\
         name=debug tools\n\
         baseurl=http://example.test/other/\n\
         enabled=0\n\
         gpgcheck=0\n\
         autorefresh=1\n\
         content=other\n",
    )
    .unwrap();
    let repos_str = repos.to_str().unwrap();
    let env = [("SAKU_REPOS_DIR", repos_str)];

    let listed = run_saku_env(&["--json", "--plus-content", "debug", "repos"], None, &env);
    let value: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(value["repos"][0]["enabled"], false);

    let refreshed = run_saku_env(
        &["--json", "--plus-content", "debug", "refresh"],
        None,
        &env,
    );
    assert_eq!(refreshed.status.code(), Some(6));

    let install = run_saku_env(
        &[
            "--json",
            "--plus-content",
            "debug",
            "install",
            "htop",
            "--dry-run",
        ],
        None,
        &env,
    );
    assert!(!install.status.success());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn plus_content_enables_disabled_repositories_by_keyword_or_spec() {
    let repos = temp_dir("plus-content");
    std::fs::create_dir_all(&repos).unwrap();
    std::fs::write(
        repos.join("repo-oss.repo"),
        "[repo-oss]\n\
         name=Main Repository (OSS)\n\
         baseurl=http://download.opensuse.org/tumbleweed/repo/oss/\n\
         enabled=0\n\
         gpgcheck=1\n\
         autorefresh=1\n\
         content=debug\n",
    )
    .unwrap();
    let repos_str = repos.to_str().unwrap();

    let without = run_saku_env(
        &["--json", "search", "htop"],
        None,
        &[("SAKU_REPOS_DIR", repos_str)],
    );
    assert_eq!(without.status.code(), Some(104));
    let value: Value = serde_json::from_slice(&without.stdout).unwrap();
    assert!(value["packages"].as_array().unwrap().is_empty());

    // Keyword match (repeatable option) enables the disabled repository.
    let with_keyword = run_saku_env(
        &[
            "--json",
            "--plus-content",
            "other",
            "--plus-content",
            "debug",
            "search",
            "htop",
        ],
        None,
        &[("SAKU_REPOS_DIR", repos_str)],
    );
    assert!(
        with_keyword.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&with_keyword.stderr)
    );
    let value: Value = serde_json::from_slice(&with_keyword.stdout).unwrap();
    assert!(
        value["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|package| package["name"] == "htop")
    );

    // Exact repository spec match also works, including --repo selection.
    let with_spec = run_json(
        &[
            "--json",
            "--plus-content",
            "repo-oss",
            "--repo",
            "repo-oss",
            "packages",
            "--available",
        ],
        None,
    );
    assert!(
        with_spec["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|package| package["name"] == "htop")
    );

    // Listing shows temporarily enabled repositories and refresh includes them.
    let listed = run_saku_env(
        &["--json", "--plus-content", "debug", "repos"],
        None,
        &[("SAKU_REPOS_DIR", repos_str)],
    );
    let value: Value = serde_json::from_slice(&listed.stdout).unwrap();
    let oss = value["repos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|repo| repo["alias"] == "repo-oss")
        .unwrap();
    assert_eq!(oss["enabled"], true);

    let refreshed = run_saku_env(
        &["--json", "--plus-content", "debug", "refresh"],
        None,
        &[("SAKU_REPOS_DIR", repos_str)],
    );
    assert!(refreshed.status.success());
    let value: Value = serde_json::from_slice(&refreshed.stdout).unwrap();
    assert!(
        value["refresh"]["repos"]
            .as_array()
            .unwrap()
            .iter()
            .any(|repo| repo["alias"] == "repo-oss")
    );

    let _ = std::fs::remove_dir_all(&repos);
}

#[test]
fn no_cd_and_no_remote_ignore_repositories_by_url_scheme() {
    let repos = temp_dir("scheme-filter");
    std::fs::create_dir_all(&repos).unwrap();
    std::fs::write(
        repos.join("schemes.repo"),
        "[local]\n\
         name=Local\n\
         baseurl=file:///var/cache/local-repo/\n\
         enabled=1\n\
         autorefresh=0\n\
         [remote]\n\
         name=Remote\n\
         baseurl=http://example.test/repo/\n\
         enabled=1\n\
         autorefresh=0\n\
         [cdrom]\n\
         name=CD\n\
         baseurl=cd:///?devices=/dev/sr0\n\
         enabled=1\n\
         autorefresh=0\n\
         [dvdrom]\n\
         name=DVD\n\
         baseurl=dvd:///?devices=/dev/sr1\n\
         enabled=1\n\
         autorefresh=0\n",
    )
    .unwrap();
    let repos_str = repos.to_str().unwrap();
    let refresh_aliases = |extra: &[&str]| -> Vec<String> {
        let mut args = vec!["--json"];
        args.extend_from_slice(extra);
        args.push("refresh");
        let output = run_saku_env(&args, None, &[("SAKU_REPOS_DIR", repos_str)]);
        assert!(
            output.status.success(),
            "saku {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        let mut aliases: Vec<String> = value["refresh"]["repos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|repo| repo["alias"].as_str().unwrap().to_string())
            .collect();
        aliases.sort();
        aliases
    };
    assert_eq!(refresh_aliases(&[]), ["cdrom", "dvdrom", "local", "remote"]);
    assert_eq!(refresh_aliases(&["--no-cd"]), ["local", "remote"]);
    assert_eq!(
        refresh_aliases(&["--no-remote"]),
        ["cdrom", "dvdrom", "local"]
    );
    assert_eq!(refresh_aliases(&["--no-cd", "--no-remote"]), ["local"]);

    // Repository listing keeps the configured repositories, like zypper.
    let listed = run_saku_env(
        &["--json", "--no-cd", "--no-remote", "repos"],
        None,
        &[("SAKU_REPOS_DIR", repos_str)],
    );
    let value: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(value["repos"].as_array().unwrap().len(), 4);

    // Ignored repositories do not contribute packages to queries.
    let searched = run_json_with_code(&["--json", "--no-remote", "search", "htop"], None, 104);
    assert!(searched["packages"].as_array().unwrap().is_empty());
    let installed_only = run_json(&["--json", "--no-remote", "search", "-i", "vim"], None);
    assert!(
        installed_only["packages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|package| package["repo"] == "@System")
    );

    let _ = std::fs::remove_dir_all(&repos);
}

#[test]
fn disable_repositories_and_system_resolvables_match_zypper() {
    // --disable-repositories keeps installed packages but no repository data.
    let installed = run_json(
        &[
            "--json",
            "--disable-repositories",
            "packages",
            "--installed",
        ],
        None,
    );
    let packages = installed["packages"].as_array().unwrap();
    assert!(!packages.is_empty());
    assert!(packages.iter().all(|package| package["repo"] == "@System"));
    assert!(packages.iter().any(|package| package["name"] == "vim"));

    let available = run_json_with_code(
        &["--json", "--disable-repositories", "search", "htop"],
        None,
        104,
    );
    assert!(available["packages"].as_array().unwrap().is_empty());

    let installed_search = run_json(&["--json", "--disable-repositories", "search", "vim"], None);
    assert!(
        installed_search["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|package| package["name"] == "vim" && package["repo"] == "@System")
    );

    let install = run_saku(
        &[
            "--disable-repositories",
            "install",
            "htop",
            "--dry-run",
            "--no-refresh",
        ],
        None,
    );
    assert!(!install.status.success());

    // The configured repositories are still listed for repository management.
    let repos = run_json(&["--json", "--disable-repositories", "repos"], None);
    assert_eq!(repos["repos"].as_array().unwrap().len(), 2);

    // --disable-system-resolvables ignores installed packages.
    let none = run_json(
        &[
            "--json",
            "--disable-system-resolvables",
            "packages",
            "--installed",
        ],
        None,
    );
    assert!(none["packages"].as_array().unwrap().is_empty());
    let search_installed = run_json_with_code(
        &[
            "--json",
            "--disable-system-resolvables",
            "search",
            "-i",
            "vim",
        ],
        None,
        104,
    );
    assert!(search_installed["packages"].as_array().unwrap().is_empty());
    let listing = run_json(
        &["--json", "--disable-system-resolvables", "search", "vim"],
        None,
    );
    let vim = listing["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["name"] == "vim")
        .unwrap();
    assert!(vim["installed_version"].is_null());
    let licenses = run_json(
        &["--json", "--disable-system-resolvables", "licenses"],
        None,
    );
    assert!(licenses["packages"].as_array().unwrap().is_empty());
}

#[test]
fn cache_and_services_directory_options_are_observed_by_mock() {
    let services = temp_dir("servicesd");
    std::fs::create_dir_all(&services).unwrap();
    std::fs::write(
        services.join("demo.service"),
        "[demo]\n\
         name = Demo Service\n\
         url = https://example.test/repoindex.xml\n\
         type = RIS\n\
         enabled = 1\n\
         autorefresh = 1\n\
         repostoenable = repo-a repo-b\n\
         repostodisable = repo-c\n",
    )
    .unwrap();
    let services_str = services.to_str().unwrap();
    let listed = run_saku_env(
        &["--json", "--servicesd-dir", services_str, "services"],
        None,
        &[],
    );
    assert!(
        listed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let value: Value = serde_json::from_slice(&listed.stdout).unwrap();
    let service = &value["services"][0];
    assert_eq!(service["alias"], "demo");
    assert_eq!(service["name"], "Demo Service");
    assert_eq!(service["url"], "https://example.test/repoindex.xml");
    assert_eq!(service["enabled"], true);
    assert_eq!(service["autorefresh"], true);
    assert_eq!(
        service["repos_to_enable"],
        serde_json::json!(["repo-a", "repo-b"])
    );
    assert_eq!(service["repos_to_disable"], serde_json::json!(["repo-c"]));

    // --pkg-cache-dir receives fabricated package downloads.
    let pkg_cache = temp_dir("pkg-cache");
    let state = temp_state("pkg-cache");
    let pkg_cache_str = pkg_cache.to_str().unwrap();
    let install = run_saku(
        &[
            "--json",
            "--pkg-cache-dir",
            pkg_cache_str,
            "install",
            "htop",
            "--download-only",
            "--yes",
            "--no-refresh",
        ],
        Some(&state),
    );
    assert!(
        install.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let mut found = false;
    let mut pending = vec![pkg_cache.clone()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("htop-"))
            {
                found = true;
            }
        }
    }
    assert!(found, "downloaded rpm missing under --pkg-cache-dir");

    let _ = std::fs::remove_dir_all(&pkg_cache);
    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_dir_all(&services);
}

#[test]
fn subcommand_lists_and_executes_saku_helpers() {
    use std::os::unix::fs::PermissionsExt;

    let bin = temp_dir("subcommand-bin");
    let execdir = temp_dir("subcommand-exec");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&execdir).unwrap();

    let helper = execdir.join("saku-hello");
    std::fs::write(&helper, "#!/bin/sh\necho \"hello:$*\"\nexit 7\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();

    // A helper on $PATH is listed with its path and is executable.
    let path_helper = bin.join("saku-pathtool");
    std::fs::write(&path_helper, "#!/bin/sh\necho \"path:$*\"\n").unwrap();
    std::fs::set_permissions(&path_helper, std::fs::Permissions::from_mode(0o755)).unwrap();

    let execdir_str = execdir.to_str().unwrap();
    let bin_str = bin.to_str().unwrap();
    let base_path = std::env::var("PATH").unwrap_or_default();
    let path_with_bin = format!("{bin_str}:{base_path}");

    let listed = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["subcommand"])
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("PATH", &path_with_bin)
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(stdout.contains("Available saku subcommands in"), "{stdout}");
    assert!(stdout.contains(execdir_str), "{stdout}");
    assert!(stdout.contains("hello"), "{stdout}");
    assert!(stdout.contains("pathtool"), "{stdout}");
    assert!(
        stdout.contains(&path_helper.display().to_string()),
        "{stdout}"
    );

    let json = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["--json", "subcommand"])
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("PATH", &path_with_bin)
        .output()
        .unwrap();
    assert!(json.status.success());
    let value: Value = serde_json::from_slice(&json.stdout).unwrap();
    let names: Vec<&str> = value["subcommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"hello"));
    assert!(names.contains(&"pathtool"));

    // Execution forwards arguments and preserves the helper's exit code.
    let run = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["hello", "one", "two"])
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("SAKU_SUBCOMMAND_SEARCH_PATH", "0")
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "hello:one two");

    let path_run = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["pathtool", "--flag"])
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("PATH", &path_with_bin)
        .output()
        .unwrap();
    assert!(path_run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&path_run.stdout).trim(),
        "path:--flag"
    );

    // $PATH lookup can be disabled; execdir helpers still work.
    let disabled_path = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["subcommand"])
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("SAKU_SUBCOMMAND_SEARCH_PATH", "0")
        .env("PATH", &path_with_bin)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&disabled_path.stdout);
    assert!(stdout.contains("hello"), "{stdout}");
    assert!(!stdout.contains("pathtool"), "{stdout}");
    assert!(stdout.contains("disabled"), "{stdout}");

    // Helpers cannot shadow built-in commands.
    let shadow = execdir.join("saku-repos");
    std::fs::write(&shadow, "#!/bin/sh\necho shadowed\n").unwrap();
    std::fs::set_permissions(&shadow, std::fs::Permissions::from_mode(0o755)).unwrap();
    let builtin = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["--json", "repos"])
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("SAKU_SUBCOMMAND_SEARCH_PATH", "0")
        .output()
        .unwrap();
    assert!(builtin.status.success());
    let value: Value = serde_json::from_slice(&builtin.stdout).unwrap();
    assert!(value["repos"].is_array());

    // A non-executable helper is reported with shell exit code 126.
    let broken = execdir.join("saku-broken");
    std::fs::write(&broken, "#!/bin/sh\necho broken\n").unwrap();
    std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o644)).unwrap();
    let denied = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["broken"])
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("SAKU_SUBCOMMAND_SEARCH_PATH", "0")
        .output()
        .unwrap();
    assert_eq!(denied.status.code(), Some(126));

    // Global options before a helper are rejected like zypper (exit 3),
    // rather than parsed by saku or forwarded to the helper.
    for global in [
        vec!["--json", "hello", "one"],
        vec!["--pkg-cache-dir", "/tmp/saku-subcommand", "hello"],
        vec!["-q", "-v", "hello", "one"],
    ] {
        let rejected = Command::new(env!("CARGO_BIN_EXE_saku"))
            .args(&global)
            .env("SAKU_REPOS_DIR", REPOS_DIR)
            .env("SAKU_SUBCOMMAND_DIR", execdir_str)
            .env("PATH", &path_with_bin)
            .output()
            .unwrap();
        assert_eq!(
            rejected.status.code(),
            Some(3),
            "{global:?}: {}",
            String::from_utf8_lossy(&rejected.stderr)
        );
        let stderr = String::from_utf8_lossy(&rejected.stderr);
        assert!(
            stderr.contains("Subcommand saku-hello does not support saku global options."),
            "{global:?}: {stderr}"
        );
        assert!(
            !String::from_utf8_lossy(&rejected.stdout).contains("hello:"),
            "helper must not run with global options: {global:?}"
        );
    }

    // Unknown flags stay syntax errors instead of being treated as a helper
    // invocation with global options.
    let unknown = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["--quality-option", "hello"])
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("PATH", &path_with_bin)
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(2));

    // `saku help <helper>` shows the helper's manual page via `man`.
    let man = bin.join("man");
    std::fs::write(&man, "#!/bin/sh\necho \"manual:$1\"\n").unwrap();
    std::fs::set_permissions(&man, std::fs::Permissions::from_mode(0o755)).unwrap();
    let manual = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["help", "hello"])
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("PATH", &path_with_bin)
        .output()
        .unwrap();
    assert!(manual.status.success());
    assert_eq!(
        String::from_utf8_lossy(&manual.stdout).trim(),
        "manual:saku-hello"
    );
    let help_flag = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["--help", "hello"])
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("PATH", &path_with_bin)
        .output()
        .unwrap();
    assert!(help_flag.status.success());
    assert_eq!(
        String::from_utf8_lossy(&help_flag.stdout).trim(),
        "manual:saku-hello"
    );
    let version_flag = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["--version", "hello"])
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("PATH", &path_with_bin)
        .output()
        .unwrap();
    assert!(version_flag.status.success());
    assert!(
        String::from_utf8_lossy(&version_flag.stdout).contains("saku "),
        "{}",
        String::from_utf8_lossy(&version_flag.stdout)
    );

    // A non-executable helper is not a subcommand, so help reports it as an
    // unknown command (syntax error) like zypper.
    let missing = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["help", "broken"])
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("PATH", &path_with_bin)
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));

    // Helpers cannot be executed from `saku shell`; the shell reports the
    // zypper-style error and returns exit code 3.
    let mut shell = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["shell"])
        .env("SAKU_REPOS_DIR", REPOS_DIR)
        .env("SAKU_SUBCOMMAND_DIR", execdir_str)
        .env("SAKU_SUBCOMMAND_SEARCH_PATH", "0")
        .env("PATH", &path_with_bin)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    shell
        .stdin
        .take()
        .unwrap()
        .write_all(b"hello one\nexit\n")
        .unwrap();
    let shell = shell.wait_with_output().unwrap();
    assert_eq!(shell.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&shell.stderr)
            .contains("shell does not support execution of subcommands."),
        "{}",
        String::from_utf8_lossy(&shell.stderr)
    );
    assert!(!String::from_utf8_lossy(&shell.stdout).contains("hello:"));

    let _ = std::fs::remove_dir_all(&bin);
    let _ = std::fs::remove_dir_all(&execdir);
}

#[test]
fn zypper_exit_codes_for_unknown_capabilities_repos_and_refresh() {
    // Missing capabilities/packages report zypper's informational 104.
    for args in [
        &["--json", "info", "no-such-package"][..],
        &[
            "--json",
            "install",
            "no-such-package",
            "--dry-run",
            "--no-refresh",
        ],
        &[
            "--json",
            "reinstall",
            "no-such-package",
            "--dry-run",
            "--no-refresh",
        ],
        &[
            "--json",
            "remove",
            "no-such-package",
            "--dry-run",
            "--no-refresh",
        ],
        &[
            "--json",
            "update",
            "no-such-package",
            "--dry-run",
            "--no-refresh",
        ],
        &[
            "--json",
            "download",
            "no-such-package",
            "--dry-run",
            "--no-refresh",
        ],
        &[
            "--json",
            "download",
            "--all-matches",
            "no-such-package",
            "--dry-run",
            "--no-refresh",
        ],
        &[
            "--json",
            "source-install",
            "no-such-package",
            "--dry-run",
            "--no-refresh",
        ],
        &[
            "--json",
            "install",
            "-t",
            "patch",
            "no-such-patch",
            "--dry-run",
            "--no-refresh",
        ],
    ] {
        let output = run_saku(args, None);
        assert_eq!(
            output.status.code(),
            Some(104),
            "saku {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("no-such"),
            "saku {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Search with no matches exits 104 unless --ignore-unknown is given.
    let search = run_saku(&["--json", "search", "no-such-package"], None);
    assert_eq!(search.status.code(), Some(104));
    let value: Value = serde_json::from_slice(&search.stdout).unwrap();
    assert!(value["packages"].as_array().unwrap().is_empty());
    let ignored = run_saku(
        &["--ignore-unknown", "--json", "search", "no-such-package"],
        None,
    );
    assert!(ignored.status.success());
    let value: Value = serde_json::from_slice(&ignored.stdout).unwrap();
    assert!(value["packages"].as_array().unwrap().is_empty());

    // Unknown repository specs and invalid arguments exit 3.
    for args in [
        &["--json", "--repo", "no-such-repo", "repos"][..],
        &["--json", "modifyrepo", "no-such-repo", "--priority", "1"],
        &["--json", "rmrepo", "no-such-repo"],
        &["--json", "renamerepo", "no-such-repo", "new-name"],
        &["--json", "refresh", "no-such-repo"],
        &["--json", "clean", "no-such-repo"],
        &[
            "--json",
            "update",
            "--from",
            "no-such-repo",
            "--dry-run",
            "--no-refresh",
        ],
        &["modifyrepo", "repo-oss", "--enable", "--disable"],
        &["modifyrepo", "repo-oss"],
    ] {
        let output = run_saku(args, None);
        assert_eq!(
            output.status.code(),
            Some(3),
            "saku {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    // Existing repositories/services are libzypp-style errors (4).
    let duplicate_repo = run_saku(
        &[
            "--json",
            "addrepo",
            "https://example.test/repo/",
            "repo-oss",
        ],
        None,
    );
    assert_eq!(duplicate_repo.status.code(), Some(4));
    let duplicate_rename = run_saku(&["--json", "renamerepo", "repo-oss", "repo-update"], None);
    assert_eq!(duplicate_rename.status.code(), Some(4));

    // No configured/enabled repositories exit 6 for repos and refresh.
    let empty_repos = temp_dir("empty-repos");
    std::fs::create_dir_all(&empty_repos).unwrap();
    let empty_repos_str = empty_repos.to_str().unwrap();
    let listed = run_saku_env(
        &["--json", "repos"],
        None,
        &[("SAKU_REPOS_DIR", empty_repos_str)],
    );
    assert_eq!(listed.status.code(), Some(6));
    let value: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(value["repos"].as_array().unwrap().is_empty());
    let refreshed = run_saku_env(
        &["--json", "refresh"],
        None,
        &[("SAKU_REPOS_DIR", empty_repos_str)],
    );
    assert_eq!(refreshed.status.code(), Some(6));
    assert!(
        String::from_utf8_lossy(&refreshed.stderr).contains("no enabled repositories"),
        "stderr: {}",
        String::from_utf8_lossy(&refreshed.stderr)
    );
    let _ = std::fs::remove_dir_all(&empty_repos);

    let disabled_repos = temp_dir("disabled-repos");
    std::fs::create_dir_all(&disabled_repos).unwrap();
    std::fs::write(
        disabled_repos.join("disabled.repo"),
        "[disabled]\nname=Disabled\nbaseurl=https://example.test/repo/\nenabled=0\nautorefresh=0\n",
    )
    .unwrap();
    let disabled_repos_str = disabled_repos.to_str().unwrap();
    let refreshed = run_saku_env(
        &["--json", "refresh"],
        None,
        &[("SAKU_REPOS_DIR", disabled_repos_str)],
    );
    assert_eq!(refreshed.status.code(), Some(6));
    let _ = std::fs::remove_dir_all(&disabled_repos);

    // Explicit refresh failures are libzypp errors (4).
    let failed = run_saku_env(
        &["--json", "refresh"],
        None,
        &[("SAKU_MOCK_REFRESH_FAIL", "1")],
    );
    assert_eq!(failed.status.code(), Some(4));
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("could not be refreshed"),
        "stderr: {}",
        String::from_utf8_lossy(&failed.stderr)
    );
    let value: Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert!(
        value["refresh"]["repos"]
            .as_array()
            .unwrap()
            .iter()
            .all(|repo| repo["error"].is_string())
    );

    // Automatic refresh failures continue but report informational 106.
    let skipped = run_saku_env(
        &["--json", "install", "htop", "--dry-run"],
        None,
        &[("SAKU_MOCK_REFRESH_FAIL", "1")],
    );
    assert_eq!(
        skipped.status.code(),
        Some(106),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&skipped.stdout),
        String::from_utf8_lossy(&skipped.stderr)
    );
    let value: Value = serde_json::from_slice(&skipped.stdout).unwrap();
    assert!(
        value["plan"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action["name"] == "htop")
    );
    let no_refresh = run_saku_env(
        &["--json", "install", "htop", "--dry-run", "--no-refresh"],
        None,
        &[("SAKU_MOCK_REFRESH_FAIL", "1")],
    );
    assert!(no_refresh.status.success());

    // Shell mode propagates command exit codes.
    let shell_104 = run_shell_stdin(&["shell"], "search no-such-package\nexit\n", None);
    assert_eq!(shell_104.status.code(), Some(104));
    let shell_3 = run_shell_stdin(
        &["shell"],
        "modifyrepo repo-oss --enable --disable\nexit\n",
        None,
    );
    assert_eq!(shell_3.status.code(), Some(3));
}
