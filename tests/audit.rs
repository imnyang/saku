//! Audit the zypper command and alias surface accepted by saku.

#![cfg(feature = "mock")]

use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_saku"))
        .args(args)
        .env(
            "SAKU_REPOS_DIR",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d"),
        )
        .output()
        .expect("failed to run saku")
}

#[test]
fn zypper_commands_and_aliases_are_accepted() {
    let names = [
        "help",
        "shell",
        "sh",
        "repos",
        "lr",
        "addrepo",
        "ar",
        "removerepo",
        "rr",
        "renamerepo",
        "nr",
        "modifyrepo",
        "mr",
        "refresh",
        "ref",
        "clean",
        "cc",
        "services",
        "ls",
        "addservice",
        "as",
        "modifyservice",
        "ms",
        "removeservice",
        "rs",
        "refresh-services",
        "refs",
        "install",
        "in",
        "remove",
        "rm",
        "removeptf",
        "rmptf",
        "verify",
        "ve",
        "source-install",
        "si",
        "install-new-recommends",
        "inr",
        "update",
        "up",
        "list-updates",
        "lu",
        "patch",
        "list-patches",
        "lp",
        "dist-upgrade",
        "dup",
        "patch-check",
        "pchk",
        "search",
        "se",
        "info",
        "if",
        "show",
        "patch-info",
        "pattern-info",
        "product-info",
        "patches",
        "pch",
        "packages",
        "pa",
        "patterns",
        "pt",
        "products",
        "pd",
        "what-provides",
        "wp",
        "addlock",
        "al",
        "removelock",
        "rl",
        "locks",
        "ll",
        "cleanlocks",
        "cl",
        "locales",
        "lloc",
        "addlocale",
        "aloc",
        "removelocale",
        "rloc",
        "versioncmp",
        "vcmp",
        "targetos",
        "tos",
        "licenses",
        "download",
        "needs-rebooting",
        "ps",
        "purge-kernels",
        "system-architecture",
    ];

    for name in names {
        let output = if name == "help" {
            run(&["help"])
        } else {
            run(&[name, "--help"])
        };
        assert!(
            output.status.success(),
            "zypper command/alias `{name}` is not accepted: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let help_alias = run(&["?"]);
    assert!(help_alias.status.success());
    assert!(String::from_utf8_lossy(&help_alias.stdout).contains("Usage:"));
}

#[test]
fn supported_global_options_parse() {
    let config_dir = tempfile::tempdir().unwrap();
    let config = config_dir.path().join("zypp.conf");
    std::fs::write(&config, "[main]\nrepo.refresh.delay = 3\n").unwrap();
    let cache = tempfile::tempdir().unwrap();
    let config_str = config.to_str().unwrap();
    let cache_str = cache.path().to_str().unwrap();

    for args in [
        vec!["--config", config_str, "--json", "repos"],
        vec!["--reposd-dir", "tests/fixtures/repos.d", "--json", "repos"],
        vec!["--cache-dir", cache_str, "--json", "repos"],
        vec!["--userdata", "test-id", "--json", "repos"],
        vec![
            "--non-interactive-include-reboot-patches",
            "--json",
            "repos",
        ],
        vec!["--xmlout", "repos"],
        vec!["-x", "repos"],
        vec!["repos", "--xmlout"],
        vec!["--releasever", "15.6", "--json", "repos"],
        vec!["--json", "repos", "--releasever", "15.6"],
        vec!["-p", "https://example.test/repo/", "--json", "repos"],
        vec![
            "--plus-repo",
            "https://example.test/repo/",
            "--json",
            "repos",
        ],
        vec![
            "--json",
            "repos",
            "--plus-repo",
            "https://example.test/repo/",
        ],
    ] {
        let output = run(&args);
        assert!(
            output.status.success(),
            "saku {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn xmlout_conflicts_with_json_and_terse() {
    for args in [
        vec!["--json", "--xmlout", "repos"],
        vec!["--xmlout", "--json", "repos"],
        vec!["--terse", "-x", "repos"],
    ] {
        let output = run(&args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "expected a clap conflict for {args:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("xmlout") || stderr.contains("--json") || stderr.contains("--terse"),
            "stderr: {stderr}"
        );
    }
}
