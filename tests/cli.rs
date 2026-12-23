#![cfg(feature = "mock")]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

fn saku(args: &[&str]) -> Value {
    run_saku(args, None)
}

fn run_saku_raw(args: &[&str], state: Option<&Path>) -> std::process::Output {
    let repos_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");
    let mut command = Command::new(env!("CARGO_BIN_EXE_saku"));
    command.args(args).env("SAKU_REPOS_DIR", repos_dir);
    if let Some(state) = state {
        command.env("SAKU_MOCK_STATE", state);
    }
    command.output().expect("failed to run saku")
}

fn run_raw(args: &[&str]) -> std::process::Output {
    run_saku_raw(args, None)
}

fn run_saku(args: &[&str], state: Option<&Path>) -> Value {
    let repos_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");
    let mut command = Command::new(env!("CARGO_BIN_EXE_saku"));
    command.args(args).env("SAKU_REPOS_DIR", repos_dir);
    if let Some(state) = state {
        command.env("SAKU_MOCK_STATE", state);
    }

    let output = command.output().expect("failed to run saku");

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

fn run_json_with_code(args: &[&str], code: i32) -> Value {
    let output = run_raw(args);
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

fn run_saku_stdin(args: &[&str], input: &str, state: Option<&Path>) -> std::process::Output {
    let repos_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");
    let mut command = Command::new(env!("CARGO_BIN_EXE_saku"));
    command
        .args(args)
        .env("SAKU_REPOS_DIR", repos_dir)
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

fn temp_state(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "saku-mock-{name}-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&path);
    path
}

fn temp_root(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "saku-mock-root-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

#[test]
fn repos_json_lists_seeded_repositories() {
    let value = saku(&["--json", "repos"]);
    let repos = value["repos"].as_array().expect("repos array");

    assert!(repos.iter().any(|repo| repo["alias"] == "repo-oss"));
    assert!(repos.iter().any(|repo| repo["alias"] == "repo-update"));
}

#[test]
fn gpg_auto_import_keys_option_is_global() {
    let before = saku(&["--json", "--gpg-auto-import-keys", "repos"]);
    assert!(before["repos"].is_array());

    let after = saku(&["--json", "repos", "--gpg-auto-import-keys"]);
    assert!(after["repos"].is_array());
}

#[test]
fn repo_filter_hides_other_repositories() {
    let value = saku(&["--json", "--repo", "repo-oss", "repos"]);
    let repos = value["repos"].as_array().expect("repos array");
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["alias"], "repo-oss");

    let value = saku(&["--json", "search", "vim", "--repo", "repo-oss"]);
    assert!(
        value["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "vim")
    );

    let value = run_json_with_code(&["--json", "search", "firefox", "--repo", "repo-oss"], 104);
    assert!(value["packages"].as_array().unwrap().is_empty());

    let value = saku(&["--json", "--repo", "repo-update", "packages", "--available"]);
    let packages = value["packages"].as_array().unwrap();
    assert!(packages.iter().any(|p| p["name"] == "firefox"));
    assert!(packages.iter().all(|p| p["repo"] == "repo-update"));
}

#[test]
fn repo_filter_accepts_name_number_and_uri() {
    for spec in [
        "repo-oss",
        "Main Repository (OSS)",
        "1",
        "#1",
        "http://download.opensuse.org/tumbleweed/repo/oss/",
    ] {
        let value = saku(&["--json", "--repo", spec, "repos"]);
        let repos = value["repos"].as_array().expect("repos array");
        assert_eq!(repos.len(), 1, "spec {spec}");
        assert_eq!(repos[0]["alias"], "repo-oss", "spec {spec}");
    }

    let repos_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");
    let output = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["--repo", "no-such-repo", "repos"])
        .env("SAKU_REPOS_DIR", repos_dir)
        .output()
        .expect("failed to run saku");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no-such-repo"));
}

#[test]
fn from_restricts_install_candidates() {
    let value = saku(&[
        "--json",
        "install",
        "firefox",
        "--from",
        "repo-update",
        "--dry-run",
    ]);
    let action = &value["plan"]["actions"][0];
    assert_eq!(action["name"], "firefox");
    assert_eq!(action["repo"], "repo-update");

    let value = saku(&[
        "--json",
        "install",
        "htop",
        "--from",
        "repo-oss",
        "--from",
        "repo-update",
        "--dry-run",
    ]);
    let action = &value["plan"]["actions"][0];
    assert_eq!(action["name"], "htop");
    assert_eq!(action["repo"], "repo-oss");

    let repos_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");
    let output = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args([
            "--json",
            "install",
            "firefox",
            "--from",
            "repo-oss",
            "--dry-run",
        ])
        .env("SAKU_REPOS_DIR", repos_dir)
        .output()
        .expect("failed to run saku");
    assert!(!output.status.success(), "firefox is not in repo-oss");
    assert!(String::from_utf8_lossy(&output.stderr).contains("firefox"));
}

#[test]
fn from_restricts_dup_and_update_candidates() {
    let value = saku(&["--json", "dup", "--from", "repo-oss", "--dry-run"]);
    let actions = value["plan"]["actions"].as_array().expect("actions array");
    assert!(actions.iter().any(|a| a["name"] == "vim"));
    assert!(actions.iter().all(|a| a["repo"] == "repo-oss"));
    assert!(!actions.iter().any(|a| a["name"] == "kernel-default"));

    let value = saku(&["--json", "update", "--from", "repo-oss", "--dry-run"]);
    let actions = value["plan"]["actions"].as_array().expect("actions array");
    assert!(actions.iter().any(|a| a["name"] == "vim"));
    assert!(actions.iter().all(|a| a["repo"] == "repo-oss"));
    assert!(!actions.iter().any(|a| a["name"] == "kernel-default"));

    let value = saku(&["--json", "update", "--from", "repo-update", "--dry-run"]);
    let actions = value["plan"]["actions"].as_array().expect("actions array");
    assert!(actions.iter().any(|a| a["name"] == "kernel-default"));
    assert!(actions.iter().all(|a| a["repo"] == "repo-update"));
    assert!(!actions.iter().any(|a| a["name"] == "vim"));

    let repos_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");
    let output = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["--json", "update", "--from", "no-such-repo", "--dry-run"])
        .env("SAKU_REPOS_DIR", repos_dir)
        .output()
        .expect("failed to run saku");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no-such-repo"));
}

#[test]
fn no_refresh_option_is_global() {
    let before = saku(&["--json", "--no-refresh", "install", "htop", "--dry-run"]);
    assert_eq!(before["dry_run"], true);
    let after = saku(&["--json", "install", "htop", "--dry-run", "--no-refresh"]);
    assert_eq!(after["dry_run"], true);
    let update = saku(&["--json", "update", "--dry-run", "--no-refresh"]);
    assert_eq!(update["dry_run"], true);
    let dup = saku(&["--json", "dup", "--dry-run", "--no-refresh"]);
    assert_eq!(dup["dry_run"], true);
}

#[test]
fn repos_export_writes_zypper_style_repo_file() {
    let target = std::env::temp_dir().join(format!("saku-export-test-{}.repo", std::process::id()));
    let value = saku(&["--json", "repos", "--export", target.to_str().unwrap()]);

    assert_eq!(value["exported"], 2);
    assert_eq!(value["path"].as_str().unwrap(), target.to_str().unwrap());

    let text = std::fs::read_to_string(&target).unwrap();
    assert!(text.contains("[repo-oss]"));
    assert!(text.contains("[repo-update]"));
    assert!(text.contains("baseurl = http://download.opensuse.org/tumbleweed/repo/oss/"));
    assert!(text.contains("gpgcheck = 1"));
    std::fs::remove_file(&target).unwrap();
}

#[test]
fn repos_export_refuses_overwriting_existing_file() {
    let target =
        std::env::temp_dir().join(format!("saku-export-clash-{}.repo", std::process::id()));
    std::fs::write(&target, b"existing").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["--json", "repos", "--export", target.to_str().unwrap()])
        .env(
            "SAKU_REPOS_DIR",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d"),
        )
        .output()
        .expect("failed to run saku");

    assert!(
        !output.status.success(),
        "export should refuse to overwrite\nstdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("refusing to overwrite"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The previous export content is untouched.
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "existing");
    std::fs::remove_file(&target).unwrap();
}

#[test]
fn addrepo_parses_repo_file() {
    let repo_file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/gitea.repo");
    let value = saku(&["--json", "addrepo", repo_file]);
    let repo = &value["repo"];

    assert_eq!(repo["alias"], "gitea-imnyang");
    assert_eq!(repo["name"], "imnyang - git.mizuki.guru");
    assert_eq!(
        repo["url"],
        "https://git.mizuki.guru/api/packages/imnyang/rpm"
    );
    assert_eq!(
        repo["gpgkey"],
        "https://git.mizuki.guru/api/packages/imnyang/rpm/repository.key"
    );
    assert_eq!(repo["autorefresh"], false);
    assert_eq!(repo["keeppackages"], false);

    let value = saku(&["--json", "addrepo", repo_file, "rpm", "-f", "-k"]);
    assert_eq!(value["repo"]["alias"], "rpm");
    assert_eq!(value["repo"]["autorefresh"], true);
    assert_eq!(value["repo"]["keeppackages"], true);
}

#[test]
fn addrepo_flags_set_refresh_and_keeppackages() {
    let value = saku(&[
        "--json",
        "addrepo",
        "https://example.test/repo/",
        "example",
        "--refresh",
        "--keeppackages",
    ]);
    let repo = &value["repo"];
    assert_eq!(repo["alias"], "example");
    assert_eq!(repo["autorefresh"], true);
    assert_eq!(repo["keeppackages"], true);

    let value = saku(&["--json", "ar", "https://example.test/other/", "other"]);
    assert_eq!(value["repo"]["autorefresh"], false);
    assert_eq!(value["repo"]["keeppackages"], false);
}

#[test]
fn modifyrepo_updates_repository_properties() {
    let value = saku(&[
        "--json",
        "mr",
        "repo-oss",
        "--name",
        "Renamed",
        "--disable",
        "--no-check",
        "--priority",
        "42",
        "--keep-packages",
        "--no-refresh",
    ]);
    let repo = &value["repo"];
    assert_eq!(repo["alias"], "repo-oss");
    assert_eq!(repo["name"], "Renamed");
    assert_eq!(repo["enabled"], false);
    assert_eq!(repo["gpg_check"], false);
    assert_eq!(repo["priority"], 42);
    assert_eq!(repo["keeppackages"], true);
    assert_eq!(repo["autorefresh"], false);

    let value = saku(&[
        "--json",
        "modifyrepo",
        "repo-update",
        "--enable",
        "--check",
        "--refresh",
        "--no-keep-packages",
    ]);
    let repo = &value["repo"];
    assert_eq!(repo["enabled"], true);
    assert_eq!(repo["gpg_check"], true);
    assert_eq!(repo["autorefresh"], true);
    assert_eq!(repo["keeppackages"], false);

    let value = saku(&["--json", "modifyrepo", "repo-oss", "--no-refresh"]);
    assert_eq!(value["repo"]["autorefresh"], false);

    let repos_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");
    let output = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["--json", "modifyrepo", "no-such-repo", "--priority", "1"])
        .env("SAKU_REPOS_DIR", repos_dir)
        .output()
        .expect("failed to run saku");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no-such-repo"));
}

#[test]
fn what_provides_lists_packages_for_capabilities() {
    let value = saku(&["--json", "what-provides", "vim"]);
    let packages = value["packages"].as_array().expect("packages array");
    assert!(packages.iter().any(|package| package["name"] == "vim"));

    let value = saku(&["--json", "wp", "vi"]);
    let packages = value["packages"].as_array().expect("packages array");
    assert!(packages.iter().any(|package| package["name"] == "vim"));

    let repos_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");
    let output = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["--json", "what-provides", "no-such-capability"])
        .env("SAKU_REPOS_DIR", repos_dir)
        .output()
        .expect("failed to run saku");
    assert_eq!(output.status.code(), Some(104));
    let value: Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
    assert!(
        value["packages"]
            .as_array()
            .expect("packages array")
            .is_empty()
    );
}

#[test]
fn search_installed_only_filters_results() {
    let value = saku(&["--json", "search", "vim", "--installed-only"]);
    let packages = value["packages"].as_array().expect("packages array");
    assert!(packages.iter().any(|package| package["name"] == "vim"));
    assert!(
        packages
            .iter()
            .all(|package| package["installed_version"].is_string())
    );

    let value = run_json_with_code(&["--json", "search", "git", "--installed-only"], 104);
    assert!(value["packages"].as_array().unwrap().is_empty());
}

#[test]
fn batch_queries_return_all_requested_items() {
    let value = saku(&["--json", "info", "vim", "git"]);
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["vim", "git"]);

    let value = saku(&["--json", "what-provides", "vi", "web_browser"]);
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["firefox", "vim"]);
}

#[test]
fn zypper_compatible_commands_and_aliases() {
    let updates = saku(&["--json", "packages", "--updates"]);
    let lu = saku(&["--json", "lu", "-a"]);
    assert_eq!(lu["packages"], updates["packages"]);
    let list_updates = saku(&["--json", "list-updates", "-a"]);
    assert_eq!(list_updates["packages"], updates["packages"]);

    let value = saku(&["--json", "show", "vim"]);
    assert_eq!(value["packages"][0]["name"], "vim");

    let patches = saku(&["--json", "list-patches", "--all"]);
    let pch = saku(&["--json", "pch"]);
    assert_eq!(pch["patches"], patches["patches"]);

    let output = run_raw(&["pchk"]);
    assert_eq!(output.status.code(), Some(101));
    assert!(String::from_utf8_lossy(&output.stdout).contains("patches needed"));

    for args in [
        &["--json", "pt"][..],
        &["--json", "patterns"],
        &["--json", "pd"],
        &["--json", "products"],
    ] {
        let value = saku(args);
        assert!(value["packages"].is_array(), "{args:?}");
    }

    let value = saku(&["--json", "nr", "repo-oss", "renamed-oss"]);
    assert_eq!(value["renamed"]["from"], "repo-oss");
    assert_eq!(value["renamed"]["to"], "renamed-oss");

    let value = saku(&["--json", "--no-refresh", "dist-upgrade", "--dry-run"]);
    assert_eq!(value["dry_run"], true);
}

#[test]
fn zypper_compatible_short_options_and_global_flags() {
    let installed = saku(&["--json", "search", "-i", "vim"]);
    assert!(
        installed["packages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|package| package["installed_version"].is_string())
    );
    let not_installed = saku(&["--json", "search", "-u", "git"]);
    assert!(
        not_installed["packages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|package| package["installed_version"].is_null())
    );
    let installed = saku(&["--json", "pa", "-i"]);
    assert!(!installed["packages"].as_array().unwrap().is_empty());

    let state = std::env::temp_dir().join(format!(
        "saku-mock-noninteractive-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&state);
    let value = run_saku(
        &["--json", "-n", "install", "htop", "--no-refresh"],
        Some(&state),
    );
    assert_eq!(value["result"]["actions"], 1);
    let _ = std::fs::remove_file(&state);

    let root = std::env::temp_dir().join(format!("saku-mock-root-{}", std::process::id()));
    let value = saku(&["--json", "-R", root.to_str().unwrap(), "needs-rebooting"]);
    assert_eq!(value["reboot_required"], false);
    let value = saku(&[
        "--json",
        "--installroot",
        root.to_str().unwrap(),
        "needs-rebooting",
    ]);
    assert_eq!(value["reboot_required"], false);
}

#[test]
fn zypper_versioncmp_and_platform_commands() {
    let newer = run_raw(&["versioncmp", "2.0", "1.0"]);
    assert_eq!(newer.status.code(), Some(11));
    assert!(String::from_utf8_lossy(&newer.stdout).contains("is newer than"));

    let older = run_raw(&["vcmp", "1.0-1", "1.0-2"]);
    assert_eq!(older.status.code(), Some(12));
    assert!(String::from_utf8_lossy(&older.stdout).contains("is older than"));

    let same = run_raw(&["versioncmp", "1.0", "1.0"]);
    assert_eq!(same.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&same.stdout).contains("matches"));

    let matched = run_raw(&["versioncmp", "-m", "1.0", "1.0-5"]);
    assert_eq!(matched.status.code(), Some(0));

    let value = saku(&["--json", "system-architecture"]);
    assert_eq!(value["architecture"], std::env::consts::ARCH);

    let value = saku(&["--json", "targetos"]);
    assert!(
        value["target_os"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
}

#[test]
fn search_json_finds_packages() {
    let value = saku(&["--json", "search", "vim"]);
    let packages = value["packages"].as_array().expect("packages array");

    let vim = packages
        .iter()
        .find(|package| package["name"] == "vim")
        .expect("vim in search results");
    assert_eq!(vim["installed_version"], "9.0.1-1.1");
}

#[test]
fn install_dry_run_does_not_commit() {
    let value = saku(&["--json", "install", "htop", "--dry-run"]);

    assert_eq!(value["dry_run"], true);
    assert!(value["result"].is_null());
    let actions = value["plan"]["actions"].as_array().expect("actions array");
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0]["kind"], "install");
    assert_eq!(actions[0]["name"], "htop");
}

#[test]
fn install_commit_returns_report() {
    let value = saku(&["--json", "install", "htop", "--yes"]);

    assert_eq!(value["dry_run"], false);
    assert_eq!(value["result"]["actions"], 1);
    assert_eq!(value["plan"]["actions"][0]["name"], "htop");
}

#[test]
fn update_plan_contains_upgradable_packages() {
    let value = saku(&["--json", "dup", "--dry-run"]);
    let actions = value["plan"]["actions"].as_array().expect("actions array");

    assert!(
        actions
            .iter()
            .any(|action| action["name"] == "kernel-default" && action["kind"] == "upgrade")
    );
    assert!(
        actions
            .iter()
            .any(|action| action["name"] == "vim" && action["kind"] == "upgrade")
    );
}

#[test]
fn refresh_json_reports_package_counts() {
    let value = saku(&["--json", "refresh"]);
    let repos = value["refresh"]["repos"].as_array().expect("repos array");

    assert_eq!(repos.len(), 2);
    assert!(
        repos
            .iter()
            .all(|repo| repo["packages"].as_u64().unwrap_or(0) > 0)
    );
    assert!(repos.iter().all(|repo| repo["updated_packages"] == 0));
}

#[test]
fn clean_options_report_freed_bytes() {
    for args in [
        &["--json", "clean"][..],
        &["--json", "cc", "repo-oss"],
        &["--json", "clean", "-m"],
        &["--json", "clean", "-M", "repo-oss", "repo-update"],
        &["--json", "clean", "--all"],
    ] {
        let value = saku(args);
        assert_eq!(value["clean"]["freed_bytes"], 0, "{args:?}");
    }
}

#[test]
fn clean_unknown_repository_fails() {
    let repos_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");
    let output = Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(["clean", "no-such-repo"])
        .env("SAKU_REPOS_DIR", repos_dir)
        .output()
        .expect("failed to run saku");

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no-such-repo"));
}

#[test]
fn remove_not_installed_package_is_a_noop_with_warning() {
    let value = saku(&["--json", "remove", "firefox", "--dry-run"]);
    let plan = &value["plan"];

    assert_eq!(plan["actions"].as_array().unwrap().len(), 0);
    assert!(!plan["warnings"].as_array().unwrap().is_empty());
}

#[test]
fn install_remove_cycle_restores_installed_state() {
    let state = std::env::temp_dir().join(format!(
        "saku-mock-state-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&state);

    let before = installed_names(&run_saku(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));

    let installed = run_saku(
        &["--json", "install", "htop", "firefox", "--yes"],
        Some(&state),
    );
    assert_eq!(installed["result"]["actions"], 2);

    let after_install = installed_names(&run_saku(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert!(after_install.contains(&"htop".to_string()));
    assert!(after_install.contains(&"firefox".to_string()));

    let removed = run_saku(
        &["--json", "remove", "htop", "firefox", "--yes"],
        Some(&state),
    );
    assert_eq!(removed["result"]["actions"], 2);

    let after_remove = installed_names(&run_saku(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert_eq!(after_remove, before);

    let _ = std::fs::remove_file(&state);
}

#[test]
fn reinstall_command_creates_reinstall_plan() {
    let state = std::env::temp_dir().join(format!(
        "saku-mock-reinstall-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&state);

    let installed = run_saku(&["--json", "install", "htop", "--yes"], Some(&state));
    assert_eq!(installed["result"]["actions"], 1);

    let value = run_saku(&["--json", "reinstall", "htop", "--dry-run"], Some(&state));
    let action = &value["plan"]["actions"][0];
    assert_eq!(action["kind"], "reinstall");
    assert_eq!(action["requested"], true);
    assert_eq!(value["dry_run"], true);

    let _ = std::fs::remove_file(&state);
}

#[test]
fn download_only_does_not_change_installed_state() {
    let state = std::env::temp_dir().join(format!(
        "saku-mock-downloadonly-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&state);

    let before = installed_names(&run_saku(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    let value = run_saku(
        &["--json", "install", "htop", "--download-only", "--yes"],
        Some(&state),
    );
    assert_eq!(value["download_only"], true);
    assert_eq!(value["result"]["actions"], 1);

    let after = installed_names(&run_saku(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert_eq!(after, before);

    let _ = std::fs::remove_file(&state);
}

#[test]
fn license_dry_run_exposes_agreement_text() {
    let value = saku(&["--json", "install", "license-demo", "--dry-run"]);

    assert_eq!(value["dry_run"], true);
    assert!(value["result"].is_null());
    let licenses = value["plan"]["licenses"]
        .as_array()
        .expect("licenses array");
    assert_eq!(licenses.len(), 1);
    assert!(
        licenses[0]["text"]
            .as_str()
            .unwrap()
            .contains("Demo License Agreement")
    );
    assert_eq!(licenses[0]["packages"][0]["name"], "license-demo");
    assert_eq!(licenses[0]["packages"][0]["requires_acceptance"], true);
}

#[test]
fn license_requires_explicit_auto_agree_flag() {
    let state = std::env::temp_dir().join(format!(
        "saku-mock-license-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&state);

    // --yes must not auto-accept licenses.
    let output = run_saku_raw(
        &["--json", "install", "license-demo", "--yes"],
        Some(&state),
    );
    assert!(!output.status.success(), "--yes must not accept a license");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Demo License Agreement"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("license-demo"), "stderr: {stderr}");
    assert!(
        stderr.contains("--auto-agree-with-licenses"),
        "stderr: {stderr}"
    );

    // A rejected transaction must not have installed anything.
    let installed = installed_names(&run_saku(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert!(!installed.contains(&"license-demo".to_string()));

    // Product licenses only do not cover package licenses.
    let output = run_saku_raw(
        &[
            "--json",
            "install",
            "license-demo",
            "--yes",
            "--auto-agree-with-product-licenses",
        ],
        Some(&state),
    );
    assert!(
        !output.status.success(),
        "--auto-agree-with-product-licenses must not accept a package license"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--auto-agree-with-licenses"),
        "stderr: {stderr}"
    );

    // The explicit license flag accepts the agreement (global flag position).
    let value = run_saku(
        &[
            "--json",
            "--auto-agree-with-licenses",
            "install",
            "license-demo",
            "--yes",
        ],
        Some(&state),
    );
    assert_eq!(value["result"]["actions"], 1);
    let installed = installed_names(&run_saku(
        &["--json", "packages", "--installed"],
        Some(&state),
    ));
    assert!(installed.contains(&"license-demo".to_string()));

    let _ = std::fs::remove_file(&state);
}

#[test]
fn license_blocks_non_interactive_text_mode_without_flag() {
    let output = run_saku_raw(&["install", "license-demo", "--yes"], None);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("license"), "stderr: {stderr}");
    assert!(
        stderr.contains("--auto-agree-with-licenses"),
        "stderr: {stderr}"
    );
}

#[test]
fn list_patches_shows_needed_and_all() {
    let value = saku(&["--json", "list-patches"]);
    let patches = value["patches"].as_array().expect("patches array");
    assert!(!patches.is_empty());
    assert!(patches.iter().all(|patch| patch["needed"] == true));
    assert!(patches.iter().all(|patch| patch["status"] == "needed"));

    let security = patches
        .iter()
        .find(|patch| patch["name"] == "openSUSE-2026-1")
        .expect("security patch listed");
    assert_eq!(security["category"], "security");
    assert_eq!(security["severity"], "critical");
    assert_eq!(security["reboot_required"], true);

    let all = saku(&["--json", "lp", "--all"]);
    let all_patches = all["patches"].as_array().expect("patches array");
    assert!(all_patches.len() > patches.len());
    assert!(
        all_patches
            .iter()
            .any(|patch| patch["name"] == "openSUSE-2025-99" && patch["status"] == "applied")
    );
}

#[test]
fn patch_applies_needed_patches_and_reports_reboot() {
    let state = std::env::temp_dir().join(format!(
        "saku-mock-patch-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&state);

    let dry = run_saku(&["--json", "patch", "--dry-run"], Some(&state));
    assert_eq!(dry["dry_run"], true);
    assert!(dry["result"].is_null());
    let actions = dry["plan"]["actions"].as_array().expect("actions array");
    assert!(
        actions
            .iter()
            .any(|action| action["name"] == "openSUSE-2026-1")
    );
    assert!(
        actions
            .iter()
            .any(|action| action["name"] == "openSUSE-2026-2")
    );

    let applied = run_saku(&["--json", "p", "--yes"], Some(&state));
    assert_eq!(applied["result"]["reboot_required"], true);
    assert!(
        applied["plan"]["actions"]
            .as_array()
            .expect("actions array")
            .iter()
            .any(|action| action["name"] == "openSUSE-2026-1")
    );

    let remaining = run_saku(&["--json", "list-patches"], Some(&state));
    assert!(remaining["patches"].as_array().unwrap().is_empty());

    let _ = std::fs::remove_file(&state);
}

#[test]
fn ps_lists_processes_with_package_and_file_details() {
    let root = std::env::temp_dir().join(format!(
        "saku-mock-ps-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let value = saku(&["--json", "--root", root.to_str().unwrap(), "ps"]);
    assert_eq!(value["reboot_required"], false);

    let processes = value["processes"].as_array().expect("processes array");
    let zypper = processes
        .iter()
        .find(|process| process["command"] == "zypper")
        .expect("zypper process");
    assert_eq!(zypper["pid"], 1234);
    assert_eq!(zypper["user"], "root");
    let files = zypper["files"].as_array().expect("files array");
    assert!(files.iter().any(|file| {
        file["path"] == "/usr/lib64/libzypp.so.17"
            && file["deleted"] == true
            && file["package"] == "libzypp"
    }));
    let packages = zypper["packages"].as_array().expect("packages array");
    assert!(packages.iter().any(|package| package == "libzypp"));
    assert!(packages.iter().any(|package| package == "zypper"));
}

#[test]
fn ps_short_services_and_print_format() {
    let root = std::env::temp_dir().join(format!(
        "saku-mock-ps-short-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let root = root.to_str().unwrap();

    let value = saku(&["--json", "--root", root, "ps", "-sss"]);
    let services = value["services"].as_array().expect("services array");
    assert_eq!(services.len(), 1);
    assert_eq!(services[0], "vim");

    let output = run_raw(&["--root", root, "ps", "--print", "systemctl restart %s"]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "systemctl restart vim\n"
    );
}

#[test]
fn needs_rebooting_reports_flag_and_exit_code() {
    let root = std::env::temp_dir().join(format!(
        "saku-mock-reboot-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("run")).unwrap();

    let output = run_raw(&[
        "--json",
        "--root",
        root.to_str().unwrap(),
        "needs-rebooting",
    ]);
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["reboot_required"], false);

    let human = run_raw(&["--root", root.to_str().unwrap(), "needs-rebooting"]);
    assert_eq!(human.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&human.stdout).contains("Reboot is probably not necessary."));

    std::fs::write(root.join("run/reboot-needed"), "").unwrap();
    let output = run_raw(&[
        "--json",
        "--root",
        root.to_str().unwrap(),
        "needs-rebooting",
    ]);
    assert_eq!(output.status.code(), Some(102));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["reboot_required"], true);

    let human = run_raw(&["--root", root.to_str().unwrap(), "needs-rebooting"]);
    assert_eq!(human.status.code(), Some(102));
    assert!(String::from_utf8_lossy(&human.stdout).contains("Reboot is suggested"));

    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn global_compat_flags_quiet_color_terse_and_help_alias() {
    // --quiet suppresses normal human output but not JSON.
    let quiet = run_raw(&["--quiet", "repos"]);
    assert!(quiet.status.success());
    assert!(
        quiet.stdout.is_empty(),
        "stdout: {:?}",
        String::from_utf8_lossy(&quiet.stdout)
    );
    let value = saku(&["--json", "--quiet", "repos"]);
    assert!(!value["repos"].as_array().unwrap().is_empty());

    // --terse prints pipe-separated rows without a header.
    let terse = run_raw(&["--terse", "repos"]);
    assert!(terse.status.success());
    let stdout = String::from_utf8_lossy(&terse.stdout);
    assert!(stdout.contains("repo-oss|Yes|Yes|"), "stdout: {stdout}");
    assert!(!stdout.contains("Alias"), "stdout: {stdout}");

    // --no-abbrev and --no-gpg-checks are accepted in global positions.
    let value = saku(&["--json", "-A", "--no-gpg-checks", "repos"]);
    assert!(value["repos"].is_array());
    let value = saku(&["--json", "--no-abbrev", "repos", "--no-gpg-checks"]);
    assert!(value["repos"].is_array());

    // --color forces ANSI output even when stdout is not a terminal;
    // --no-color keeps output plain.
    let colored = run_raw(&["--color", "install", "htop", "--dry-run", "--no-refresh"]);
    assert!(colored.status.success());
    assert!(
        String::from_utf8_lossy(&colored.stdout).contains("\x1b["),
        "expected ANSI escape in colored plan"
    );
    let plain = run_raw(&["--no-color", "install", "htop", "--dry-run", "--no-refresh"]);
    assert!(plain.status.success());
    assert!(!String::from_utf8_lossy(&plain.stdout).contains("\x1b["));

    // Short -r and --no-confirm aliases.
    let value = saku(&["--json", "-r", "repo-oss", "repos"]);
    assert_eq!(value["repos"].as_array().unwrap().len(), 1);
    let state = temp_state("no-confirm");
    let value = run_saku(
        &["--json", "install", "htop", "--no-confirm", "--no-refresh"],
        Some(&state),
    );
    assert_eq!(value["result"]["actions"], 1);
    let _ = std::fs::remove_file(&state);

    // ? is a help alias.
    let help = run_raw(&["?"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage:"));
}

#[test]
fn download_command_writes_packages_to_directory() {
    let dry = saku(&["--json", "download", "htop", "--dry-run", "--no-refresh"]);
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["plan"]["actions"][0]["name"], "htop");

    let directory = temp_root("download");
    let value = saku(&[
        "--json",
        "download",
        "--directory",
        directory.to_str().unwrap(),
        "htop",
        "--no-refresh",
    ]);
    let downloaded = value["downloaded"].as_array().expect("downloaded array");
    assert_eq!(downloaded.len(), 1);
    let path = std::path::PathBuf::from(downloaded[0].as_str().unwrap());
    assert!(path.starts_with(&directory));
    assert!(path.is_file(), "missing {}", path.display());
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        "htop-3.3.0-1.1.x86_64.rpm"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn licenses_lists_installed_packages() {
    let value = saku(&["--json", "licenses"]);
    let packages = value["packages"].as_array().expect("licenses array");
    let libzypp = packages
        .iter()
        .find(|package| package["name"] == "libzypp")
        .expect("libzypp installed");
    assert_eq!(libzypp["license"], "GPL-3.0-or-later");
    assert_eq!(libzypp["version"], "17.38.17-1.1");

    let human = run_raw(&["licenses"]);
    assert!(human.status.success());
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(stdout.contains("libzypp-17.38.17-1.1 (package)"));
    assert!(stdout.contains("License: GPL-3.0-or-later"));
}

#[test]
fn locales_manage_requested_locales_under_root() {
    let root = temp_root("locales");
    let root_arg = root.to_str().unwrap().to_string();

    let value = saku(&[
        "--json",
        "--root",
        &root_arg,
        "addlocale",
        "de",
        "fr",
        "--no-packages",
    ]);
    assert_eq!(value["added"], serde_json::json!(["de", "fr"]));
    let content = std::fs::read_to_string(root.join("var/lib/zypp/RequestedLocales")).unwrap();
    assert!(content.lines().any(|line| line.trim() == "de"));
    assert!(content.lines().any(|line| line.trim() == "fr"));

    let value = saku(&["--json", "--root", &root_arg, "locales"]);
    let locales = value["locales"].as_array().unwrap();
    assert_eq!(locales.len(), 2);
    assert!(locales.iter().all(|locale| locale["requested"] == true));

    let value = saku(&["--json", "--root", &root_arg, "lloc", "-a"]);
    let locales = value["locales"].as_array().unwrap();
    assert!(
        locales
            .iter()
            .any(|locale| locale["code"] == "de" && locale["requested"] == true)
    );
    assert!(
        locales
            .iter()
            .any(|locale| locale["code"] == "en" && locale["requested"] == false)
    );

    let value = saku(&["--json", "--root", &root_arg, "locales", "-p", "en*"]);
    let locales = value["locales"].as_array().unwrap();
    assert!(locales.iter().all(|locale| locale["code"] != "de"));
    assert!(locales.iter().any(|locale| locale["code"] == "en_US"));

    let value = saku(&[
        "--json",
        "--root",
        &root_arg,
        "removelocale",
        "de",
        "--no-packages",
    ]);
    assert_eq!(value["removed"], serde_json::json!(["de"]));
    let value = saku(&["--json", "--root", &root_arg, "locales"]);
    assert_eq!(value["locales"].as_array().unwrap().len(), 1);
    assert_eq!(value["locales"][0]["code"], "fr");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cleanlocks_removes_duplicate_and_empty_locks() {
    let state = temp_state("cleanlocks");
    std::fs::write(
        &state,
        r#"{"installed":{},"locks":["package:bash","package:bash","package:"]}"#,
    )
    .unwrap();

    let value = run_saku(&["--json", "cleanlocks", "-d"], Some(&state));
    assert_eq!(value["cleanlocks"]["removed"], 1);
    let locks = run_saku(&["--json", "locks"], Some(&state));
    assert_eq!(
        locks["locks"],
        serde_json::json!(["package:bash", "package:"])
    );

    let value = run_saku(&["--json", "cl", "-e"], Some(&state));
    assert_eq!(value["cleanlocks"]["removed"], 1);
    let locks = run_saku(&["--json", "locks"], Some(&state));
    assert_eq!(locks["locks"], serde_json::json!(["package:bash"]));
    let _ = std::fs::remove_file(&state);
}

#[test]
fn verify_inr_purge_kernels_and_removeptf() {
    let human = run_raw(&["verify", "--no-refresh"]);
    assert!(human.status.success());
    assert!(
        String::from_utf8_lossy(&human.stdout)
            .contains("Dependencies of all installed packages are satisfied.")
    );

    let value = saku(&["--json", "verify", "--dry-run", "--no-refresh"]);
    assert!(value["plan"]["actions"].as_array().unwrap().is_empty());

    let value = saku(&["--json", "inr", "--dry-run", "--no-refresh"]);
    assert_eq!(value["dry_run"], true);
    assert!(value["plan"]["actions"].is_array());

    let value = saku(&["--json", "purge-kernels", "--dry-run", "--no-refresh"]);
    assert_eq!(value["dry_run"], true);

    let value = saku(&["--json", "rmptf", "vim", "--dry-run", "--no-refresh"]);
    let actions = value["plan"]["actions"].as_array().unwrap();
    assert!(
        actions
            .iter()
            .any(|action| action["kind"] == "remove" && action["name"] == "vim")
    );

    let output = run_raw(&["source-install", "vim", "--dry-run", "--no-refresh"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("source package not found"));
}

#[test]
fn services_lifecycle_and_refresh() {
    let state = temp_state("services");

    let value = run_saku(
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
    let service = &value["service"];
    assert_eq!(service["alias"], "mycap");
    assert_eq!(service["name"], "Caption");
    assert_eq!(service["enabled"], true);
    assert_eq!(service["autorefresh"], true);
    assert_eq!(service["type"], "RIS");

    let value = run_saku(&["--json", "services"], Some(&state));
    assert_eq!(value["services"].as_array().unwrap().len(), 1);
    assert_eq!(value["services"][0]["alias"], "mycap");

    let value = run_saku(
        &[
            "--json",
            "modifyservice",
            "mycap",
            "--name",
            "NewName",
            "--disable",
            "--no-refresh",
        ],
        Some(&state),
    );
    let service = &value["service"];
    assert_eq!(service["name"], "NewName");
    assert_eq!(service["enabled"], false);
    assert_eq!(service["autorefresh"], false);

    let value = run_saku(&["--json", "services", "-E"], Some(&state));
    assert!(value["services"].as_array().unwrap().is_empty());

    let value = run_saku(&["--json", "refresh-services"], Some(&state));
    assert_eq!(value["refreshed"], true);

    let value = run_saku(&["--json", "removeservice", "mycap"], Some(&state));
    assert_eq!(value["removed"], "mycap");
    let value = run_saku(&["--json", "services"], Some(&state));
    assert!(value["services"].as_array().unwrap().is_empty());

    let _ = std::fs::remove_file(&state);
}

#[test]
fn shell_runs_commands_from_stdin() {
    let output = run_saku_stdin(
        &["--json", "--no-refresh", "shell"],
        "repos\nlocks\nexit\n",
        None,
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut stream = serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Value>();
    let first = stream.next().expect("first doc").unwrap();
    assert!(
        first["repos"]
            .as_array()
            .unwrap()
            .iter()
            .any(|repo| repo["alias"] == "repo-oss")
    );
    let second = stream.next().expect("second doc").unwrap();
    assert_eq!(second["locks"], serde_json::json!([]));
    assert!(stream.next().is_none());
}

#[test]
fn list_updates_human_output_uses_zypper_columns() {
    let output = run_raw(&["lu"]);
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("S | Repository"), "stdout: {stdout}");
    assert!(stdout.contains("Name"), "stdout: {stdout}");
    assert!(stdout.contains("Current Version"), "stdout: {stdout}");
    assert!(stdout.contains("Available Version"), "stdout: {stdout}");
    assert!(stdout.contains("Arch"), "stdout: {stdout}");
    assert!(stdout.contains("kernel-default"), "stdout: {stdout}");
    assert!(stdout.contains("6.12.6-1.1"), "stdout: {stdout}");
    assert!(stdout.contains("6.12.8-1.1"), "stdout: {stdout}");

    // JSON keeps the existing packages document shape.
    let value = saku(&["--json", "lu"]);
    let packages = value["packages"].as_array().expect("packages array");
    assert!(
        packages
            .iter()
            .any(|package| package["name"] == "kernel-default"
                && package["installed_version"] == "6.12.6-1.1"
                && package["version"] == "6.12.8-1.1")
    );

    let terse = run_raw(&["--terse", "lu"]);
    assert!(terse.status.success());
    let terse = String::from_utf8_lossy(&terse.stdout);
    assert!(
        terse.contains("v|repo-update|kernel-default|6.12.6-1.1|6.12.8-1.1|x86_64"),
        "stdout: {terse}"
    );
}

#[test]
fn patch_listing_filters_category_and_bugzilla() {
    let security = saku(&["--json", "list-patches", "-g", "security"]);
    let patches = security["patches"].as_array().unwrap();
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["name"], "openSUSE-2026-1");
    assert_eq!(patches[0]["category"], "security");

    let recommended = saku(&["--json", "lp", "--all", "-g", "recommended"]);
    let patches = recommended["patches"].as_array().unwrap();
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["name"], "openSUSE-2026-2");

    let optional = saku(&["--json", "pch", "-g", "optional"]);
    let patches = optional["patches"].as_array().unwrap();
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["name"], "openSUSE-2025-99");

    let any_bugzilla = saku(&["--json", "lp", "--all", "--bugzilla"]);
    let patches = any_bugzilla["patches"].as_array().unwrap();
    assert_eq!(patches.len(), 2);

    let issue = saku(&["--json", "lp", "--all", "-b12345"]);
    let patches = issue["patches"].as_array().unwrap();
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["name"], "openSUSE-2026-1");

    let issue = saku(&["--json", "pch", "--bugzilla=67890"]);
    let patches = issue["patches"].as_array().unwrap();
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["name"], "openSUSE-2026-2");

    let none = saku(&["--json", "lp", "-g", "no-such-category"]);
    assert!(none["patches"].as_array().unwrap().is_empty());
}

#[test]
fn search_flags_match_exact_case_and_file_list() {
    let exact = saku(&["--json", "search", "-x", "vim"]);
    let names: Vec<&str> = exact["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["vim"]);

    let no_partial = run_json_with_code(&["--json", "search", "-x", "vi"], 104);
    assert!(no_partial["packages"].as_array().unwrap().is_empty());

    let case_sensitive_miss = run_json_with_code(&["--json", "search", "-C", "Vim"], 104);
    assert!(
        case_sensitive_miss["packages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let case_sensitive_hit = saku(&["--json", "search", "-C", "vim"]);
    assert!(
        case_sensitive_hit["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|package| package["name"] == "vim")
    );

    let files = saku(&["--json", "search", "-f", "/usr/bin/zypper"]);
    assert!(
        files["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|package| package["name"] == "zypper")
    );
    let exact_file = saku(&["--json", "search", "-f", "-x", "/usr/bin/vim"]);
    let names: Vec<&str> = exact_file["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["vim"]);
    let no_file = run_json_with_code(&["--json", "search", "-f", "/usr/bin/no-such-file"], 104);
    assert!(no_file["packages"].as_array().unwrap().is_empty());

    let wildcard = saku(&["--json", "search", "libzypp*"]);
    let names: Vec<&str> = wildcard["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["libzypp", "libzypp-devel"]);

    let substrings = saku(&["--json", "search", "--match-substrings", "zypp"]);
    assert!(
        substrings["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|package| package["name"] == "zypper")
    );
}

#[test]
fn info_match_substrings_lists_partial_name_matches() {
    let value = saku(&["--json", "info", "-s", "zypp"]);
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["libzypp", "libzypp-devel", "zypper"]);

    // Exact lookup of a partial name must still fail.
    let exact = run_raw(&["--json", "info", "zypp"]);
    assert!(!exact.status.success());

    let output = run_raw(&["--json", "info", "--match-substrings", "libzypp"]);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["libzypp", "libzypp-devel"]);
}

#[test]
fn download_all_matches_expands_capabilities_and_wildcards() {
    let capability = saku(&[
        "--json",
        "download",
        "--all-matches",
        "firefox-esr",
        "--dry-run",
        "--no-refresh",
    ]);
    let actions = capability["plan"]["actions"].as_array().unwrap();
    assert!(actions.iter().any(|action| action["name"] == "firefox"));

    let wildcard = saku(&[
        "--json",
        "download",
        "--all-matches",
        "libzypp*",
        "--dry-run",
        "--no-refresh",
    ]);
    let actions = wildcard["plan"]["actions"].as_array().unwrap();
    assert!(actions.iter().any(|action| action["name"] == "libzypp"));
    assert!(
        actions
            .iter()
            .any(|action| action["name"] == "libzypp-devel")
    );

    let directory = temp_root("download-all-matches");
    let value = saku(&[
        "--json",
        "download",
        "--all-matches",
        "libzypp*",
        "--directory",
        directory.to_str().unwrap(),
        "--no-refresh",
    ]);
    let downloaded: Vec<&str> = value["downloaded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| path.as_str().unwrap())
        .collect();
    assert_eq!(downloaded.len(), 2);
    assert!(
        downloaded
            .iter()
            .any(|path| path.ends_with("libzypp-17.38.17-1.1.x86_64.rpm"))
    );
    assert!(
        downloaded
            .iter()
            .any(|path| path.ends_with("libzypp-devel-17.38.17-1.1.x86_64.rpm"))
    );
    for path in downloaded {
        assert!(std::path::Path::new(path).is_file(), "missing {path}");
    }
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn modifyservice_supports_ris_repository_lists() {
    let state = temp_state("services-ris");
    let value = run_saku(
        &[
            "--json",
            "addservice",
            "https://example.test/repo/repoindex.xml",
            "mycap",
            "-t",
            "ris",
        ],
        Some(&state),
    );
    assert_eq!(value["service"]["repos_to_enable"], serde_json::json!([]));

    let value = run_saku(
        &[
            "--json", "ms", "mycap", "-i", "repo-a", "-i", "repo-b", "-I", "repo-c", "-m", "RIS",
        ],
        Some(&state),
    );
    assert_eq!(
        value["service"]["repos_to_enable"],
        serde_json::json!(["repo-a", "repo-b"])
    );
    assert_eq!(
        value["service"]["repos_to_disable"],
        serde_json::json!(["repo-c"])
    );

    let value = run_saku(
        &["--json", "ms", "mycap", "-j", "repo-a", "-J", "repo-c"],
        Some(&state),
    );
    assert_eq!(
        value["service"]["repos_to_enable"],
        serde_json::json!(["repo-b"])
    );
    assert_eq!(value["service"]["repos_to_disable"], serde_json::json!([]));

    let value = run_saku(&["--json", "ms", "mycap", "-k"], Some(&state));
    assert_eq!(value["service"]["repos_to_enable"], serde_json::json!([]));

    let value = run_saku(&["--json", "ms", "mycap", "-I", "repo-d"], Some(&state));
    assert_eq!(
        value["service"]["repos_to_disable"],
        serde_json::json!(["repo-d"])
    );
    let value = run_saku(&["--json", "ms", "mycap", "-K"], Some(&state));
    assert_eq!(value["service"]["repos_to_disable"], serde_json::json!([]));
    let _ = std::fs::remove_file(&state);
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
