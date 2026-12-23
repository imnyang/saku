//! zypper-style XML output tests (`-x`/`--xmlout`).

#![cfg(feature = "mock")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const REPOS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repos.d");

fn temp_path(kind: &str, name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "saku-xml-{kind}-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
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

fn run_xml(args: &[&str]) -> String {
    let output = run_saku_env(args, None, &[]);
    assert!(
        output.status.success(),
        "saku {:?} failed\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    parse_xml(&output)
}

fn parse_xml(output: &Output) -> String {
    let stdout = String::from_utf8(output.stdout.clone()).expect("XML output is UTF-8");
    assert!(
        !stdout.contains('\u{1b}'),
        "XML output must not contain ANSI escapes: {stdout:?}"
    );
    assert!(
        stdout.starts_with("<?xml version=\"1.0\" encoding=\"utf-8\"?>"),
        "missing XML declaration: {stdout}"
    );
    let mut reader = quick_xml::Reader::from_str(&stdout);
    let mut depth = 0usize;
    let mut roots = Vec::new();
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Start(event)) => {
                if depth == 0 {
                    roots.push(event.name().as_ref().to_owned());
                }
                depth += 1;
            }
            Ok(quick_xml::events::Event::Empty(event)) => {
                if depth == 0 {
                    roots.push(event.name().as_ref().to_owned());
                }
            }
            Ok(quick_xml::events::Event::End(_)) => {
                assert!(depth > 0, "unbalanced closing tag in {stdout}");
                depth -= 1;
            }
            Ok(quick_xml::events::Event::Eof) => break,
            Ok(_) => {}
            Err(err) => panic!("invalid XML from saku: {err}\nstdout: {stdout}"),
        }
    }
    assert_eq!(depth, 0, "unclosed XML element in {stdout}");
    assert_eq!(roots, ["stream"], "expected one <stream> root: {stdout}");
    stdout
}

#[test]
fn query_and_list_commands_emit_well_formed_xml() {
    let repos = run_xml(&["-x", "repos"]);
    assert!(repos.contains("<repo-list>"));
    assert!(repos.contains("<repo alias=\"repo-oss\""));
    assert!(repos.contains("<url>http://download.opensuse.org/tumbleweed/repo/oss/</url>"));

    for args in [
        &["--xmlout", "repos"][..],
        &["repos", "--xmlout"][..],
        &["-x", "search", "vim"][..],
        &["-x", "search", "-x", "vim"][..],
        &["-x", "info", "vim"][..],
        &["-x", "packages"][..],
        &["-x", "list-updates"][..],
        &["-x", "patches"][..],
        &["-x", "list-patches"][..],
        &["-x", "what-provides", "vi"][..],
        &["-x", "patterns"][..],
        &["-x", "products"][..],
        &["-x", "locks"][..],
        &["-x", "licenses"][..],
        &["-x", "locales"][..],
        &["-x", "services"][..],
        &["-x", "refresh"][..],
        &["-x", "clean"][..],
        &["-x", "needs-rebooting"][..],
        &["-x", "ps"][..],
        &["-x", "targetos"][..],
        &["-x", "system-architecture"][..],
    ] {
        let xml = run_xml(args);
        assert!(!xml.contains("Transaction plan"), "{xml}");
        assert!(!xml.contains("No packages found."), "{xml}");
    }

    let search = run_xml(&["-x", "search", "vim"]);
    assert!(search.contains("<search-result version=\"0.0\">"));
    assert!(search.contains("<solvable-list>"));
    assert!(search.contains("status=\"other-version\" kind=\"package\" name=\"vim\""));
    assert!(search.contains("edition=\"9.1.0-1.1\" arch=\"x86_64\" repository=\"repo-oss\""));

    let exact = run_xml(&["--xmlout", "search", "--match-exact", "vim"]);
    assert!(exact.contains("name=\"vim\""));
    assert!(!exact.contains("name=\"libzypp\""));

    let info = run_xml(&["-x", "info", "vim"]);
    assert!(info.contains("<selectable-info installed=\"1\" status=\"out-of-date\">"));
    assert!(info.contains("name=\"vim\""));
    assert!(info.contains("summary=\"Vi IMproved\""));

    let updates = run_xml(&["-x", "list-updates"]);
    assert!(updates.contains("<update-status version=\"0.6\">"));
    assert!(updates.contains("<update kind=\"package\" name=\"kernel-default\""));
    assert!(updates.contains("edition=\"6.12.8-1.1\""));
    assert!(updates.contains("edition-old=\"6.12.6-1.1\""));

    let patches = run_xml(&["-x", "list-patches"]);
    assert!(patches.contains("<update kind=\"patch\" name=\"openSUSE-2026-1\""));
    assert!(patches.contains("status=\"needed\""));
    assert!(patches.contains("category=\"security\""));
    assert!(patches.contains("<issue type=\"bugzilla\" id=\"12345\">"));

    let ps = run_xml(&["-x", "ps"]);
    assert!(ps.contains("<process-list reboot-required=\"0\">"));
    assert!(ps.contains("<file path=\"/usr/bin/vim\" deleted=\"1\" package=\"vim\"/>"));

    let refresh = run_xml(&["-x", "refresh"]);
    assert!(refresh.contains("<refresh-report>"));
    assert!(refresh.contains(
        "<repo alias=\"repo-oss\" packages=\"8\" updated-packages=\"0\" updated=\"0\"/>"
    ));

    let clean = run_xml(&["-x", "clean"]);
    assert!(clean.contains("<clean freed-bytes=\"0\"/>"));

    let rebooting = run_xml(&["-x", "needs-rebooting"]);
    assert!(rebooting.contains("<needs-rebooting reboot-required=\"0\"/>"));

    let licenses = run_xml(&["-x", "licenses"]);
    assert!(licenses.contains("<license name=\"vim\""));
    assert!(licenses.contains("<text>Vim</text>"));

    let versioncmp = run_saku_env(&["-x", "versioncmp", "2.0", "1.0"], None, &[]);
    assert_eq!(versioncmp.status.code(), Some(11));
    let versioncmp = parse_xml(&versioncmp);
    assert!(versioncmp.contains("result=\"newer\""));
}

#[test]
fn refresh_reports_updated_package_count() {
    let output = run_saku_env(&["refresh"], None, &[("SAKU_MOCK_REFRESH_UPDATED", "3")]);
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("8 packages (3 updated)"), "{stdout}");

    let output = run_saku_env(
        &["-x", "refresh"],
        None,
        &[("SAKU_MOCK_REFRESH_UPDATED", "3")],
    );
    assert!(output.status.success());
    let xml = parse_xml(&output);
    assert!(
        xml.contains(
            "<repo alias=\"repo-oss\" packages=\"8\" updated-packages=\"3\" updated=\"1\"/>"
        ),
        "{xml}"
    );
}

#[test]
fn transaction_commands_emit_install_summary_without_human_prose() {
    for args in [
        &["-x", "install", "htop", "--dry-run", "--no-refresh"][..],
        &["-x", "remove", "vim", "--dry-run"][..],
        &["-x", "update", "--dry-run", "--no-refresh"][..],
        &["-x", "dup", "--dry-run", "--no-refresh"][..],
        &["-x", "patch", "--dry-run", "--no-refresh"][..],
        &["-x", "verify", "--dry-run", "--no-refresh"][..],
    ] {
        let output = run_saku_env(args, None, &[]);
        assert!(
            output.status.success(),
            "saku {:?} failed\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let xml = parse_xml(&output);
        assert!(xml.contains("<install-summary"), "{xml}");
        assert!(!xml.contains("Transaction plan"), "{xml}");
        assert!(!xml.contains("Nothing to do."), "{xml}");
        assert!(!xml.contains("Download "), "{xml}");
    }

    let colored = run_saku_env(
        &[
            "-x",
            "--color",
            "install",
            "htop",
            "--dry-run",
            "--no-refresh",
        ],
        None,
        &[],
    );
    assert!(colored.status.success());
    let xml = parse_xml(&colored);
    assert!(xml.contains("<to-install>"));
    assert!(xml.contains("<solvable type=\"package\" name=\"htop\" edition=\"3.3.0-1.1\""));
    assert!(!xml.contains('\u{1b}'));

    let state = temp_path("state", "install");
    let _ = std::fs::remove_file(&state);
    let output = run_saku_env(
        &["-x", "-n", "install", "htop", "--no-refresh"],
        Some(&state),
        &[],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let xml = parse_xml(&output);
    assert!(xml.contains("<install-summary"));
    assert!(xml.contains("<to-install>"));
    assert!(xml.contains("<commit-summary "));
    assert!(xml.contains("actions=\""));
    assert!(xml.contains("download-size=\""));
    assert!(xml.contains("space-usage-diff=\""));
    assert!(xml.contains("need-reboot=\""));
    assert!(!xml.contains("Committed"));
    assert!(!xml.contains("Transaction plan"));

    let output = run_saku_env(&["-x", "remove", "htop", "--dry-run"], Some(&state), &[]);
    assert!(output.status.success());
    let xml = parse_xml(&output);
    assert!(xml.contains("<to-remove>"));
    assert!(xml.contains("name=\"htop\""));
    let _ = std::fs::remove_file(&state);
}

#[test]
fn xml_errors_are_well_formed_documents() {
    let output = run_saku_env(&["-x", "clean", "no-such-repo"], None, &[]);
    assert!(!output.status.success());
    let xml = parse_xml(&output);
    assert!(xml.contains("<message type=\"error\">"), "{xml}");
    assert!(xml.contains("no-such-repo"), "{xml}");
    assert!(!xml.contains("saku: "), "{xml}");

    let output = run_saku_env(&["-x", "install", "htop", "--no-refresh"], None, &[]);
    assert!(!output.status.success());
    let xml = parse_xml(&output);
    assert!(xml.contains("<install-summary"));
    assert!(xml.contains("<message type=\"error\">"));
    assert!(xml.contains("--xmlout mode without --yes"));
}

#[test]
fn xml_escapes_user_strings_and_preserves_unicode() {
    let dir = temp_path("repos", "escape");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("weird.repo"),
        "[weird&\"<é>]\n\
         name = Weird <&> \"Repo\" 'é' 中文\n\
         baseurl = https://example.test/repo?x=1&y=<2>\n\
         enabled = 0\n\
         gpgcheck = 0\n\
         autorefresh = 1\n",
    )
    .unwrap();
    let repos_dir = dir.to_str().unwrap();
    let output = run_saku_env(&["-x", "repos"], None, &[("SAKU_REPOS_DIR", repos_dir)]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let xml = parse_xml(&output);
    assert!(xml.contains("alias=\"weird&amp;&quot;&lt;é&gt;\""), "{xml}");
    assert!(
        xml.contains("name=\"Weird &lt;&amp;&gt; &quot;Repo&quot; &apos;é&apos; 中文\""),
        "{xml}"
    );
    assert!(
        xml.contains("<url>https://example.test/repo?x=1&amp;y=&lt;2&gt;</url>"),
        "{xml}"
    );
    let _ = std::fs::remove_dir_all(&dir);

    let state = temp_path("state", "escape");
    let _ = std::fs::remove_file(&state);
    let added = run_saku_env(
        &[
            "--json",
            "addservice",
            "https://example.test/a&b?x=1",
            "svc&\"<é>",
            "--name",
            "Caption <&> \"é\"",
            "-f",
        ],
        Some(&state),
        &[],
    );
    assert!(added.status.success());
    let output = run_saku_env(&["-x", "services"], Some(&state), &[]);
    assert!(output.status.success());
    let xml = parse_xml(&output);
    assert!(xml.contains("alias=\"svc&amp;&quot;&lt;é&gt;\""), "{xml}");
    assert!(
        xml.contains("name=\"Caption &lt;&amp;&gt; &quot;é&quot;\""),
        "{xml}"
    );
    assert!(
        xml.contains("url=\"https://example.test/a&amp;b?x=1\""),
        "{xml}"
    );
    let _ = std::fs::remove_file(&state);
}

#[test]
fn locks_and_locales_emit_structured_xml() {
    let state = temp_path("state", "locks");
    let _ = std::fs::remove_file(&state);
    let added = run_saku_env(&["--json", "addlock", "htop"], Some(&state), &[]);
    assert!(added.status.success());
    let output = run_saku_env(&["-x", "locks"], Some(&state), &[]);
    assert!(output.status.success());
    let xml = parse_xml(&output);
    assert!(xml.contains("<locks size=\"1\">"));
    assert!(xml.contains("<lock number=\"1\">"));
    assert!(xml.contains("<name>htop</name>"));
    assert!(xml.contains("<type>package</type>"));
    let _ = std::fs::remove_file(&state);

    let root = temp_path("root", "locales");
    let _ = std::fs::remove_dir_all(&root);
    let root_arg = root.to_str().unwrap();
    let added = run_saku_env(
        &["-x", "--root", root_arg, "addlocale", "de", "--no-packages"],
        None,
        &[],
    );
    assert!(
        added.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&added.stderr)
    );
    let xml = parse_xml(&added);
    assert!(xml.contains("<message type=\"info\">"), "{xml}");
    let output = run_saku_env(&["-x", "--root", root_arg, "locales"], None, &[]);
    assert!(output.status.success());
    let xml = parse_xml(&output);
    assert!(xml.contains("<locale-list>"));
    assert!(xml.contains("<locale code=\"de\" requested=\"1\"/>"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn xml_output_rejects_unsupported_commands_and_conflicting_flags() {
    let shell = run_saku_env(&["-x", "shell"], None, &[]);
    assert!(!shell.status.success());
    assert!(shell.stdout.is_empty());
    assert!(String::from_utf8_lossy(&shell.stderr).contains("XML output is not supported"));

    let completions = run_saku_env(&["-x", "completions", "bash"], None, &[]);
    assert!(!completions.status.success());
    assert!(completions.stdout.is_empty());

    let conflict = run_saku_env(&["--json", "--xmlout", "repos"], None, &[]);
    assert_eq!(conflict.status.code(), Some(2));
}
