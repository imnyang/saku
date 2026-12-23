#[cfg(feature = "mock")]
pub mod mock;
pub mod procfs;
pub mod refresh;
#[cfg(feature = "zypp")]
pub mod zypp;

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::{Error, Result};

/// Expand a locale code through libzypp's fallback chain (`de_DE` -> `de` ->
/// `en`; `pt_BR` falls directly back to `en`).
pub fn locale_fallback_codes(code: &str) -> Vec<String> {
    let mut codes = Vec::new();
    let mut current = code
        .trim()
        .split(['@', '.'])
        .next()
        .unwrap_or_default()
        .to_string();
    while !current.is_empty() && !codes.contains(&current) {
        codes.push(current.clone());
        current = if current == "pt_BR" {
            "en".to_string()
        } else if let Some((language, _)) = current.split_once('_') {
            language.to_string()
        } else if current != "en" {
            "en".to_string()
        } else {
            String::new()
        };
    }
    codes
}

/// Language identifiers whose support is dropped when `removed` locales are
/// removed while `remaining` stay requested.
pub fn removed_locale_ids(removed: &[String], remaining: &[String]) -> Vec<String> {
    let current: HashSet<String> = remaining
        .iter()
        .flat_map(|locale| locale_fallback_codes(locale))
        .collect();
    let mut removed_ids = Vec::new();
    for locale in removed {
        for code in locale_fallback_codes(locale) {
            if !current.contains(&code) && !removed_ids.contains(&code) {
                removed_ids.push(code);
            }
        }
    }
    removed_ids
}

/// Read the requested locales file used by zypper/libzypp under `root`.
pub fn read_requested_locales(root: &Path) -> Result<Vec<String>> {
    let path = root.join("var/lib/zypp/RequestedLocales");
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(Error::Backend(format!(
                "cannot read {}: {err}",
                path.display()
            )));
        }
    };
    let mut locales: Vec<String> = content
        .lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    locales.sort();
    locales.dedup();
    Ok(locales)
}

/// Replace the requested locales file under `root`.
///
/// The content is written to a temporary file in the same directory and
/// renamed into place, so an interrupted write never truncates the existing
/// locale list.
pub fn write_requested_locales(root: &Path, locales: &[String]) -> Result<()> {
    let path = root.join("var/lib/zypp/RequestedLocales");
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|err| Error::Backend(format!("cannot write {}: {err}", path.display())))?;

    let mut sorted: Vec<&str> = locales.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let mut content = String::new();
    for locale in sorted {
        content.push_str(locale);
        content.push('\n');
    }

    let write_error =
        |err: io::Error| Error::Backend(format!("cannot write {}: {err}", path.display()));
    let mut temp = tempfile::Builder::new()
        .prefix(".RequestedLocales.")
        .tempfile_in(parent)
        .map_err(write_error)?;
    temp.write_all(content.as_bytes()).map_err(write_error)?;
    let permissions = std::fs::metadata(&path)
        .map(|metadata| metadata.permissions())
        .unwrap_or_else(|_| std::fs::Permissions::from_mode(0o644));
    temp.as_file()
        .set_permissions(permissions)
        .map_err(write_error)?;
    temp.as_file().sync_all().map_err(write_error)?;
    temp.persist(&path).map_err(|err| write_error(err.error))?;
    Ok(())
}

/// Picks the real libzypp backend. The mock backend is only available in
/// explicit test/UI builds (`--no-default-features --features mock`).
pub fn create(config: &Config) -> Result<Box<dyn Backend>> {
    #[cfg(feature = "zypp")]
    {
        Ok(Box::new(zypp::ZyppBackend::open(config)?))
    }
    #[cfg(all(not(feature = "zypp"), feature = "mock"))]
    {
        Ok(Box::new(mock::MockBackend::new(config)?))
    }
    #[cfg(not(any(feature = "zypp", feature = "mock")))]
    {
        compile_error!("enable a backend feature: zypp (default) or mock (tests)");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolverProblem {
    pub description: String,
    #[serde(default)]
    pub details: String,
    pub solutions: Vec<ResolverSolution>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolverSolution {
    pub description: String,
    #[serde(default)]
    pub details: String,
}

/// Interactive dependency-conflict handler.
pub trait ConflictResolver {
    /// Return `Some(index)` (0-based) or `None` to cancel.
    fn choose(&mut self, problem: &ResolverProblem) -> Result<Option<usize>>;
}

/// An unknown repository or package signing key presented to the user.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SigningKey {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub algorithm: String,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub expires: String,
    #[serde(default)]
    pub expired: bool,
    #[serde(default)]
    pub rpm_name: String,
    #[serde(default)]
    pub repo: Option<KeyRepo>,
    /// False when the caller cannot accept temporary trust (package keys).
    #[serde(default)]
    pub allow_temporary: bool,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct KeyRepo {
    #[serde(default)]
    pub alias: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: String,
}

impl KeyRepo {
    pub fn label(&self) -> String {
        if self.name.is_empty() || self.name == self.alias {
            self.alias.clone()
        } else if self.alias.is_empty() {
            self.name.clone()
        } else {
            format!("{} ({})", self.alias, self.name)
        }
    }
}

/// The user's decision about trusting a signing key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyTrust {
    #[default]
    Reject,
    Temporarily,
    Always,
}

/// Used when no interactive terminal is available.
pub struct AbortResolver;

impl ConflictResolver for AbortResolver {
    fn choose(&mut self, _problem: &ResolverProblem) -> Result<Option<usize>> {
        Ok(None)
    }
}

/// The backend contract. The CLI and the output layer only ever see this
/// interface, which keeps libzypp (FFI) out of the command implementations.
pub trait Backend {
    /// Short backend name used in diagnostics.
    fn name(&self) -> &'static str;

    /// Target root directory (used to resolve root-relative paths).
    fn root(&self) -> &Path;

    /// Whether unknown packages/capabilities should be ignored (`--ignore-unknown`).
    fn ignore_unknown(&self) -> bool {
        false
    }

    fn repos(&self) -> Result<Vec<Repo>>;
    /// Hide all repositories except `aliases` from repository-based commands.
    fn set_repo_filter(&self, aliases: &[String]) -> Result<()>;
    fn add_repo(&self, request: &AddRepoRequest) -> Result<Repo>;
    fn modify_repo(&self, request: &ModifyRepoRequest) -> Result<Repo>;
    fn remove_repo(&self, alias: &str) -> Result<()>;
    fn rename_repo(&self, old_alias: &str, new_alias: &str) -> Result<Repo>;
    fn refresh(
        &self,
        aliases: &[String],
        force: bool,
        sink: &mut dyn EventSink,
    ) -> Result<RefreshReport>;

    /// Refresh the given repositories if they are enabled with autorefresh or
    /// disabled and selected by `--plus-content`, unless they were checked
    /// within the automatic refresh delay.
    fn auto_refresh(&self, aliases: &[String], sink: &mut dyn EventSink) -> Result<RefreshReport>;

    fn search(
        &self,
        query: &str,
        kind: PackageKind,
        options: &SearchOptions,
    ) -> Result<Vec<Package>>;
    fn info(
        &self,
        specs: &[String],
        kind: PackageKind,
        match_substrings: bool,
    ) -> Result<Vec<Package>>;
    fn what_provides(&self, capabilities: &[String], kind: PackageKind) -> Result<Vec<Package>>;
    fn packages(&self, filter: &PackageFilter) -> Result<Vec<Package>>;
    fn patches(&self) -> Result<Vec<Patch>>;

    /// Raw JSON fast paths for query commands. Returning `None` falls back to
    /// the typed methods above.
    fn search_json(
        &self,
        _query: &str,
        _kind: PackageKind,
        _options: &SearchOptions,
    ) -> Result<Option<String>> {
        Ok(None)
    }
    fn info_json(
        &self,
        _specs: &[String],
        _kind: PackageKind,
        _match_substrings: bool,
    ) -> Result<Option<String>> {
        Ok(None)
    }
    fn what_provides_json(
        &self,
        _capabilities: &[String],
        _kind: PackageKind,
    ) -> Result<Option<String>> {
        Ok(None)
    }
    fn packages_json(&self, _filter: &PackageFilter) -> Result<Option<String>> {
        Ok(None)
    }
    fn patches_json(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// Resolve a request into a cached, commit-ready transaction plan.
    fn resolve(
        &self,
        request: &PlanRequest,
        conflicts: &mut dyn ConflictResolver,
    ) -> Result<TransactionPlan>;

    /// Commit a plan previously returned by [`Backend::resolve`].
    fn commit(
        &self,
        plan_id: &str,
        download_only: bool,
        download_mode: DownloadMode,
        sink: &mut dyn EventSink,
    ) -> Result<CommitReport>;

    fn clean(&self, request: &CleanRequest) -> Result<CleanReport>;

    fn locks(&self) -> Result<Vec<String>>;
    fn add_lock(&self, spec: &str, kind: PackageKind) -> Result<()>;
    fn remove_lock(&self, spec: &str, kind: PackageKind) -> Result<()>;

    /// Running processes that still use deleted files (zypper `ps`).
    fn processes(&self) -> Result<Vec<ProcessInfo>>;
    /// Whether a reboot is suggested (zypper `needs-rebooting`).
    fn needs_rebooting(&self) -> Result<bool>;
    /// Detected system architecture (zypper `system-architecture`).
    fn system_architecture(&self) -> Result<String>;
    /// Target operating system ID string (zypper `targetos`).
    fn target_os(&self) -> Result<String>;

    /// Licenses and EULAs of installed packages (zypper `licenses`).
    fn licenses(&self) -> Result<Vec<PackageLicense>>;
    /// Requested locales stored under the target root.
    fn requested_locales(&self) -> Result<Vec<String>>;
    /// Replace the requested locales stored under the target root.
    fn set_requested_locales(&self, locales: &[String]) -> Result<()>;
    /// Locales supported by available packages.
    fn available_locales(&self) -> Result<Vec<String>>;
    /// Packages supporting each of the requested locales, keyed by locale.
    fn locale_packages(&self, locales: &[String]) -> Result<HashMap<String, Vec<Package>>>;
    /// Installed packages supporting a removed locale that are not still
    /// needed by any remaining requested locale.
    fn locale_removal_packages(
        &self,
        removed: &[String],
        remaining: &[String],
    ) -> Result<Vec<String>> {
        let removed_ids = removed_locale_ids(removed, remaining);
        if removed_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut current_ids: Vec<String> = remaining
            .iter()
            .flat_map(|locale| locale_fallback_codes(locale))
            .collect();
        current_ids.sort();
        current_ids.dedup();
        let current_packages: HashSet<String> = if current_ids.is_empty() {
            HashSet::new()
        } else {
            self.locale_packages(&current_ids)?
                .into_values()
                .flatten()
                .map(|package| package.name)
                .collect()
        };
        let mut names: Vec<String> = self
            .locale_packages(&removed_ids)?
            .into_values()
            .flatten()
            .filter(|package| package.is_installed() && !current_packages.contains(&package.name))
            .map(|package| package.name)
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    }
    /// Remove duplicate and/or empty locks; returns how many were removed.
    fn clean_locks(&self, only_duplicates: bool, only_empty: bool) -> Result<usize>;
    /// Configured repository index services.
    fn services(&self) -> Result<Vec<Service>>;
    fn add_service(&self, request: &AddServiceRequest) -> Result<Service>;
    fn modify_service(&self, request: &ModifyServiceRequest) -> Result<Service>;
    fn remove_service(&self, alias: &str) -> Result<()>;
    fn refresh_services(&self, force: bool, restore_status: bool) -> Result<()>;
    /// Files a resolved plan needs, resolved to their libzypp cache locations.
    fn plan_downloads(&self, plan_id: &str) -> Result<Vec<PlanDownload>>;

    /// Directory the backend uses for downloaded RPMs (the package cache).
    fn package_cache_dir(&self) -> std::path::PathBuf;

    /// Source packages corresponding to installed binary packages
    /// (zypper `source-download`).
    fn source_packages(&self) -> Result<Vec<SourcePackage>>;
    /// Download one source package to `destination`.
    fn download_source_package(&self, package: &SourcePackage, destination: &Path) -> Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub alias: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub gpg_check: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpgkey: Option<String>,
    pub priority: i32,
    pub autorefresh: bool,
    #[serde(default)]
    pub keeppackages: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// Content keywords (used by the mock backend for `--plus-content`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content_keywords: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddRepoRequest {
    pub url: String,
    pub alias: Option<String>,
    pub name: Option<String>,
    pub enabled: bool,
    pub gpg_check: bool,
    pub gpgkey: Option<String>,
    pub priority: Option<i32>,
    pub autorefresh: bool,
    #[serde(default)]
    pub keeppackages: bool,
}

/// Changes to apply to an existing repository. `None` keeps the current value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModifyRepoRequest {
    pub alias: String,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub gpg_check: Option<bool>,
    pub priority: Option<i32>,
    pub autorefresh: Option<bool>,
    pub keeppackages: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum, Default)]
#[serde(rename_all = "snake_case")]
pub enum PackageKind {
    #[default]
    Package,
    Patch,
    Pattern,
    Product,
}

impl PackageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Package => "package",
            Self::Patch => "patch",
            Self::Pattern => "pattern",
            Self::Product => "product",
        }
    }
}

impl std::fmt::Display for PackageKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Package => "package",
            Self::Patch => "patch",
            Self::Pattern => "pattern",
            Self::Product => "product",
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Package {
    pub name: String,
    /// Best available version (or the installed version when nothing newer exists).
    pub version: String,
    pub installed_version: Option<String>,
    pub arch: String,
    pub repo: String,
    pub summary: String,
    pub kind: PackageKind,
}

impl Package {
    pub fn is_installed(&self) -> bool {
        self.installed_version.is_some()
    }
}

/// A deleted file still held by a running process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessFile {
    pub path: String,
    #[serde(default)]
    pub deleted: bool,
    /// Installed package that owns the path, when it could be determined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
}

/// A running process using deleted files, plus the affected packages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub user: String,
    pub command: String,
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub files: Vec<ProcessFile>,
    #[serde(default)]
    pub packages: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PackageFilter {
    pub installed_only: bool,
    pub available_only: bool,
    pub updates_only: bool,
    /// Include newer available versions even when they are not installable
    /// candidates (zypper `list-updates --all`).
    pub all_updates: bool,
    pub kind: PackageKind,
}

/// Search flags shared by backends (zypper `search` options).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct SearchOptions {
    /// Also search summaries and descriptions.
    pub descriptions: bool,
    /// Restrict results to installed packages.
    pub installed_only: bool,
    /// Match the whole query exactly instead of as a substring.
    pub match_exact: bool,
    /// Perform a case-sensitive match.
    pub case_sensitive: bool,
    /// Search the package file list instead of names.
    pub file_list: bool,
}

/// An issue reference attached to a patch (Bugzilla, CVE, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchReference {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub href: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Patch {
    pub name: String,
    pub version: String,
    pub arch: String,
    pub repo: String,
    pub category: String,
    #[serde(default)]
    pub severity: String,
    /// zypper-style patch status: needed, applied, not-needed, unwanted, ...
    pub status: String,
    pub needed: bool,
    pub installed: bool,
    #[serde(default)]
    pub reboot_required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<PatchReference>,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanActionKind {
    Install,
    Upgrade,
    Downgrade,
    Reinstall,
    Remove,
}

impl PlanActionKind {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Upgrade => "upgrade",
            Self::Downgrade => "downgrade",
            Self::Reinstall => "reinstall",
            Self::Remove => "remove",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanActionGroup {
    Install,
    Remove,
    Update,
    Dup,
    Patch,
    Verify,
    InstallNewRecommends,
    PurgeKernels,
    SourceInstall,
    RemovePtf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanRequest {
    pub action: PlanActionGroup,
    pub specs: Vec<String>,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub kind: PackageKind,
    #[serde(default)]
    pub no_recommends: bool,
    #[serde(default)]
    pub clean_deps: bool,
    #[serde(default)]
    pub force_resolution: Option<bool>,
    /// Restrict requested packages to these repositories; all repositories
    /// remain visible to the solver for dependencies.
    #[serde(default)]
    pub from_repos: Vec<String>,
    /// The plan will not be committed, so no target object is needed.
    #[serde(default)]
    pub plan_only: bool,
    /// source-install: only install build dependencies.
    #[serde(default)]
    pub build_deps_only: bool,
    /// source-install: do not install build dependencies.
    #[serde(default)]
    pub no_build_deps: bool,
    /// Allow replacing a newer installed package with an older one.
    #[serde(default)]
    pub oldpackage: bool,
    /// Allow replacing files owned by other packages during commit.
    #[serde(default)]
    pub replace_files: bool,
    /// Allow the solver to change the vendor of installed packages.
    #[serde(default)]
    pub allow_vendor_change: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DownloadMode {
    #[default]
    Default,
    Only,
    InAdvance,
    InHeaps,
    AsNeeded,
}

impl DownloadMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Only => "only",
            Self::InAdvance => "in-advance",
            Self::InHeaps => "in-heaps",
            Self::AsNeeded => "as-needed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanAction {
    pub kind: PlanActionKind,
    pub name: String,
    pub arch: String,
    pub repo: String,
    pub version_before: Option<String>,
    pub version_after: Option<String>,
    /// True when the user explicitly asked for this package/capability.
    #[serde(default)]
    pub requested: bool,
}

/// A license agreement that packages in a transaction require (or offer for
/// information) before they can be installed. Packages with identical license
/// text are grouped together, matching zypper's confirmation prompt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LicenseAgreement {
    pub text: String,
    #[serde(default)]
    pub packages: Vec<LicensePackage>,
}

/// One package covered by a [`LicenseAgreement`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LicensePackage {
    pub name: String,
    #[serde(default)]
    pub kind: PackageKind,
    /// True for product licenses, which are accepted separately by
    /// `--auto-agree-with-product-licenses`.
    #[serde(default)]
    pub product: bool,
    /// False when the license only needs to be shown (e.g. an informational
    /// product license), not explicitly accepted.
    #[serde(default)]
    pub requires_acceptance: bool,
    /// Human-readable name (products use their summary); falls back to `name`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display_name: String,
}

impl LicensePackage {
    pub fn label(&self) -> &str {
        if self.display_name.is_empty() {
            &self.name
        } else {
            &self.display_name
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionPlan {
    pub id: String,
    pub actions: Vec<PlanAction>,
    pub download_bytes: u64,
    pub install_bytes: i64,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub licenses: Vec<LicenseAgreement>,
}

impl TransactionPlan {
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitReport {
    pub plan_id: String,
    pub actions: usize,
    pub download_bytes: u64,
    pub install_bytes: i64,
    #[serde(default)]
    pub reboot_required: bool,
}

/// License metadata of an installed package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageLicense {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub eula: String,
}

fn default_service_priority() -> u32 {
    99
}

/// A repository index service (zypper `services`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Service {
    pub alias: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: String,
    pub enabled: bool,
    #[serde(default)]
    pub autorefresh: bool,
    #[serde(rename = "type", default)]
    pub service_type: String,
    #[serde(default = "default_service_priority")]
    pub priority: u32,
    #[serde(default)]
    pub repos_to_enable: Vec<String>,
    #[serde(default)]
    pub repos_to_disable: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AddServiceRequest {
    pub alias: String,
    pub url: String,
    pub name: Option<String>,
    pub enabled: bool,
    pub autorefresh: bool,
}

#[derive(Debug, Clone)]
pub struct ModifyServiceRequest {
    pub alias: String,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub autorefresh: Option<bool>,
    pub ar_to_enable: Vec<String>,
    pub ar_to_disable: Vec<String>,
    pub rr_to_enable: Vec<String>,
    pub rr_to_disable: Vec<String>,
    pub cl_to_enable: bool,
    pub cl_to_disable: bool,
}

/// A source package needed to cover installed binary packages
/// (zypper `source-download`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePackage {
    /// Source package name (without version or `.src` suffix).
    pub name: String,
    /// Source package edition (epoch:version-release).
    pub version: String,
    /// Source package type, `src` or `nosrc`.
    pub arch: String,
    /// Full source package identifier: `name-version.arch`.
    pub longname: String,
    /// Installed binary packages built from this source package, formatted as
    /// `name-version.arch`.
    #[serde(default)]
    pub installed_packages: Vec<String>,
}

/// A file a download plan will fetch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanDownload {
    pub name: String,
    pub cached: std::path::PathBuf,
    pub target: std::path::PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshReport {
    pub repos: Vec<RepoRefresh>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoRefresh {
    pub alias: String,
    pub packages: usize,
    /// Packages whose identity was added or changed by this refresh.
    #[serde(default)]
    pub updated_packages: usize,
    /// New metadata was imported, as opposed to the cache being current.
    pub updated: bool,
    /// Why the repository could not be refreshed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What `clean` removes. Repositories are named by alias; none means all of
/// them, disabled ones included.
#[derive(Debug, Clone, Default)]
pub struct CleanRequest {
    pub aliases: Vec<String>,
    /// Downloaded packages.
    pub packages: bool,
    /// The parsed metadata cache (solv files).
    pub metadata: bool,
    /// The raw metadata cache, as downloaded.
    pub raw_metadata: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanReport {
    pub freed_bytes: u64,
}

#[derive(Debug, Clone)]
pub enum Event {
    /// A refresh of these repositories begins.
    RefreshStarted {
        aliases: Vec<String>,
    },
    /// One repository is done, in order of completion.
    Refreshed(RepoRefresh),
    Committing {
        kind: PlanActionKind,
        name: String,
        version: String,
    },
    Committed {
        kind: PlanActionKind,
        name: String,
    },
    DownloadFileStarted {
        name: String,
    },
    DownloadFileFinished {
        name: String,
    },
    /// Bytes received so far for one package download (`total` is 0 if unknown).
    DownloadFileProgress {
        name: String,
        received: u64,
        total: u64,
    },
    DownloadProgress {
        percent: u8,
        received: u64,
        total: u64,
    },
    InstallProgress {
        percent: u8,
        current: usize,
        total: usize,
        name: String,
    },
    RemoveProgress {
        percent: u8,
        current: usize,
        total: usize,
        name: String,
    },
}

/// Progress/diagnostic sink. Backends report events here instead of writing to
/// stdout, so that `--json` output stays clean.
pub trait EventSink {
    fn emit(&mut self, event: &Event);

    /// Ask whether to trust a previously unseen signing key. Non-interactive
    /// sinks reject by default.
    fn ask_key_trust(&mut self, _key: &SigningKey) -> KeyTrust {
        KeyTrust::Reject
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_requested_locales_file_is_empty() {
        let root = tempfile::tempdir().unwrap();
        assert!(read_requested_locales(root.path()).unwrap().is_empty());
    }

    #[test]
    fn unreadable_requested_locales_file_is_an_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("var/lib/zypp/RequestedLocales");
        std::fs::create_dir_all(&path).unwrap();
        let err = read_requested_locales(root.path()).unwrap_err();
        assert!(
            err.to_string().contains("cannot read"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn writes_requested_locales_atomically_and_preserves_permissions() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("var/lib/zypp");
        let path = dir.join("RequestedLocales");
        write_requested_locales(root.path(), &["fr".into(), "de".into()]).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();

        write_requested_locales(root.path(), &["ja".into(), "de".into(), "de".into()]).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "de\nja\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
        let entries: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, ["RequestedLocales"]);
    }

    #[test]
    fn locale_fallbacks_follow_libzypp_chains() {
        assert_eq!(locale_fallback_codes("de_DE"), ["de_DE", "de", "en"]);
        assert_eq!(locale_fallback_codes("pt_BR"), ["pt_BR", "en"]);
        assert_eq!(locale_fallback_codes("en_US.UTF-8"), ["en_US", "en"]);
        assert_eq!(removed_locale_ids(&["de".into()], &["fr".into()]), ["de"]);
        assert_eq!(removed_locale_ids(&["de".into()], &[]), ["de", "en"]);
        assert_eq!(
            removed_locale_ids(&["de_DE".into()], &["de".into()]),
            ["de_DE"]
        );
    }

    #[test]
    fn write_failure_reports_the_requested_locales_path() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("var/lib")).unwrap();
        std::fs::write(root.path().join("var/lib/zypp"), b"not a directory").unwrap();
        let err = write_requested_locales(root.path(), &["de".into()]).unwrap_err();
        assert!(
            err.to_string().contains("RequestedLocales"),
            "unexpected error: {err}"
        );
    }
}
