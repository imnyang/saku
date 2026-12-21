use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// libzypp's default `repo.refresh.delay` in minutes.
pub const DEFAULT_REPO_REFRESH_DELAY_MINUTES: u64 = 10;

/// Default automatic refresh delay, matching libzypp's `repo.refresh.delay`.
pub const DEFAULT_AUTO_REFRESH_DELAY: Duration =
    Duration::from_secs(DEFAULT_REPO_REFRESH_DELAY_MINUTES * 60);

/// Runtime locations used by the backends.
///
/// The layout intentionally mirrors zypper/libzypp so that `saku` can operate on
/// an existing openSUSE system without a migration step.
#[derive(Debug, Clone)]
pub struct Config {
    pub root: PathBuf,
    pub repos_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub zypp_conf: PathBuf,
    pub auto_refresh_delay: Duration,
    pub gpg_auto_import_keys: bool,
    pub no_gpg_checks: bool,
    /// `--releasever`: overrides `$releasever` in repository variables.
    pub releasever: Option<String>,
    /// `--plus-repo`: temporary repositories for this invocation only.
    pub plus_repos: Vec<String>,
}

impl Config {
    pub fn resolve(
        root_override: Option<PathBuf>,
        gpg_auto_import_keys: bool,
        no_gpg_checks: bool,
    ) -> Self {
        let root = root_override.unwrap_or_else(|| PathBuf::from("/"));

        let repos_dir = env::var_os("SAKU_REPOS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("etc/zypp/repos.d"));

        let cache_dir = env::var_os("SAKU_CACHE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("var/cache/saku"));

        let zypp_conf = env::var_os("SAKU_ZYPP_CONF")
            .map(PathBuf::from)
            .unwrap_or_else(|| zypp_conf_path(&root));
        let auto_refresh_delay = load_refresh_delay(&zypp_conf);

        Self {
            root,
            repos_dir,
            cache_dir,
            zypp_conf,
            auto_refresh_delay,
            gpg_auto_import_keys,
            no_gpg_checks,
            releasever: None,
            plus_repos: Vec::new(),
        }
    }
}

/// Location of `zypp.conf` inside the configured root.
pub fn zypp_conf_path(root: &Path) -> PathBuf {
    root.join("etc/zypp/zypp.conf")
}

/// Reads `repo.refresh.delay` from `path`, falling back to libzypp's default
/// when the file is missing or unreadable.
pub fn load_refresh_delay(path: &Path) -> Duration {
    std::fs::read_to_string(path)
        .map(|content| parse_refresh_delay(&content))
        .unwrap_or(DEFAULT_AUTO_REFRESH_DELAY)
}

/// Parses `repo.refresh.delay` from zypp.conf content.
///
/// zypp.conf is an INI-style file and the option lives in the `[main]`
/// section, expressed in minutes (default 10). Like libzypp, `0` means the
/// repository is always checked. Missing, malformed, negative, or overflowing
/// values fall back to the default.
pub fn parse_refresh_delay(content: &str) -> Duration {
    let mut delay = DEFAULT_AUTO_REFRESH_DELAY;
    let mut in_main = false;

    for raw in content.lines() {
        let line = raw
            .split_once(['#', ';'])
            .map_or(raw, |(before, _)| before)
            .trim();
        if line.is_empty() {
            continue;
        }

        if let Some(section) = line.strip_prefix('[') {
            if let Some((name, _)) = section.split_once(']') {
                in_main = name.trim().eq_ignore_ascii_case("main");
            }
            continue;
        }

        if !in_main {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("repo.refresh.delay") {
            continue;
        }

        delay = value
            .trim()
            .parse::<u64>()
            .ok()
            .and_then(|minutes| minutes.checked_mul(60))
            .map(Duration::from_secs)
            .unwrap_or(DEFAULT_AUTO_REFRESH_DELAY);
    }

    delay
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_repo_refresh_delay_from_main_section() {
        let content = r#"
# libzypp configuration
[main]
## amount of time in minutes
repo.refresh.delay = 25 # custom delay
"#;
        assert_eq!(parse_refresh_delay(content), Duration::from_secs(25 * 60));
    }

    #[test]
    fn accepts_whitespace_and_zero_delay() {
        assert_eq!(
            parse_refresh_delay("[main]\n  Repo.Refresh.Delay\t=\t0\n"),
            Duration::ZERO
        );
        assert_eq!(
            parse_refresh_delay("[main]\nrepo.refresh.delay=  7\n"),
            Duration::from_secs(7 * 60)
        );
    }

    #[test]
    fn ignores_missing_other_sections_and_comments() {
        assert_eq!(parse_refresh_delay(""), DEFAULT_AUTO_REFRESH_DELAY);
        assert_eq!(
            parse_refresh_delay("[main]\n# repo.refresh.delay = 1\n"),
            DEFAULT_AUTO_REFRESH_DELAY
        );
        assert_eq!(
            parse_refresh_delay("[other]\nrepo.refresh.delay = 1\n"),
            DEFAULT_AUTO_REFRESH_DELAY
        );
        assert_eq!(
            parse_refresh_delay(
                "[repo.add]\nrepo.refresh.delay = 1\n[main]\nrepo.refresh.delay = 20\n"
            ),
            Duration::from_secs(20 * 60)
        );
    }

    #[test]
    fn invalid_values_fall_back_to_default() {
        for value in [
            "",
            "soon",
            "-1",
            "10 minutes",
            "1.5",
            "18446744073709551615",
        ] {
            let content = format!("[main]\nrepo.refresh.delay = {value}\n");
            assert_eq!(
                parse_refresh_delay(&content),
                DEFAULT_AUTO_REFRESH_DELAY,
                "value {value:?}"
            );
        }
    }

    #[test]
    fn resolves_root_aware_zypp_conf_and_delay() {
        assert_eq!(
            zypp_conf_path(Path::new("/")),
            PathBuf::from("/etc/zypp/zypp.conf")
        );
        assert_eq!(
            zypp_conf_path(Path::new("/mnt/sysroot")),
            PathBuf::from("/mnt/sysroot/etc/zypp/zypp.conf")
        );

        assert_eq!(
            load_refresh_delay(Path::new("/nonexistent/zypp.conf")),
            DEFAULT_AUTO_REFRESH_DELAY
        );

        let root = tempfile::tempdir().unwrap();
        let conf = zypp_conf_path(root.path());
        std::fs::create_dir_all(conf.parent().unwrap()).unwrap();
        std::fs::write(&conf, "[main]\nrepo.refresh.delay = 3\n").unwrap();

        let config = Config::resolve(Some(root.path().to_path_buf()), false, false);
        assert_eq!(config.zypp_conf, conf);
        assert_eq!(config.auto_refresh_delay, Duration::from_secs(3 * 60));
        assert!(!config.no_gpg_checks);

        let config = Config::resolve(Some(root.path().to_path_buf()), true, true);
        assert!(config.gpg_auto_import_keys);
        assert!(config.no_gpg_checks);
    }
}
