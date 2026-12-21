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
    pub services_dir: PathBuf,
    /// True when the services directory was explicitly set
    /// (`--servicesd-dir` or `SAKU_SERVICES_DIR`).
    pub services_dir_explicit: bool,
    pub cache_dir: PathBuf,
    /// True when the base cache directory was explicitly set (`--cache-dir`
    /// or `SAKU_CACHE_DIR`). Only then is it passed to libzypp; otherwise
    /// libzypp keeps its own `<root>/var/cache/zypp` default.
    pub cache_dir_explicit: bool,
    pub raw_cache_dir: Option<PathBuf>,
    pub solv_cache_dir: Option<PathBuf>,
    pub pkg_cache_dir: Option<PathBuf>,
    pub zypp_conf: PathBuf,
    pub auto_refresh_delay: Duration,
    pub gpg_auto_import_keys: bool,
    pub no_gpg_checks: bool,
    /// `--releasever`: overrides `$releasever` in repository variables.
    pub releasever: Option<String>,
    /// `--plus-repo`: temporary repositories for this invocation only.
    pub plus_repos: Vec<String>,
    /// `--plus-content`: disabled repositories to temporarily enable by
    /// repository spec or content keyword.
    pub plus_content: Vec<String>,
    /// `--disable-repositories`: do not load repository metadata.
    pub disable_repositories: bool,
    /// `--no-cd`: ignore `cd:`/`dvd:` repositories.
    pub no_cd: bool,
    /// `--no-remote`: ignore non-local repositories.
    pub no_remote: bool,
    /// `--disable-system-resolvables`: act as if nothing is installed.
    pub disable_system_resolvables: bool,
    /// `--ignore-unknown`: ignore unknown package/capability arguments.
    pub ignore_unknown: bool,
}

impl Config {
    /// Package cache directory, matching libzypp/zypper's
    /// `repoPackagesCachePath`: `--pkg-cache-dir` directly, `--cache-dir`
    /// below `packages/`, and otherwise `/var/cache/zypp/packages` relative to
    /// the configured root.
    pub fn package_cache_dir(&self) -> PathBuf {
        if let Some(dir) = &self.pkg_cache_dir {
            dir.clone()
        } else if self.cache_dir_explicit {
            self.cache_dir.join("packages")
        } else {
            self.root.join("var/cache/zypp/packages")
        }
    }

    pub fn resolve(
        root_override: Option<PathBuf>,
        gpg_auto_import_keys: bool,
        no_gpg_checks: bool,
    ) -> Self {
        let root = root_override.unwrap_or_else(|| PathBuf::from("/"));

        let repos_dir = env::var_os("SAKU_REPOS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("etc/zypp/repos.d"));

        let services_env = env::var_os("SAKU_SERVICES_DIR").map(PathBuf::from);
        let services_dir_explicit = services_env.is_some();
        let services_dir = services_env.unwrap_or_else(|| root.join("etc/zypp/services.d"));

        let cache_env = env::var_os("SAKU_CACHE_DIR").map(PathBuf::from);
        let cache_dir_explicit = cache_env.is_some();
        let cache_dir = cache_env.unwrap_or_else(|| root.join("var/cache/saku"));

        let zypp_conf = env::var_os("SAKU_ZYPP_CONF")
            .map(PathBuf::from)
            .unwrap_or_else(|| zypp_conf_path(&root));
        let auto_refresh_delay = load_refresh_delay(&zypp_conf);

        Self {
            root,
            repos_dir,
            services_dir,
            services_dir_explicit,
            cache_dir,
            cache_dir_explicit,
            raw_cache_dir: None,
            solv_cache_dir: None,
            pkg_cache_dir: None,
            zypp_conf,
            auto_refresh_delay,
            gpg_auto_import_keys,
            no_gpg_checks,
            releasever: None,
            plus_repos: Vec::new(),
            plus_content: Vec::new(),
            disable_repositories: false,
            no_cd: false,
            no_remote: false,
            disable_system_resolvables: false,
            ignore_unknown: false,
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
    fn package_cache_dir_follows_root_cache_and_pkg_cache_options() {
        let root = PathBuf::from("/mnt/sysroot");
        let mut config = Config::resolve(Some(root.clone()), false, false);
        assert_eq!(
            config.package_cache_dir(),
            root.join("var/cache/zypp/packages")
        );

        config.cache_dir = PathBuf::from("/var/cache/custom");
        config.cache_dir_explicit = true;
        assert_eq!(
            config.package_cache_dir(),
            PathBuf::from("/var/cache/custom/packages")
        );

        config.pkg_cache_dir = Some(PathBuf::from("/var/cache/pkg"));
        assert_eq!(config.package_cache_dir(), PathBuf::from("/var/cache/pkg"));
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
