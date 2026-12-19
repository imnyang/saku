use std::env;
use std::path::PathBuf;

/// Runtime locations used by the backends.
///
/// The layout intentionally mirrors zypper/libzypp so that `saku` can operate on
/// an existing openSUSE system without a migration step.
#[derive(Debug, Clone)]
pub struct Config {
    pub root: PathBuf,
    pub repos_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub gpg_auto_import_keys: bool,
}

impl Config {
    pub fn resolve(root_override: Option<PathBuf>, gpg_auto_import_keys: bool) -> Self {
        let root = root_override.unwrap_or_else(|| PathBuf::from("/"));

        let repos_dir = env::var_os("SAKU_REPOS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("etc/zypp/repos.d"));

        let cache_dir = env::var_os("SAKU_CACHE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("var/cache/saku"));

        Self {
            root,
            repos_dir,
            cache_dir,
            gpg_auto_import_keys,
        }
    }
}
