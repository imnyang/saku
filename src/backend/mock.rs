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
            });
        }
        let state_file = std::env::var_os("SAKU_MOCK_STATE").map(PathBuf::from);
        let mut services = Vec::new();
        let mut locks = Vec::new();

        if let Some(path) = &state_file
            && path.is_file()
        {
            let data = fs::read_to_string(path)?;
            let persisted: PersistedState = serde_json::from_str(&data)?;
            installed = persisted.installed;
            services = persisted.services;
            locks = persisted.locks;
        }

        let cache_dir =
            if std::env::var_os("SAKU_CACHE_DIR").is_some() || config.root != Path::new("/") {
                config.cache_dir.clone()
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
            }),
            state_file,
            repo_filter: Mutex::new(None),
            root: config.root.clone(),
            cache_dir,
        })
    }

    fn repo_allowed(&self, alias: &str) -> bool {
        self.repo_filter
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|allowed| allowed.contains(alias))
    }

    fn allowed_repos(&self) -> Option<HashSet<String>> {
        self.repo_filter.lock().unwrap().clone()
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
}

impl Backend for MockBackend {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn repos(&self) -> Result<Vec<Repo>> {
        let state = self.state.lock().unwrap();
        Ok(state
            .repos
            .iter()
            .filter(|repo| self.repo_allowed(&repo.alias))
            .cloned()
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
            return Err(Error::Backend(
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

    fn refresh(
        &self,
        aliases: &[String],
        _force: bool,
        sink: &mut dyn EventSink,
    ) -> Result<RefreshReport> {
        let state = self.state.lock().unwrap();
        let allowed = self.allowed_repos();
        let is_allowed =
            |repo: &&Repo| allowed.as_ref().is_none_or(|set| set.contains(&repo.alias));
        let selected: Vec<&Repo> = if aliases.is_empty() {
            state.repos.iter().filter(is_allowed).collect()
        } else {
            aliases
                .iter()
                .map(|alias| {
                    state
                        .repos
                        .iter()
                        .find(|repo| &repo.alias == alias)
                        .filter(is_allowed)
                        .ok_or_else(|| Error::RepoNotFound(alias.clone()))
                })
                .collect::<Result<_>>()?
        };

        sink.emit(&Event::RefreshStarted {
            aliases: selected.iter().map(|repo| repo.alias.clone()).collect(),
        });
        let mut reports = Vec::with_capacity(selected.len());
        for repo in selected {
            let packages = state
                .catalog
                .iter()
                .filter(|package| package.repo == repo.alias)
                .count();
            let report = RepoRefresh {
                alias: repo.alias.clone(),
                packages,
                updated: false,
                error: None,
            };
            sink.emit(&Event::Refreshed(report.clone()));
            reports.push(report);
        }
        Ok(RefreshReport { repos: reports })
    }

    fn auto_refresh(&self, aliases: &[String], sink: &mut dyn EventSink) -> Result<RefreshReport> {
        self.refresh(aliases, false, sink)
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
        let allowed = self.allowed_repos();
        let mut results: Vec<Package> = state
            .catalog
            .iter()
            .filter(|package| {
                if !allowed
                    .as_ref()
                    .is_none_or(|set| set.contains(&package.repo))
                {
                    return false;
                }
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
            .map(|package| view(package, &state.installed))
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
            return Err(Error::PackageNotFound(specs[0].clone()));
        }
        let state = self.state.lock().unwrap();
        let allowed = self.allowed_repos();
        let mut results = Vec::new();
        for spec in specs {
            let mut matched: Vec<&Package> = state
                .catalog
                .iter()
                .filter(|package| {
                    allowed
                        .as_ref()
                        .is_none_or(|set| set.contains(&package.repo))
                        && if match_substrings {
                            package.name.to_lowercase().contains(&spec.to_lowercase())
                        } else {
                            package.name == *spec
                        }
                })
                .collect();
            if matched.is_empty() {
                return Err(Error::PackageNotFound(spec.clone()));
            }
            matched.sort_by(|a, b| a.name.cmp(&b.name));
            for package in matched {
                results.push(view(package, &state.installed));
            }
        }
        Ok(results)
    }

    fn what_provides(&self, capabilities: &[String], kind: PackageKind) -> Result<Vec<Package>> {
        if kind != PackageKind::Package {
            return Ok(Vec::new());
        }
        let state = self.state.lock().unwrap();
        let allowed = self.allowed_repos();
        let mut results = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for capability in capabilities {
            let capability = capability.trim();
            if capability.is_empty() {
                continue;
            }
            for package in state
                .catalog
                .iter()
                .filter(|package| {
                    allowed
                        .as_ref()
                        .is_none_or(|set| set.contains(&package.repo))
                        && provides_package(package, capability)
                })
                .map(|package| view(package, &state.installed))
            {
                if seen.insert((
                    package.name.clone(),
                    package.version.clone(),
                    package.arch.clone(),
                    package.repo.clone(),
                )) {
                    results.push(package);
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
        let allowed = self.allowed_repos();
        let mut packages: Vec<Package> = state
            .catalog
            .iter()
            .filter(|package| {
                allowed
                    .as_ref()
                    .is_none_or(|set| set.contains(&package.repo))
            })
            .map(|package| view(package, &state.installed))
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
        let allowed = self.allowed_repos();
        let mut patches: Vec<Patch> = state
            .patches
            .iter()
            .filter(|patch| allowed.as_ref().is_none_or(|set| set.contains(&patch.repo)))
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
        let allowed = self.allowed_repos();
        let active = |package: &Package| {
            allowed
                .as_ref()
                .is_none_or(|set| set.contains(&package.repo))
        };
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
                            active_repo(&allowed, &patch.repo)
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
                    request
                        .specs
                        .iter()
                        .map(|spec| {
                            state
                                .patches
                                .iter()
                                .find(|patch| {
                                    patch.name == *spec && active_repo(&allowed, &patch.repo)
                                })
                                .cloned()
                                .ok_or_else(|| Error::PackageNotFound(spec.clone()))
                        })
                        .collect::<Result<_>>()?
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
                    request
                        .specs
                        .iter()
                        .map(|spec| {
                            resolve_installed(&state.installed, spec)
                                .map(str::to_string)
                                .ok_or_else(|| Error::PackageNotFound(spec.clone()))
                        })
                        .collect::<Result<_>>()?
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
                let spec = request.specs.first().cloned().unwrap_or_default();
                return Err(Error::Backend(format!("source package not found: {spec}")));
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
            return Err(Error::Backend("mock commit failure".into()));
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
            return Err(Error::Backend(format!(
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
            .ok_or_else(|| Error::Backend(format!("service not found: {}", request.alias)))?;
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
            return Err(Error::Backend(format!("service not found: {alias}")));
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
        let allowed = self.allowed_repos();
        let state = self.state.lock().unwrap();
        let available = state.catalog.iter().any(|candidate| {
            candidate.name == package.name
                && allowed
                    .as_ref()
                    .is_none_or(|set| set.contains(&candidate.repo))
        });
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

fn active_repo(allowed: &Option<HashSet<String>>, repo: &str) -> bool {
    allowed.as_ref().is_none_or(|set| set.contains(repo))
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
    if let Ok(content) = fs::read_to_string(product) {
        if let Some(start) = content.find("<version>") {
            let rest = &content[start + "<version>".len()..];
            if let Some((version, _)) = rest.split_once("</version>") {
                return version.trim().to_string();
            }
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
