use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::backend::{
    AddRepoRequest, AddServiceRequest, Backend, CleanReport, CleanRequest, CommitReport,
    ConflictResolver, DownloadMode, Event, EventSink, LicenseAgreement, LicensePackage,
    ModifyRepoRequest, ModifyServiceRequest, Package, PackageFilter, PackageKind, PackageLicense,
    Patch, PatchReference, PlanAction, PlanActionGroup, PlanActionKind, PlanDownload, PlanRequest,
    ProcessFile, ProcessInfo, RefreshReport, Repo, RepoRefresh, SearchOptions, Service,
    SourcePackage, TransactionPlan, read_requested_locales, write_requested_locales,
};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::repo_file;

/// In-memory backend for UI development and tests.
///
/// The initial repository list comes from zypper's `.repo` files when the
/// configured repos directory exists, so `saku repos` shows the same
/// repositories as zypper. Repository additions/removals are in-memory only.
///
/// Set `SAKU_MOCK_STATE=/path/to/state.json` to persist the installed package
/// set across invocations. This makes `install` -> `remove` cycles testable
/// from the CLI without touching the real system.
pub struct MockBackend {
    state: Mutex<MockState>,
    state_file: Option<PathBuf>,
    repo_filter: Mutex<Option<HashSet<String>>>,
    root: PathBuf,
    cache_dir: PathBuf,
    plus_content: Vec<String>,
    disable_repositories: bool,
    no_cd: bool,
    no_remote: bool,
    ignore_unknown: bool,
}

struct MockState {
    repos: Vec<Repo>,
    catalog: Vec<Package>,
    patches: Vec<Patch>,
    installed: BTreeMap<String, String>,
    plans: HashMap<String, TransactionPlan>,
    locks: Vec<String>,
    services: Vec<Service>,
    next_plan: u64,
    /// Repositories whose local metadata was read by a refresh, even if it
    /// announced no content keywords.
    probed_content: HashSet<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedState {
    installed: BTreeMap<String, String>,
    #[serde(default)]
    services: Vec<Service>,
    #[serde(default)]
    locks: Vec<String>,
}

impl MockBackend {
    pub fn new(config: &Config) -> Result<Self> {
        let (seed_repos, catalog, patches, mut installed) = seed();
        let mut repos = repo_file::load_dir(&config.repos_dir)?.unwrap_or(seed_repos);
        let releasever = effective_releasever(config);
        repo_file::expand_repo_variables(&mut repos, &releasever);
        for (index, uri) in config.plus_repos.iter().enumerate() {
            let alias = format!("~plus-repo-{}", index + 1);
            let url = repo_file::normalize_repo_uri(uri)?;
            repos.push(Repo {
                name: url.clone(),
                alias,
                url,
                enabled: true,
                gpg_check: true,
                gpgkey: None,
                priority: crate::repo_file::DEFAULT_PRIORITY,
                autorefresh: true,
                keeppackages: false,
                service: None,
                content_keywords: Vec::new(),
            });
        }
        let state_file = std::env::var_os("SAKU_MOCK_STATE").map(PathBuf::from);
        let mut services = if config.services_dir_explicit || config.root != Path::new("/") {
            load_services_dir(&config.services_dir)
        } else {
            Vec::new()
        };
        let mut locks = Vec::new();

        if let Some(path) = &state_file
            && path.is_file()
        {
            let data = fs::read_to_string(path)?;
            let persisted: PersistedState = serde_json::from_str(&data)?;
            installed = persisted.installed;
            for service in persisted.services {
                if let Some(existing) = services
                    .iter_mut()
                    .find(|known| known.alias == service.alias)
                {
                    *existing = service;
                } else {
                    services.push(service);
                }
            }
            locks = persisted.locks;
        }
        if config.disable_system_resolvables {
            installed = BTreeMap::new();
        }

        let cache_dir = if config.cache_dir_explicit
            || config.pkg_cache_dir.is_some()
            || config.root != Path::new("/")
        {
            config.package_cache_dir()
        } else {
            // The mock backend is used by non-root test/development runs. Keep
            // its fabricated package downloads out of the system cache.
            std::env::temp_dir().join(format!("saku-mock-cache-{}", std::process::id()))
        };

        Ok(Self {
            state: Mutex::new(MockState {
                repos,
                catalog,
                patches,
                installed,
                plans: HashMap::new(),
                locks,
                services,
                next_plan: 1,
                probed_content: HashSet::new(),
            }),
            state_file,
            repo_filter: Mutex::new(None),
            root: config.root.clone(),
            cache_dir,
            plus_content: config.plus_content.clone(),
            disable_repositories: config.disable_repositories,
            no_cd: config.no_cd,
            no_remote: config.no_remote,
            ignore_unknown: config.ignore_unknown,
        })
    }

    fn repo_allowed(&self, alias: &str) -> bool {
        self.repo_filter
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|allowed| allowed.contains(alias))
    }

    fn repo_ignored_by_options(&self, repo: &Repo) -> bool {
        (self.no_cd && repo_url_is_cd(&repo.url))
            || (self.no_remote && repo_url_is_remote(&repo.url))
    }

    fn repo_usable(&self, repo: &Repo, plus_enabled: &HashSet<String>) -> bool {
        if self.repo_ignored_by_options(repo) {
            return false;
        }
        repo.enabled || plus_enabled.contains(&repo.alias)
    }

    fn plus_content_enabled(&self, repos: &[Repo]) -> HashSet<String> {
        let (mut enabled, keywords) = plus_content_selection(repos, &self.plus_content);
        if keywords.is_empty() {
            return enabled;
        }
        for repo in repos {
            if repo.enabled || self.repo_ignored_by_options(repo) {
                continue;
            }
            if repo
                .content_keywords
                .iter()
                .any(|keyword| keywords.contains(keyword.trim()))
            {
                enabled.insert(repo.alias.clone());
            }
        }
        enabled
    }

    fn active_repo_aliases(&self, state: &MockState) -> HashSet<String> {
        if self.disable_repositories {
            return HashSet::new();
        }
        let allowed = self.repo_filter.lock().unwrap();
        let plus_enabled = self.plus_content_enabled(&state.repos);
        state
            .repos
            .iter()
            .filter(|repo| {
                allowed.as_ref().is_none_or(|set| set.contains(&repo.alias))
                    && self.repo_usable(repo, &plus_enabled)
            })
            .map(|repo| repo.alias.clone())
            .collect()
    }

    fn query_packages(&self, state: &MockState) -> Vec<Package> {
        let active = self.active_repo_aliases(state);
        let mut packages: Vec<Package> = state
            .catalog
            .iter()
            .filter(|package| active.contains(&package.repo))
            .map(|package| view(package, &state.installed))
            .collect();
        let has_repo_filter = self.repo_filter.lock().unwrap().is_some();
        if has_repo_filter && !self.disable_repositories {
            return packages;
        }
        // The system repository is always visible (unless asked to ignore
        // installed resolvables). Add installed packages that have no visible
        // repository candidate so installed-only/system queries still work
        // with --disable-repositories or disabled repositories.
        for (name, version) in &state.installed {
            if packages.iter().any(|package| package.name == *name) {
                continue;
            }
            let mut package = state
                .catalog
                .iter()
                .find(|package| package.name == *name)
                .cloned()
                .unwrap_or_else(|| {
                    pkg(
                        name,
                        version,
                        "x86_64",
                        "@System",
                        "Installed package",
                        PackageKind::Package,
                    )
                });
            package.repo = "@System".to_string();
            package.version = version.clone();
            package.installed_version = Some(version.clone());
            packages.push(package);
        }
        packages
    }

    fn persist(&self, state: &MockState) -> Result<()> {
        let Some(path) = &self.state_file else {
            return Ok(());
        };

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let data = serde_json::to_string_pretty(&PersistedState {
            installed: state.installed.clone(),
            services: state.services.clone(),
            locks: state.locks.clone(),
        })?;
        fs::write(path, data)?;
        Ok(())
    }

    fn refresh_repos(
        &self,
        aliases: &[String],
        automatic: bool,
        sink: &mut dyn EventSink,
    ) -> Result<RefreshReport> {
        if automatic && aliases.is_empty() {
            return Ok(RefreshReport { repos: Vec::new() });
        }
        let mut state = self.state.lock().unwrap();
        struct Selected {
            alias: String,
            force_include: bool,
        }
        let named = !automatic && !aliases.is_empty();
        let mut selected: Vec<Selected> = Vec::new();
        if named {
            for alias in aliases {
                let repo = state
                    .repos
                    .iter()
                    .find(|repo| &repo.alias == alias)
                    .filter(|_repo| self.repo_allowed(alias))
                    .ok_or_else(|| Error::RepoNotFound(alias.clone()))?;
                if self.repo_ignored_by_options(repo) {
                    continue;
                }
                selected.push(Selected {
                    alias: alias.clone(),
                    force_include: true,
                });
            }
        } else {
            let (_, keywords) = plus_content_selection(&state.repos, &self.plus_content);
            let plus_enabled = self.plus_content_enabled(&state.repos);
            let alias_filter: Option<HashSet<&str>> = if automatic && !aliases.is_empty() {
                Some(aliases.iter().map(String::as_str).collect())
            } else {
                None
            };
            for repo in &state.repos {
                if !self.repo_allowed(&repo.alias) || self.repo_ignored_by_options(repo) {
                    continue;
                }
                if let Some(filter) = &alias_filter
                    && !filter.contains(repo.alias.as_str())
                {
                    continue;
                }
                if automatic && !repo.autorefresh {
                    continue;
                }
                if repo.enabled || plus_enabled.contains(&repo.alias) {
                    selected.push(Selected {
                        alias: repo.alias.clone(),
                        force_include: false,
                    });
                    continue;
                }
                if keywords.is_empty() || repo_url_is_cd(&repo.url) {
                    continue;
                }
                let known =
                    !repo.content_keywords.is_empty() || state.probed_content.contains(&repo.alias);
                if known {
                    if repo
                        .content_keywords
                        .iter()
                        .any(|keyword| keywords.contains(keyword))
                    {
                        selected.push(Selected {
                            alias: repo.alias.clone(),
                            force_include: false,
                        });
                    }
                    continue;
                }
                selected.push(Selected {
                    alias: repo.alias.clone(),
                    force_include: false,
                });
            }
        }

        let mut probed = Vec::new();
        for item in &selected {
            if let Some(repo) = state.repos.iter_mut().find(|repo| repo.alias == item.alias)
                && let Some(keywords) = read_local_repo_keywords(&repo.url)
            {
                repo.content_keywords = keywords;
                probed.push(item.alias.clone());
            }
        }
        for alias in probed {
            state.probed_content.insert(alias);
        }

        let plus_enabled = self.plus_content_enabled(&state.repos);
        let mut reports = Vec::new();
        for item in selected {
            let Some(repo) = state.repos.iter().find(|repo| repo.alias == item.alias) else {
                continue;
            };
            if !item.force_include && !(repo.enabled || plus_enabled.contains(&repo.alias)) {
                continue;
            }
            let packages = state
                .catalog
                .iter()
                .filter(|package| package.repo == repo.alias)
                .count();
            let fail = std::env::var("SAKU_MOCK_REFRESH_FAIL")
                .is_ok_and(|value| value == "1" || value == "*" || value == repo.alias);
            let updated_packages = if fail {
                0
            } else {
                std::env::var("SAKU_MOCK_REFRESH_UPDATED")
                    .ok()
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(0)
                    .min(packages)
            };
            reports.push(RepoRefresh {
                alias: repo.alias.clone(),
                packages,
                updated_packages,
                updated: updated_packages > 0,
                error: fail.then(|| format!("mock refresh failure: {}", repo.alias)),
            });
        }
        sink.emit(&Event::RefreshStarted {
            aliases: reports.iter().map(|repo| repo.alias.clone()).collect(),
        });
        for report in &reports {
            sink.emit(&Event::Refreshed(report.clone()));
        }
        Ok(RefreshReport { repos: reports })
    }
}

impl Backend for MockBackend {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn ignore_unknown(&self) -> bool {
        self.ignore_unknown
    }

    fn repos(&self) -> Result<Vec<Repo>> {
        let state = self.state.lock().unwrap();
        let plus_enabled = self.plus_content_enabled(&state.repos);
        Ok(state
            .repos
            .iter()
            .filter(|repo| self.repo_allowed(&repo.alias))
            .map(|repo| {
                let mut repo = repo.clone();
                if plus_enabled.contains(&repo.alias) {
                    repo.enabled = true;
                }
                repo
            })
            .collect())
    }

    fn set_repo_filter(&self, aliases: &[String]) -> Result<()> {
        *self.repo_filter.lock().unwrap() = if aliases.is_empty() {
            None
        } else {
            Some(aliases.iter().cloned().collect())
        };
        Ok(())
    }

    fn add_repo(&self, request: &AddRepoRequest) -> Result<Repo> {
        let mut state = self.state.lock().unwrap();
        let alias = request
            .alias
            .clone()
            .unwrap_or_else(|| alias_from_url(&request.url));

        if alias.is_empty() {
            return Err(Error::InvalidArgs(
                "cannot derive a repository alias from URL".into(),
            ));
        }
        if state.repos.iter().any(|repo| repo.alias == alias) {
            return Err(Error::RepoAlreadyExists(alias));
        }

        let repo = Repo {
            name: request.name.clone().unwrap_or_else(|| alias.clone()),
            alias,
            url: request.url.clone(),
            enabled: request.enabled,
            gpg_check: request.gpg_check,
            gpgkey: request.gpgkey.clone(),
            priority: request
                .priority
                .map(|priority| if priority >= 1 { priority } else { 99 })
                .unwrap_or(99),
            autorefresh: request.autorefresh,
            keeppackages: request.keeppackages,
            service: None,
            content_keywords: Vec::new(),
        };
        state.repos.push(repo.clone());
        Ok(repo)
    }

    fn modify_repo(&self, request: &ModifyRepoRequest) -> Result<Repo> {
        let mut state = self.state.lock().unwrap();
        let repo = state
            .repos
            .iter_mut()
            .find(|repo| repo.alias == request.alias)
            .ok_or_else(|| Error::RepoNotFound(request.alias.clone()))?;
        if let Some(name) = &request.name {
            repo.name = name.clone();
        }
        if let Some(enabled) = request.enabled {
            repo.enabled = enabled;
        }
        if let Some(gpg_check) = request.gpg_check {
            repo.gpg_check = gpg_check;
        }
        if let Some(priority) = request.priority {
            repo.priority = if priority >= 1 { priority } else { 99 };
        }
        if let Some(autorefresh) = request.autorefresh {
            repo.autorefresh = autorefresh;
        }
        if let Some(keeppackages) = request.keeppackages {
            repo.keeppackages = keeppackages;
        }
        Ok(repo.clone())
    }

    fn remove_repo(&self, alias: &str) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let before = state.repos.len();
        state.repos.retain(|repo| repo.alias != alias);
        if state.repos.len() == before {
            return Err(Error::RepoNotFound(alias.to_string()));
        }
        Ok(())
    }

    fn rename_repo(&self, old_alias: &str, new_alias: &str) -> Result<Repo> {
        let mut state = self.state.lock().unwrap();
        if old_alias != new_alias && state.repos.iter().any(|repo| repo.alias == new_alias) {
            return Err(Error::RepoAlreadyExists(new_alias.to_string()));
        }
        let Some(repo) = state.repos.iter_mut().find(|repo| repo.alias == old_alias) else {
            return Err(Error::RepoNotFound(old_alias.to_string()));
        };
        repo.alias = new_alias.to_string();
        Ok(repo.clone())
    }

    fn refresh(
        &self,
        aliases: &[String],
        _force: bool,
        sink: &mut dyn EventSink,
    ) -> Result<RefreshReport> {
        self.refresh_repos(aliases, false, sink)
    }

    fn auto_refresh(&self, aliases: &[String], sink: &mut dyn EventSink) -> Result<RefreshReport> {
        if self.disable_repositories {
            return Ok(RefreshReport { repos: Vec::new() });
        }
        self.refresh_repos(aliases, true, sink)
    }

    fn search(
        &self,
        query: &str,
        kind: PackageKind,
        options: &SearchOptions,
    ) -> Result<Vec<Package>> {
        if kind != PackageKind::Package {
            return Ok(Vec::new());
        }
        let state = self.state.lock().unwrap();
        let mut results: Vec<Package> = self
            .query_packages(&state)
            .into_iter()
            .filter(|package| {
                let primary = if options.file_list {
                    package_file_matches(package, query, options)
                } else {
                    text_matches(
                        &package.name,
                        query,
                        options.match_exact,
                        options.case_sensitive,
                    )
                };
                primary
                    || (options.descriptions
                        && text_matches(
                            &package.summary,
                            query,
                            options.match_exact,
                            options.case_sensitive,
                        ))
            })
            .filter(|package| !options.installed_only || package.is_installed())
            .collect();
        results.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(results)
    }

    fn info(
        &self,
        specs: &[String],
        kind: PackageKind,
        match_substrings: bool,
    ) -> Result<Vec<Package>> {
        if kind != PackageKind::Package && !specs.is_empty() {
            if self.ignore_unknown {
                return Ok(Vec::new());
            }
            return Err(Error::PackageNotFound(specs[0].clone()));
        }
        let state = self.state.lock().unwrap();
        let packages = self.query_packages(&state);
        let mut results = Vec::new();
        for spec in specs {
            let mut matched: Vec<&Package> = packages
                .iter()
                .filter(|package| {
                    if match_substrings {
                        package.name.to_lowercase().contains(&spec.to_lowercase())
                    } else {
                        package.name == *spec
                    }
                })
                .collect();
            if matched.is_empty() {
                if self.ignore_unknown {
                    continue;
                }
                return Err(Error::PackageNotFound(spec.clone()));
            }
            matched.sort_by(|a, b| a.name.cmp(&b.name));
            results.extend(matched.into_iter().cloned());
        }
        Ok(results)
    }

    fn what_provides(&self, capabilities: &[String], kind: PackageKind) -> Result<Vec<Package>> {
        if kind != PackageKind::Package {
            return Ok(Vec::new());
        }
        let state = self.state.lock().unwrap();
        let packages = self.query_packages(&state);
        let mut results = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for capability in capabilities {
            let capability = capability.trim();
            if capability.is_empty() {
                continue;
            }
            for package in packages
                .iter()
                .filter(|package| provides_package(package, capability))
            {
                if seen.insert((
                    package.name.clone(),
                    package.version.clone(),
                    package.arch.clone(),
                    package.repo.clone(),
                )) {
                    results.push(package.clone());
                }
            }
        }
        results.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(results)
    }

    fn packages(&self, filter: &PackageFilter) -> Result<Vec<Package>> {
        if filter.kind != PackageKind::Package {
            return Ok(Vec::new());
        }
        let state = self.state.lock().unwrap();
        let mut packages: Vec<Package> = self
            .query_packages(&state)
            .into_iter()
            .filter(|package| {
                if filter.installed_only && !package.is_installed() {
                    return false;
                }
                if filter.available_only && package.is_installed() {
                    return false;
                }
                if filter.updates_only && !has_update(package) {
                    return false;
                }
                true
            })
            .collect();
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(packages)
    }

    fn patches(&self) -> Result<Vec<Patch>> {
        let state = self.state.lock().unwrap();
        let active = self.active_repo_aliases(&state);
        let mut patches: Vec<Patch> = state
            .patches
            .iter()
            .filter(|patch| active.contains(&patch.repo))
            .map(|patch| {
                let installed_version = state.installed.get(&patch.name);
                let installed = installed_version.is_some();
                let needed = installed_version.is_none_or(|version| version != &patch.version);
                Patch {
                    installed,
                    needed,
                    status: if needed {
                        "needed".to_string()
                    } else {
                        "applied".to_string()
                    },
                    ..patch.clone()
                }
            })
            .collect();
        patches.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(patches)
    }

    fn resolve(
        &self,
        request: &PlanRequest,
        _conflicts: &mut dyn ConflictResolver,
    ) -> Result<TransactionPlan> {
        let valid_kind = match request.action {
            PlanActionGroup::Patch => request.kind == PackageKind::Patch,
            _ => request.kind == PackageKind::Package,
        };
        if !valid_kind {
            return Err(Error::PackageNotFound(
                request.specs.first().cloned().unwrap_or_default(),
            ));
        }
        let mut state = self.state.lock().unwrap();
        let active_aliases = self.active_repo_aliases(&state);
        let active = |package: &Package| active_aliases.contains(&package.repo);
        let from_match = |package: &Package| {
            request.from_repos.is_empty() || request.from_repos.contains(&package.repo)
        };
        let mut actions = Vec::new();
        let mut warnings = Vec::new();

        match request.action {
            PlanActionGroup::Install => {
                for spec in &request.specs {
                    let entry = state
                        .catalog
                        .iter()
                        .find(|package| {
                            package.name == *spec && active(package) && from_match(package)
                        })
                        .or_else(|| {
                            let mut providers: Vec<&Package> = state
                                .catalog
                                .iter()
                                .filter(|package| {
                                    active(package)
                                        && from_match(package)
                                        && provides_package(package, spec)
                                })
                                .collect();
                            providers.sort_by(|a, b| a.name.cmp(&b.name));
                            providers.into_iter().next()
                        });
                    let Some(entry) = entry else {
                        if self.ignore_unknown {
                            warnings.push(format!("package '{spec}' not found"));
                            continue;
                        }
                        return Err(Error::PackageNotFound(spec.clone()));
                    };
                    let installed = state.installed.get(&entry.name).cloned();
                    let kind = match &installed {
                        None => PlanActionKind::Install,
                        Some(version) if version != &entry.version => PlanActionKind::Upgrade,
                        Some(_) if request.force => PlanActionKind::Reinstall,
                        Some(_) => {
                            warnings.push(format!(
                                "'{}' is already installed; use --force to reinstall",
                                entry.name
                            ));
                            continue;
                        }
                    };
                    actions.push(action_for(kind, entry, installed.clone(), true));
                }
            }

            PlanActionGroup::Remove | PlanActionGroup::RemovePtf => {
                for spec in &request.specs {
                    let Some(name) = resolve_installed(&state.installed, spec) else {
                        let known = state.installed.contains_key(spec)
                            || state.catalog.iter().any(|package| {
                                package.name == *spec || provides_package(package, spec)
                            });
                        if !known && !self.ignore_unknown {
                            return Err(Error::PackageNotFound(spec.clone()));
                        }
                        warnings.push(format!("'{spec}' is not installed"));
                        continue;
                    };
                    let version = state.installed.get(name).cloned();
                    let entry = state
                        .catalog
                        .iter()
                        .find(|package| package.name == name)
                        .cloned()
                        .unwrap_or_else(|| {
                            pkg(
                                name,
                                version.as_deref().unwrap_or("1.0-1.1"),
                                "x86_64",
                                "repo-oss",
                                "Mock installed package",
                                PackageKind::Package,
                            )
                        });
                    actions.push(action_for(PlanActionKind::Remove, &entry, version, true));
                }
            }

            PlanActionGroup::Patch => {
                let wanted: Vec<Patch> = if request.specs.is_empty() {
                    state
                        .patches
                        .iter()
                        .filter(|patch| {
                            active_aliases.contains(&patch.repo)
                                && from_match_repo(&request.from_repos, &patch.repo)
                                && patch.category != "optional"
                                && state
                                    .installed
                                    .get(&patch.name)
                                    .is_none_or(|version| version != &patch.version)
                        })
                        .cloned()
                        .collect()
                } else {
                    let mut wanted = Vec::new();
                    for spec in &request.specs {
                        match state.patches.iter().find(|patch| {
                            patch.name == *spec && active_aliases.contains(&patch.repo)
                        }) {
                            Some(patch) => wanted.push(patch.clone()),
                            None if self.ignore_unknown => {
                                warnings.push(format!("patch '{spec}' not found"));
                            }
                            None => return Err(Error::PackageNotFound(spec.clone())),
                        }
                    }
                    wanted
                };

                for patch in wanted {
                    let installed = state.installed.get(&patch.name).cloned();
                    if installed.as_deref() == Some(patch.version.as_str()) {
                        warnings.push(format!("patch '{}' is already applied", patch.name));
                        continue;
                    }
                    let kind = match installed {
                        Some(_) => PlanActionKind::Upgrade,
                        None => PlanActionKind::Install,
                    };
                    actions.push(patch_action_for(kind, &patch, installed, true));
                }
            }

            PlanActionGroup::Update | PlanActionGroup::Dup => {
                let requested = !request.specs.is_empty();
                let candidates: Vec<String> = if request.specs.is_empty() {
                    state.installed.keys().cloned().collect()
                } else {
                    let mut candidates = Vec::new();
                    for spec in &request.specs {
                        match resolve_installed(&state.installed, spec) {
                            Some(name) => candidates.push(name.to_string()),
                            None if self.ignore_unknown => {
                                warnings.push(format!("package '{spec}' is not installed"));
                            }
                            None => return Err(Error::PackageNotFound(spec.clone())),
                        }
                    }
                    candidates
                };

                for name in candidates {
                    let installed = state.installed.get(&name).cloned();
                    let Some(entry) = state.catalog.iter().find(|package| {
                        package.name == name && active(package) && from_match(package)
                    }) else {
                        continue;
                    };
                    if installed.as_deref() != Some(entry.version.as_str()) {
                        actions.push(action_for(
                            PlanActionKind::Upgrade,
                            entry,
                            installed,
                            requested,
                        ));
                    }
                }
            }

            PlanActionGroup::Verify
            | PlanActionGroup::InstallNewRecommends
            | PlanActionGroup::PurgeKernels => {}

            PlanActionGroup::SourceInstall => {
                if request.specs.is_empty() {
                    return Err(Error::Backend(
                        "source-install requires a source package name".into(),
                    ));
                }
                for spec in &request.specs {
                    if self.ignore_unknown {
                        warnings.push(format!("source package not found: {spec}"));
                    } else {
                        return Err(Error::NotFound(format!("source package not found: {spec}")));
                    }
                }
            }
        }

        let id = format!("mock-{}", state.next_plan);
        state.next_plan += 1;

        let download_bytes = actions
            .iter()
            .filter(|action| action.kind != PlanActionKind::Remove)
            .count() as u64
            * 512
            * 1024;
        let install_bytes: i64 = actions
            .iter()
            .map(|action| match action.kind {
                PlanActionKind::Remove => -2 * 1024 * 1024,
                _ => 2 * 1024 * 1024,
            })
            .sum();

        let mut licenses: Vec<LicenseAgreement> = Vec::new();
        for action in &actions {
            if action.kind == PlanActionKind::Remove {
                continue;
            }
            let Some(text) = license_for(&action.name) else {
                continue;
            };
            let package = LicensePackage {
                name: action.name.clone(),
                kind: PackageKind::Package,
                product: false,
                requires_acceptance: true,
                display_name: action.name.clone(),
            };
            if let Some(agreement) = licenses.iter_mut().find(|agreement| agreement.text == text) {
                agreement.packages.push(package);
            } else {
                licenses.push(LicenseAgreement {
                    text: text.to_string(),
                    packages: vec![package],
                });
            }
        }

        let plan = TransactionPlan {
            id: id.clone(),
            actions,
            // The mock fabricates plausible sizes so the CLI layout can be
            // exercised. The zypp backend reports real values.
            download_bytes,
            install_bytes,
            warnings,
            licenses,
        };
        state.plans.insert(id, plan.clone());
        Ok(plan)
    }

    fn commit(
        &self,
        plan_id: &str,
        download_only: bool,
        _download_mode: DownloadMode,
        sink: &mut dyn EventSink,
    ) -> Result<CommitReport> {
        if std::env::var_os("SAKU_MOCK_FAIL_COMMIT").is_some() {
            return Err(Error::CommitFailed("mock commit failure".into()));
        }
        let mut state = self.state.lock().unwrap();
        let plan = state
            .plans
            .remove(plan_id)
            .ok_or_else(|| Error::PlanNotFound(plan_id.to_string()))?;

        let reboot_required = plan.actions.iter().any(|action| {
            state
                .patches
                .iter()
                .any(|patch| patch.name == action.name && patch.reboot_required)
        });

        if download_only {
            for action in &plan.actions {
                if action.kind == PlanActionKind::Remove {
                    continue;
                }
                let path = self.cache_dir.join("mock").join(mock_rpm_name(action));
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(
                    path,
                    format!(
                        "mock rpm: {} {}\n",
                        action.name,
                        action.version_after.as_deref().unwrap_or("")
                    ),
                )?;
            }
        }

        if !download_only {
            for action in &plan.actions {
                let version = action
                    .version_after
                    .clone()
                    .or_else(|| action.version_before.clone())
                    .unwrap_or_default();

                sink.emit(&Event::Committing {
                    kind: action.kind,
                    name: action.name.clone(),
                    version: version.clone(),
                });

                match action.kind {
                    PlanActionKind::Remove => {
                        state.installed.remove(&action.name);
                    }
                    _ => {
                        state.installed.insert(action.name.clone(), version);
                    }
                }

                sink.emit(&Event::Committed {
                    kind: action.kind,
                    name: action.name.clone(),
                });
            }

            self.persist(&state)?;
        }

        Ok(CommitReport {
            plan_id: plan.id,
            actions: plan.actions.len(),
            download_bytes: plan.download_bytes,
            install_bytes: plan.install_bytes,
            reboot_required,
        })
    }

    fn clean(&self, request: &CleanRequest) -> Result<CleanReport> {
        // The mock keeps no caches, but unknown repositories are still an error.
        let state = self.state.lock().unwrap();
        for alias in &request.aliases {
            if !state.repos.iter().any(|repo| &repo.alias == alias) || !self.repo_allowed(alias) {
                return Err(Error::RepoNotFound(alias.clone()));
            }
        }
        Ok(CleanReport { freed_bytes: 0 })
    }

    fn locks(&self) -> Result<Vec<String>> {
        Ok(self.state.lock().unwrap().locks.clone())
    }

    fn add_lock(&self, spec: &str, kind: PackageKind) -> Result<()> {
        let entry = format!("{}:{}", kind.as_str(), spec);
        let mut state = self.state.lock().unwrap();
        if !state.locks.contains(&entry) {
            state.locks.push(entry);
        }
        self.persist(&state)?;
        Ok(())
    }

    fn remove_lock(&self, spec: &str, kind: PackageKind) -> Result<()> {
        let entry = format!("{}:{}", kind.as_str(), spec);
        let mut state = self.state.lock().unwrap();
        state.locks.retain(|lock| lock != &entry);
        self.persist(&state)?;
        Ok(())
    }

    fn processes(&self) -> Result<Vec<ProcessInfo>> {
        let state = self.state.lock().unwrap();
        let mut processes = Vec::new();
        let mut zypper_files = Vec::new();
        for (path, package) in [
            ("/usr/lib64/libzypp.so.17", "libzypp"),
            ("/usr/bin/zypper", "zypper"),
        ] {
            if state.installed.contains_key(package) {
                zypper_files.push(ProcessFile {
                    path: path.to_string(),
                    deleted: true,
                    package: Some(package.to_string()),
                });
            }
        }
        if !zypper_files.is_empty() {
            let packages: Vec<String> = zypper_files
                .iter()
                .filter_map(|file| file.package.clone())
                .collect();
            processes.push(ProcessInfo {
                pid: 1234,
                ppid: 1,
                uid: 0,
                user: "root".to_string(),
                command: "zypper".to_string(),
                service: String::new(),
                files: zypper_files,
                packages,
            });
        }
        if state.installed.contains_key("vim") {
            processes.push(ProcessInfo {
                pid: 2345,
                ppid: 1,
                uid: 0,
                user: "root".to_string(),
                command: "vim".to_string(),
                service: "vim".to_string(),
                files: vec![ProcessFile {
                    path: "/usr/bin/vim".to_string(),
                    deleted: true,
                    package: Some("vim".to_string()),
                }],
                packages: vec!["vim".to_string()],
            });
        }
        Ok(processes)
    }

    fn needs_rebooting(&self) -> Result<bool> {
        Ok(self.root.join("run/reboot-needed").exists())
    }

    fn system_architecture(&self) -> Result<String> {
        Ok(std::env::consts::ARCH.to_string())
    }

    fn target_os(&self) -> Result<String> {
        Ok(format!("mock-{}", std::env::consts::ARCH))
    }

    fn licenses(&self) -> Result<Vec<PackageLicense>> {
        let state = self.state.lock().unwrap();
        let mut licenses: Vec<PackageLicense> = state
            .installed
            .iter()
            .filter_map(|(name, version)| {
                let package = state.catalog.iter().find(|package| &package.name == name)?;
                Some(PackageLicense {
                    name: name.clone(),
                    version: version.clone(),
                    arch: package.arch.clone(),
                    license: mock_license(name).to_string(),
                    eula: String::new(),
                })
            })
            .collect();
        licenses.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(licenses)
    }

    fn requested_locales(&self) -> Result<Vec<String>> {
        read_requested_locales(&self.root)
    }

    fn set_requested_locales(&self, locales: &[String]) -> Result<()> {
        write_requested_locales(&self.root, locales)
    }

    fn available_locales(&self) -> Result<Vec<String>> {
        Ok(vec![
            "de".into(),
            "en".into(),
            "en_US".into(),
            "fr".into(),
            "ja".into(),
        ])
    }

    fn locale_packages(&self, locales: &[String]) -> Result<HashMap<String, Vec<Package>>> {
        let state = self.state.lock().unwrap();
        Ok(locales
            .iter()
            .map(|locale| {
                let packages = mock_locale_package_names(locale)
                    .into_iter()
                    .map(|name| {
                        if let Some(package) =
                            state.catalog.iter().find(|package| package.name == name)
                        {
                            view(package, &state.installed)
                        } else {
                            let mut package = pkg(
                                &name,
                                "1.0-1.1",
                                "x86_64",
                                "repo-oss",
                                "Mock locale package",
                                PackageKind::Package,
                            );
                            package.installed_version = state.installed.get(&name).cloned();
                            package
                        }
                    })
                    .collect();
                (locale.clone(), packages)
            })
            .collect())
    }

    fn clean_locks(&self, only_duplicates: bool, only_empty: bool) -> Result<usize> {
        let mut state = self.state.lock().unwrap();
        let before = state.locks.len();
        if only_duplicates || !only_empty {
            let mut seen = HashSet::new();
            state.locks.retain(|lock| seen.insert(lock.clone()));
        }
        if only_empty || !only_duplicates {
            state.locks.retain(|lock| {
                let spec = lock.split_once(':').map_or(lock.as_str(), |(_, spec)| spec);
                !spec.trim().is_empty()
            });
        }
        self.persist(&state)?;
        Ok(before.saturating_sub(state.locks.len()))
    }

    fn services(&self) -> Result<Vec<Service>> {
        let mut services = self.state.lock().unwrap().services.clone();
        services.sort_by(|a, b| a.alias.cmp(&b.alias));
        Ok(services)
    }

    fn add_service(&self, request: &AddServiceRequest) -> Result<Service> {
        let mut state = self.state.lock().unwrap();
        if state
            .services
            .iter()
            .any(|service| service.alias == request.alias)
        {
            return Err(Error::AlreadyExists(format!(
                "service already exists: {}",
                request.alias
            )));
        }
        let service = Service {
            alias: request.alias.clone(),
            name: request
                .name
                .clone()
                .unwrap_or_else(|| request.alias.clone()),
            url: request.url.clone(),
            enabled: request.enabled,
            autorefresh: request.autorefresh,
            service_type: "RIS".to_string(),
            priority: 99,
            repos_to_enable: Vec::new(),
            repos_to_disable: Vec::new(),
        };
        state.services.push(service.clone());
        self.persist(&state)?;
        Ok(service)
    }

    fn modify_service(&self, request: &ModifyServiceRequest) -> Result<Service> {
        let mut state = self.state.lock().unwrap();
        let service = state
            .services
            .iter_mut()
            .find(|service| service.alias == request.alias)
            .ok_or_else(|| Error::InvalidArgs(format!("service not found: {}", request.alias)))?;
        if let Some(name) = &request.name {
            service.name = name.clone();
        }
        if let Some(enabled) = request.enabled {
            service.enabled = enabled;
        }
        if let Some(autorefresh) = request.autorefresh {
            service.autorefresh = autorefresh;
        }
        if request.cl_to_enable {
            service.repos_to_enable.clear();
        }
        if request.cl_to_disable {
            service.repos_to_disable.clear();
        }
        for alias in &request.ar_to_enable {
            if !service.repos_to_enable.contains(alias) {
                service.repos_to_enable.push(alias.clone());
            }
            service.repos_to_enable.sort();
        }
        for alias in &request.ar_to_disable {
            if !service.repos_to_disable.contains(alias) {
                service.repos_to_disable.push(alias.clone());
            }
            service.repos_to_disable.sort();
        }
        for alias in &request.rr_to_enable {
            service.repos_to_enable.retain(|known| known != alias);
        }
        for alias in &request.rr_to_disable {
            service.repos_to_disable.retain(|known| known != alias);
        }
        let result = service.clone();
        self.persist(&state)?;
        Ok(result)
    }

    fn remove_service(&self, alias: &str) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let before = state.services.len();
        state.services.retain(|service| service.alias != alias);
        if state.services.len() == before {
            return Err(Error::InvalidArgs(format!("service not found: {alias}")));
        }
        self.persist(&state)?;
        Ok(())
    }

    fn refresh_services(&self, _force: bool, _restore_status: bool) -> Result<()> {
        Ok(())
    }

    fn plan_downloads(&self, plan_id: &str) -> Result<Vec<PlanDownload>> {
        let state = self.state.lock().unwrap();
        let plan = state
            .plans
            .get(plan_id)
            .ok_or_else(|| Error::PlanNotFound(plan_id.to_string()))?;
        Ok(plan
            .actions
            .iter()
            .filter(|action| action.kind != PlanActionKind::Remove)
            .map(|action| {
                let name = mock_rpm_name(action);
                let cached = self.cache_dir.join("mock").join(&name);
                let target = self.cache_dir.join("mock/.preload").join(&name);
                PlanDownload {
                    name,
                    cached,
                    target,
                }
            })
            .collect())
    }

    fn package_cache_dir(&self) -> PathBuf {
        self.cache_dir.clone()
    }

    fn source_packages(&self) -> Result<Vec<SourcePackage>> {
        let state = self.state.lock().unwrap();
        let mut sources: BTreeMap<String, SourcePackage> = BTreeMap::new();
        for (name, version) in &state.installed {
            let package = state.catalog.iter().find(|package| &package.name == name);
            if package.is_none() && state.patches.iter().any(|patch| &patch.name == name) {
                continue;
            }
            let arch = package
                .map(|package| package.arch.as_str())
                .unwrap_or("noarch");
            let longname = format!("{name}-{version}.src");
            let entry = sources
                .entry(longname.clone())
                .or_insert_with(|| SourcePackage {
                    name: name.clone(),
                    version: version.clone(),
                    arch: "src".to_string(),
                    longname,
                    installed_packages: Vec::new(),
                });
            entry
                .installed_packages
                .push(format!("{name}-{version}.{arch}"));
        }
        let mut result: Vec<SourcePackage> = sources.into_values().collect();
        for source in &mut result {
            source.installed_packages.sort();
        }
        Ok(result)
    }

    fn download_source_package(&self, package: &SourcePackage, destination: &Path) -> Result<()> {
        let state = self.state.lock().unwrap();
        let active = self.active_repo_aliases(&state);
        let available = state
            .catalog
            .iter()
            .any(|candidate| candidate.name == package.name && active.contains(&candidate.repo));
        if !available {
            return Err(Error::Backend(format!(
                "Source package '{}' is not provided by any repository.",
                package.longname
            )));
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(
            destination,
            format!(
                "mock source rpm: {}\ninstalled: {}\n",
                package.longname,
                package.installed_packages.join(", ")
            ),
        )?;
        Ok(())
    }
}

fn mock_rpm_name(action: &PlanAction) -> String {
    format!(
        "{}-{}.{}.rpm",
        action.name,
        action.version_after.as_deref().unwrap_or("0"),
        action.arch
    )
}

fn mock_license(name: &str) -> &'static str {
    match name {
        "license-demo" => "LicenseRef-Demo",
        "libzypp" | "zypper" => "GPL-3.0-or-later",
        "vim" => "Vim",
        _ => "GPL-2.0-or-later",
    }
}

fn repo_scheme(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let end = trimmed.find(':')?;
    if end == 0 {
        return None;
    }
    let scheme = &trimmed[..end];
    if !scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

fn repo_url_is_cd(url: &str) -> bool {
    matches!(repo_scheme(url).as_deref(), Some("cd" | "dvd"))
}

/// Local schemes as defined by libzypp's `Url::schemeIsLocal`; URLs without a
/// scheme are treated as local paths.
fn repo_url_is_remote(url: &str) -> bool {
    match repo_scheme(url) {
        None => false,
        Some(scheme) => !matches!(
            scheme.as_str(),
            "cd" | "dvd" | "dir" | "hd" | "iso" | "file"
        ),
    }
}

fn repo_matches_spec(repo: &Repo, number: usize, spec: &str) -> bool {
    let spec = spec.trim();
    if spec.is_empty() {
        return false;
    }
    if spec == repo.alias || spec == repo.name {
        return true;
    }
    let number_spec = spec.strip_prefix('#').unwrap_or(spec);
    if number_spec
        .parse::<usize>()
        .is_ok_and(|value| value == number)
    {
        return true;
    }
    !repo.url.is_empty() && spec.trim_end_matches('/') == repo.url.trim_end_matches('/')
}

/// Split `--plus-content` values into exact repository specs and content
/// keywords, like zypper's `match_repo` check.
fn plus_content_selection(repos: &[Repo], specs: &[String]) -> (HashSet<String>, HashSet<String>) {
    let mut exact_aliases = HashSet::new();
    let mut keywords = HashSet::new();
    for spec in specs {
        let spec = spec.trim();
        if spec.is_empty() {
            continue;
        }
        let mut exact = false;
        for (index, repo) in repos.iter().enumerate() {
            if repo_matches_spec(repo, index + 1, spec) {
                exact_aliases.insert(repo.alias.clone());
                exact = true;
            }
        }
        if !exact {
            keywords.insert(spec.to_string());
        }
    }
    (exact_aliases, keywords)
}

fn local_repo_root(url: &str) -> Option<PathBuf> {
    let trimmed = url.trim();
    if let Some(path) = trimmed.strip_prefix("file://") {
        return Some(PathBuf::from(path));
    }
    if let Some(path) = trimmed.strip_prefix("dir:") {
        return Some(PathBuf::from(path));
    }
    repo_scheme(trimmed)
        .is_none()
        .then(|| PathBuf::from(trimmed))
}

#[derive(Deserialize)]
struct MockRepomdTags {
    #[serde(default)]
    content: Vec<String>,
}

#[derive(Deserialize)]
struct MockRepomd {
    #[serde(default)]
    tags: Option<MockRepomdTags>,
}

fn parse_repomd_keywords(content: &str) -> Option<Vec<String>> {
    let document: MockRepomd = quick_xml::de::from_str(content).ok()?;
    Some(document.tags.map(|tags| tags.content).unwrap_or_default())
}

/// Content keywords of a local `file://`/`dir:` repository, read from its
/// `repodata/repomd.xml` (the same `<tags><content>` libzypp reads) or a
/// legacy `content` file. `None` means the repository has no local metadata
/// the mock can probe.
fn read_local_repo_keywords(url: &str) -> Option<Vec<String>> {
    let root = local_repo_root(url)?;
    let repomd = root.join("repodata/repomd.xml");
    if let Ok(content) = fs::read_to_string(&repomd) {
        return parse_repomd_keywords(&content);
    }
    let legacy = root.join("content");
    let content = fs::read_to_string(legacy).ok()?;
    let mut keywords = Vec::new();
    for line in content.lines() {
        let mut words = line.split_whitespace();
        if words.next() != Some("REPOKEYWORDS") {
            continue;
        }
        for word in words {
            if !keywords.iter().any(|existing| existing == word) {
                keywords.push(word.to_string());
            }
        }
    }
    Some(keywords)
}

fn parse_service_bool(value: &str, default: bool) -> bool {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}

fn split_service_list(value: &str) -> Vec<String> {
    value
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

fn load_services_dir(dir: &Path) -> Vec<Service> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("service"))
        .collect();
    paths.sort();
    let mut services = Vec::new();
    for path in paths {
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let mut alias = String::new();
        let mut name = None;
        let mut url = String::new();
        let mut service_type = "RIS".to_string();
        let mut enabled = true;
        let mut autorefresh = false;
        let mut repos_to_enable = Vec::new();
        let mut repos_to_disable = Vec::new();
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(section) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                alias = section.trim().to_string();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim().to_ascii_lowercase().as_str() {
                "name" => name = Some(value.trim().to_string()),
                "url" | "baseurl" => url = value.trim().to_string(),
                "type" => service_type = value.trim().to_string(),
                "enabled" => enabled = parse_service_bool(value, true),
                "autorefresh" => autorefresh = parse_service_bool(value, false),
                "repostoenable" => repos_to_enable = split_service_list(value),
                "repostodisable" => repos_to_disable = split_service_list(value),
                _ => {}
            }
        }
        if alias.is_empty() || url.is_empty() {
            continue;
        }
        services.push(Service {
            alias: alias.clone(),
            name: name.unwrap_or(alias),
            url,
            enabled,
            autorefresh,
            service_type,
            priority: 99,
            repos_to_enable,
            repos_to_disable,
        });
    }
    services
}

fn from_match_repo(from_repos: &[String], repo: &str) -> bool {
    from_repos.is_empty() || from_repos.iter().any(|allowed| allowed == repo)
}

fn patch_action_for(
    kind: PlanActionKind,
    patch: &Patch,
    before: Option<String>,
    requested: bool,
) -> PlanAction {
    PlanAction {
        kind,
        name: patch.name.clone(),
        arch: patch.arch.clone(),
        repo: patch.repo.clone(),
        version_before: before,
        version_after: Some(patch.version.clone()),
        requested,
    }
}

fn view(package: &Package, installed: &BTreeMap<String, String>) -> Package {
    let mut package = package.clone();
    package.installed_version = installed.get(&package.name).cloned();
    package
}

fn has_update(package: &Package) -> bool {
    matches!(
        &package.installed_version,
        Some(version) if version != &package.version
    )
}

fn text_matches(haystack: &str, needle: &str, exact: bool, case_sensitive: bool) -> bool {
    let (haystack, needle) = if case_sensitive {
        (haystack.to_string(), needle.to_string())
    } else {
        (haystack.to_lowercase(), needle.to_lowercase())
    };
    if exact {
        haystack == needle
    } else if needle.contains('*') || needle.contains('?') {
        mock_wildcard_match(&needle, &haystack)
    } else {
        haystack.contains(&needle)
    }
}

fn mock_wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(star_index) = star {
            pi = star_index + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn package_file_matches(package: &Package, query: &str, options: &SearchOptions) -> bool {
    let synthetic = format!("/usr/bin/{}", package.name);
    let share = format!("/usr/share/{}", package.name);
    let known: &[&str] = match package.name.as_str() {
        "libzypp" => &["/usr/lib64/libzypp.so.17", "/usr/include/zypp/zypp.h"],
        "zypper" => &["/usr/bin/zypper", "/usr/share/man/man8/zypper.8.gz"],
        "vim" => &["/usr/bin/vim", "/usr/share/vim/vimrc"],
        _ => &[],
    };
    known
        .iter()
        .copied()
        .chain([synthetic.as_str(), share.as_str()])
        .any(|path| text_matches(path, query, options.match_exact, options.case_sensitive))
}

fn provides_package(package: &Package, spec: &str) -> bool {
    let base_spec = spec.split_whitespace().next().unwrap_or(spec);
    if package.name == spec || package.name == base_spec {
        return true;
    }
    let capabilities: &[&str] = match package.name.as_str() {
        "firefox" => &["web_browser", "firefox-esr"],
        "git" => &["git-core"],
        "kernel-default" => &["kernel"],
        "vim" => &["vi"],
        "zypper" => &["package_manager"],
        _ => &[],
    };
    if capabilities.contains(&spec) || capabilities.contains(&base_spec) {
        return true;
    }
    if let Some(inner) = base_spec
        .strip_prefix("command(")
        .and_then(|value| value.strip_suffix(')'))
    {
        return inner == package.name.as_str();
    }
    // Shared library capabilities look like `libfoo.so.1()(64bit)`.
    if let Some((provider, _)) = base_spec.split_once(".so") {
        return !provider.is_empty() && provider == package.name.as_str();
    }
    false
}

fn resolve_installed<'a>(installed: &'a BTreeMap<String, String>, spec: &str) -> Option<&'a str> {
    installed.get_key_value(spec).map(|(name, _)| name.as_str())
}

fn license_for(name: &str) -> Option<&'static str> {
    match name {
        "license-demo" => Some(
            "Demo License Agreement\n\n\
             This mock package demonstrates third-party license acceptance.\n\
             By installing it you agree to the terms of this demo license.",
        ),
        _ => None,
    }
}

fn action_for(
    kind: PlanActionKind,
    entry: &Package,
    before: Option<String>,
    requested: bool,
) -> PlanAction {
    PlanAction {
        kind,
        name: entry.name.clone(),
        arch: entry.arch.clone(),
        repo: entry.repo.clone(),
        version_before: before,
        version_after: match kind {
            PlanActionKind::Remove => None,
            _ => Some(entry.version.clone()),
        },
        requested,
    }
}

fn mock_locale_package_names(locale: &str) -> Vec<String> {
    if let Ok(mapping) = std::env::var("SAKU_MOCK_LOCALE_PACKAGE_MAP") {
        for entry in mapping.split(';') {
            let Some((key, value)) = entry.split_once('=') else {
                continue;
            };
            if key.trim() != locale {
                continue;
            }
            let mut names = Vec::new();
            for name in value
                .split('+')
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                if !names.iter().any(|existing| existing == name) {
                    names.push(name.to_string());
                }
            }
            return names;
        }
    }
    let mut names = Vec::new();
    if let Ok(configured) = std::env::var("SAKU_MOCK_LOCALE_PACKAGES") {
        for name in configured
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if !names.iter().any(|existing| existing == name) {
                names.push(name.to_string());
            }
        }
    }
    names
}

fn alias_from_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or_default();
    let alias = last.strip_suffix(".repo").unwrap_or(last);
    if alias.is_empty() {
        "repo".to_string()
    } else {
        alias.to_string()
    }
}

fn effective_releasever(config: &Config) -> String {
    if let Some(releasever) = &config.releasever {
        if !releasever.is_empty() {
            return releasever.clone();
        }
        return root_distribution_version(&config.root);
    }
    if let Ok(releasever) = std::env::var("ZYPP_REPO_RELEASEVER")
        && !releasever.is_empty()
    {
        return releasever;
    }
    root_distribution_version(&config.root)
}

fn root_distribution_version(root: &Path) -> String {
    let os_release = root.join("etc/os-release");
    if let Ok(content) = fs::read_to_string(os_release) {
        for line in content.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() != "VERSION_ID" {
                continue;
            }
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .or_else(|| {
                    value
                        .strip_prefix('\'')
                        .and_then(|value| value.strip_suffix('\''))
                })
                .unwrap_or(value);
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }
    let product = root.join("etc/products.d/baseproduct");
    if let Ok(content) = fs::read_to_string(product)
        && let Some(start) = content.find("<version>")
    {
        let rest = &content[start + "<version>".len()..];
        if let Some((version, _)) = rest.split_once("</version>") {
            return version.trim().to_string();
        }
    }
    String::new()
}

fn repo(alias: &str, name: &str, url: &str) -> Repo {
    Repo {
        alias: alias.to_string(),
        name: name.to_string(),
        url: url.to_string(),
        enabled: true,
        gpg_check: true,
        gpgkey: None,
        priority: 99,
        autorefresh: true,
        keeppackages: false,
        service: None,
        content_keywords: Vec::new(),
    }
}

fn pkg(
    name: &str,
    version: &str,
    arch: &str,
    repo: &str,
    summary: &str,
    kind: PackageKind,
) -> Package {
    Package {
        name: name.to_string(),
        version: version.to_string(),
        installed_version: None,
        arch: arch.to_string(),
        repo: repo.to_string(),
        summary: summary.to_string(),
        kind,
    }
}

fn patch(
    name: &str,
    version: &str,
    repo: &str,
    category: &str,
    severity: &str,
    summary: &str,
    reboot_required: bool,
) -> Patch {
    Patch {
        name: name.to_string(),
        version: version.to_string(),
        arch: "noarch".to_string(),
        repo: repo.to_string(),
        category: category.to_string(),
        severity: severity.to_string(),
        status: String::new(),
        needed: false,
        installed: false,
        reboot_required,
        references: Vec::new(),
        summary: summary.to_string(),
    }
}

fn seed() -> (
    Vec<Repo>,
    Vec<Package>,
    Vec<Patch>,
    BTreeMap<String, String>,
) {
    let repos = vec![
        repo(
            "repo-oss",
            "Main Repository (OSS)",
            "http://download.opensuse.org/tumbleweed/repo/oss/",
        ),
        repo(
            "repo-update",
            "Main Update Repository",
            "http://download.opensuse.org/update/tumbleweed/",
        ),
    ];

    let catalog = vec![
        pkg(
            "firefox",
            "133.0.1-1.1",
            "x86_64",
            "repo-update",
            "Mozilla Firefox Web Browser",
            PackageKind::Package,
        ),
        pkg(
            "git",
            "2.47.1-1.1",
            "x86_64",
            "repo-oss",
            "Distributed version control system",
            PackageKind::Package,
        ),
        pkg(
            "htop",
            "3.3.0-1.1",
            "x86_64",
            "repo-oss",
            "Interactive process viewer",
            PackageKind::Package,
        ),
        pkg(
            "kernel-default",
            "6.12.8-1.1",
            "x86_64",
            "repo-update",
            "The standard Linux kernel",
            PackageKind::Package,
        ),
        pkg(
            "libzypp",
            "17.38.17-1.1",
            "x86_64",
            "repo-oss",
            "Library for package management",
            PackageKind::Package,
        ),
        pkg(
            "libzypp-devel",
            "17.38.17-1.1",
            "x86_64",
            "repo-oss",
            "Development files for libzypp",
            PackageKind::Package,
        ),
        pkg(
            "license-demo",
            "1.0-1.1",
            "noarch",
            "repo-oss",
            "Demo package requiring a license agreement",
            PackageKind::Package,
        ),
        pkg(
            "sl",
            "5.05-1.11",
            "x86_64",
            "repo-oss",
            "Steam Locomotive in ASCII art",
            PackageKind::Package,
        ),
        pkg(
            "vim",
            "9.1.0-1.1",
            "x86_64",
            "repo-oss",
            "Vi IMproved",
            PackageKind::Package,
        ),
        pkg(
            "zypper",
            "1.14.102-1.1",
            "x86_64",
            "repo-oss",
            "Command line package manager",
            PackageKind::Package,
        ),
    ];

    let mut patches = vec![
        patch(
            "openSUSE-2026-1",
            "1-1",
            "repo-update",
            "security",
            "critical",
            "Security update for kernel-default",
            true,
        ),
        patch(
            "openSUSE-2026-2",
            "1-1",
            "repo-update",
            "recommended",
            "moderate",
            "Recommended update for vim",
            false,
        ),
        patch(
            "openSUSE-2025-99",
            "1-1",
            "repo-update",
            "optional",
            "low",
            "Optional update for git",
            false,
        ),
    ];
    patches[0].references.push(PatchReference {
        kind: "bugzilla".to_string(),
        id: "12345".to_string(),
        title: "Kernel security issue".to_string(),
        href: String::new(),
    });
    patches[1].references.push(PatchReference {
        kind: "bugzilla".to_string(),
        id: "67890".to_string(),
        title: "Vim regression".to_string(),
        href: String::new(),
    });

    let mut installed = BTreeMap::new();
    installed.insert("libzypp".to_string(), "17.38.17-1.1".to_string());
    installed.insert("zypper".to_string(), "1.14.102-1.1".to_string());
    installed.insert("kernel-default".to_string(), "6.12.6-1.1".to_string());
    installed.insert("vim".to_string(), "9.0.1-1.1".to_string());
    installed.insert("openSUSE-2025-99".to_string(), "1-1".to_string());

    (repos, catalog, patches, installed)
}
