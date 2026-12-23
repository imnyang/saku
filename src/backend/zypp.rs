use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::backend::procfs;
use crate::backend::refresh::{self, RepoImporter, RepoLoad};
use crate::backend::{
    AddRepoRequest, AddServiceRequest, Backend, CleanReport, CleanRequest, CommitReport,
    ConflictResolver, DownloadMode, Event, EventSink, KeyTrust, ModifyRepoRequest,
    ModifyServiceRequest, Package, PackageFilter, PackageKind, PackageLicense, Patch,
    PlanActionGroup, PlanDownload, PlanRequest, ProcessInfo, RefreshReport, Repo, ResolverProblem,
    SearchOptions, Service, SigningKey, SourcePackage, TransactionPlan, read_requested_locales,
    write_requested_locales,
};
use crate::config::Config;
use crate::download::metadata::RepoSet;
use crate::download::package::{self, PackageSet};
use crate::error::{Error, Result};

/// Opaque handle owned by the C++ bridge.
#[repr(C)]
pub struct SakuCtx {
    _private: [u8; 0],
}

type ProgressCallback =
    Option<unsafe extern "C" fn(kind: i32, json: *const c_char, userdata: *mut c_void)>;

type ProblemCallback =
    Option<unsafe extern "C" fn(json: *const c_char, userdata: *mut c_void) -> c_int>;

type KeyCallback =
    Option<unsafe extern "C" fn(json: *const c_char, userdata: *mut c_void) -> c_int>;

#[repr(C)]
struct SakuOptions {
    releasever: *const c_char,
    plus_repos: *const *const c_char,
    plus_repo_count: usize,
    plus_content: *const *const c_char,
    plus_content_count: usize,
    gpg_auto_import_keys: c_int,
    no_gpg_checks: c_int,
    disable_repositories: c_int,
    no_cd: c_int,
    no_remote: c_int,
    disable_system_resolvables: c_int,
    ignore_unknown: c_int,
    repos_dir: *const c_char,
    services_dir: *const c_char,
    cache_dir: *const c_char,
    raw_cache_dir: *const c_char,
    solv_cache_dir: *const c_char,
    pkg_cache_dir: *const c_char,
}

// Keep this block in sync with bridge/include/saku_zypp.h.
unsafe extern "C" {
    fn saku_bridge_version() -> *const c_char;

    fn saku_open(
        root: *const c_char,
        options: *const SakuOptions,
        error_out: *mut *mut c_char,
    ) -> *mut SakuCtx;
    fn saku_close(ctx: *mut SakuCtx);

    fn saku_repos(ctx: *mut SakuCtx, error_out: *mut *mut c_char) -> *mut c_char;
    fn saku_set_repo_filter(
        ctx: *mut SakuCtx,
        aliases: *const *const c_char,
        alias_count: usize,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_skip_repos(
        ctx: *mut SakuCtx,
        aliases: *const *const c_char,
        alias_count: usize,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_add_repo(
        ctx: *mut SakuCtx,
        alias: *const c_char,
        name: *const c_char,
        url: *const c_char,
        gpgkey: *const c_char,
        enabled: c_int,
        gpg_check: c_int,
        priority: c_int,
        autorefresh: c_int,
        keeppackages: c_int,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_modify_repo(
        ctx: *mut SakuCtx,
        alias: *const c_char,
        name: *const c_char,
        enabled: c_int,
        gpg_check: c_int,
        priority: c_int,
        autorefresh: c_int,
        keeppackages: c_int,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_remove_repo(
        ctx: *mut SakuCtx,
        alias: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_rename_repo(
        ctx: *mut SakuCtx,
        old_alias: *const c_char,
        new_alias: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_refresh_sources(
        ctx: *mut SakuCtx,
        aliases: *const *const c_char,
        alias_count: usize,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_auto_refresh_sources(
        ctx: *mut SakuCtx,
        aliases: *const *const c_char,
        alias_count: usize,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_refresh_metadata(
        ctx: *mut SakuCtx,
        alias: *const c_char,
        staged: *const c_char,
        force: c_int,
        key_callback: KeyCallback,
        key_userdata: *mut c_void,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_load_repo(
        ctx: *mut SakuCtx,
        alias: *const c_char,
        key_callback: KeyCallback,
        key_userdata: *mut c_void,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_build_cache(
        root: *const c_char,
        alias: *const c_char,
        options: *const SakuOptions,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;

    fn saku_search(
        ctx: *mut SakuCtx,
        query: *const c_char,
        descriptions: c_int,
        match_exact: c_int,
        case_sensitive: c_int,
        file_list: c_int,
        installed_only: c_int,
        kind: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_info(
        ctx: *mut SakuCtx,
        specs: *const *const c_char,
        spec_count: usize,
        match_substrings: c_int,
        kind: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_what_provides(
        ctx: *mut SakuCtx,
        specs: *const *const c_char,
        spec_count: usize,
        kind: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_packages(
        ctx: *mut SakuCtx,
        installed_only: c_int,
        available_only: c_int,
        updates_only: c_int,
        all_updates: c_int,
        kind: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_patches(ctx: *mut SakuCtx, error_out: *mut *mut c_char) -> *mut c_char;

    fn saku_resolve(
        ctx: *mut SakuCtx,
        action: *const c_char,
        specs: *const *const c_char,
        spec_count: usize,
        from_repos: *const *const c_char,
        from_repo_count: usize,
        force: c_int,
        kind: *const c_char,
        no_recommends: c_int,
        clean_deps: c_int,
        force_resolution: c_int,
        plan_only: c_int,
        build_deps_only: c_int,
        no_build_deps: c_int,
        oldpackage: c_int,
        replace_files: c_int,
        allow_vendor_change: c_int,
        problem_callback: ProblemCallback,
        problem_userdata: *mut c_void,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_downloads(
        ctx: *mut SakuCtx,
        plan_id: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_commit(
        ctx: *mut SakuCtx,
        plan_id: *const c_char,
        dry_run: c_int,
        download_only: c_int,
        download_mode: *const c_char,
        key_callback: KeyCallback,
        key_userdata: *mut c_void,
        callback: ProgressCallback,
        userdata: *mut c_void,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_clean(
        ctx: *mut SakuCtx,
        aliases: *const *const c_char,
        alias_count: usize,
        packages: c_int,
        metadata: c_int,
        raw_metadata: c_int,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;

    fn saku_source_packages(ctx: *mut SakuCtx, error_out: *mut *mut c_char) -> *mut c_char;
    fn saku_source_download(
        ctx: *mut SakuCtx,
        source_name: *const c_char,
        source_version: *const c_char,
        source_type: *const c_char,
        destination: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_locks(ctx: *mut SakuCtx, error_out: *mut *mut c_char) -> *mut c_char;
    fn saku_system_architecture(error_out: *mut *mut c_char) -> *mut c_char;
    fn saku_target_os(root: *const c_char, error_out: *mut *mut c_char) -> *mut c_char;
    fn saku_add_lock(
        ctx: *mut SakuCtx,
        spec: *const c_char,
        kind: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_remove_lock(
        ctx: *mut SakuCtx,
        spec: *const c_char,
        kind: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;

    fn saku_licenses(ctx: *mut SakuCtx, error_out: *mut *mut c_char) -> *mut c_char;
    fn saku_available_locales(ctx: *mut SakuCtx, error_out: *mut *mut c_char) -> *mut c_char;
    fn saku_locale_packages(
        ctx: *mut SakuCtx,
        locales: *const *const c_char,
        locale_count: usize,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_locale_removal_packages(
        ctx: *mut SakuCtx,
        removed: *const *const c_char,
        removed_count: usize,
        remaining: *const *const c_char,
        remaining_count: usize,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_cleanlocks(
        ctx: *mut SakuCtx,
        only_duplicates: c_int,
        only_empty: c_int,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_services(ctx: *mut SakuCtx, error_out: *mut *mut c_char) -> *mut c_char;
    fn saku_add_service(
        ctx: *mut SakuCtx,
        alias: *const c_char,
        name: *const c_char,
        url: *const c_char,
        enabled: c_int,
        autorefresh: c_int,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_modify_service(
        ctx: *mut SakuCtx,
        alias: *const c_char,
        name: *const c_char,
        enabled: c_int,
        autorefresh: c_int,
        ar_to_enable: *const *const c_char,
        ar_to_enable_count: usize,
        ar_to_disable: *const *const c_char,
        ar_to_disable_count: usize,
        rr_to_enable: *const *const c_char,
        rr_to_enable_count: usize,
        rr_to_disable: *const *const c_char,
        rr_to_disable_count: usize,
        cl_to_enable: c_int,
        cl_to_disable: c_int,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_remove_service(
        ctx: *mut SakuCtx,
        alias: *const c_char,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn saku_refresh_services(
        ctx: *mut SakuCtx,
        force: c_int,
        restore_status: c_int,
        error_out: *mut *mut c_char,
    ) -> *mut c_char;

    fn saku_string_free(value: *mut c_char);
}

const BUILD_CACHE_REPOS_DIR: &str = "SAKU_BUILD_CACHE_REPOS_DIR";
const BUILD_CACHE_SERVICES_DIR: &str = "SAKU_BUILD_CACHE_SERVICES_DIR";
const BUILD_CACHE_CACHE_DIR: &str = "SAKU_BUILD_CACHE_CACHE_DIR";
const BUILD_CACHE_RAW_CACHE_DIR: &str = "SAKU_BUILD_CACHE_RAW_CACHE_DIR";
const BUILD_CACHE_SOLV_CACHE_DIR: &str = "SAKU_BUILD_CACHE_SOLV_CACHE_DIR";
const BUILD_CACHE_PKG_CACHE_DIR: &str = "SAKU_BUILD_CACHE_PKG_CACHE_DIR";

struct SakuOptionsOwned {
    releasever: Option<CString>,
    plus_repos: Vec<CString>,
    plus_content: Vec<CString>,
    gpg_auto_import_keys: bool,
    no_gpg_checks: bool,
    disable_repositories: bool,
    no_cd: bool,
    no_remote: bool,
    disable_system_resolvables: bool,
    ignore_unknown: bool,
    repos_dir: Option<CString>,
    services_dir: Option<CString>,
    cache_dir: Option<CString>,
    raw_cache_dir: Option<CString>,
    solv_cache_dir: Option<CString>,
    pkg_cache_dir: Option<CString>,
}

fn optional_path_cstring(path: Option<&Path>) -> Result<Option<CString>> {
    path.map(|path| cstring(&path.to_string_lossy()))
        .transpose()
}

fn path_from_env(name: &str) -> Result<Option<CString>> {
    match std::env::var_os(name) {
        Some(value) if !value.is_empty() => cstring(&value.to_string_lossy()).map(Some),
        _ => Ok(None),
    }
}

impl SakuOptionsOwned {
    fn from_config(config: &Config) -> Result<Self> {
        let plus_repos = config
            .plus_repos
            .iter()
            .map(|value| cstring(value))
            .collect::<Result<Vec<_>>>()?;
        let plus_content = config
            .plus_content
            .iter()
            .map(|value| cstring(value))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            releasever: config.releasever.as_deref().map(cstring).transpose()?,
            plus_repos,
            plus_content,
            gpg_auto_import_keys: config.gpg_auto_import_keys,
            no_gpg_checks: config.no_gpg_checks,
            disable_repositories: config.disable_repositories,
            no_cd: config.no_cd,
            no_remote: config.no_remote,
            disable_system_resolvables: config.disable_system_resolvables,
            ignore_unknown: config.ignore_unknown,
            repos_dir: optional_path_cstring(Some(&config.repos_dir))?,
            services_dir: optional_path_cstring(Some(&config.services_dir))?,
            cache_dir: if config.cache_dir_explicit {
                optional_path_cstring(Some(&config.cache_dir))?
            } else {
                None
            },
            raw_cache_dir: optional_path_cstring(config.raw_cache_dir.as_deref())?,
            solv_cache_dir: optional_path_cstring(config.solv_cache_dir.as_deref())?,
            pkg_cache_dir: optional_path_cstring(config.pkg_cache_dir.as_deref())?,
        })
    }

    fn from_build_cache_env() -> Result<Self> {
        Ok(Self {
            releasever: None,
            plus_repos: Vec::new(),
            plus_content: Vec::new(),
            gpg_auto_import_keys: false,
            no_gpg_checks: false,
            disable_repositories: false,
            no_cd: false,
            no_remote: false,
            disable_system_resolvables: false,
            ignore_unknown: false,
            repos_dir: path_from_env(BUILD_CACHE_REPOS_DIR)?,
            services_dir: path_from_env(BUILD_CACHE_SERVICES_DIR)?,
            cache_dir: path_from_env(BUILD_CACHE_CACHE_DIR)?,
            raw_cache_dir: path_from_env(BUILD_CACHE_RAW_CACHE_DIR)?,
            solv_cache_dir: path_from_env(BUILD_CACHE_SOLV_CACHE_DIR)?,
            pkg_cache_dir: path_from_env(BUILD_CACHE_PKG_CACHE_DIR)?,
        })
    }

    fn with_c<R>(&self, f: impl FnOnce(&SakuOptions) -> R) -> R {
        let plus_repo_ptrs: Vec<*const c_char> =
            self.plus_repos.iter().map(|value| value.as_ptr()).collect();
        let plus_content_ptrs: Vec<*const c_char> = self
            .plus_content
            .iter()
            .map(|value| value.as_ptr())
            .collect();
        let ptr =
            |value: &Option<CString>| value.as_ref().map_or(ptr::null(), |value| value.as_ptr());
        let options = SakuOptions {
            releasever: ptr(&self.releasever),
            plus_repos: plus_repo_ptrs.as_ptr(),
            plus_repo_count: plus_repo_ptrs.len(),
            plus_content: plus_content_ptrs.as_ptr(),
            plus_content_count: plus_content_ptrs.len(),
            gpg_auto_import_keys: self.gpg_auto_import_keys as c_int,
            no_gpg_checks: self.no_gpg_checks as c_int,
            disable_repositories: self.disable_repositories as c_int,
            no_cd: self.no_cd as c_int,
            no_remote: self.no_remote as c_int,
            disable_system_resolvables: self.disable_system_resolvables as c_int,
            ignore_unknown: self.ignore_unknown as c_int,
            repos_dir: ptr(&self.repos_dir),
            services_dir: ptr(&self.services_dir),
            cache_dir: ptr(&self.cache_dir),
            raw_cache_dir: ptr(&self.raw_cache_dir),
            solv_cache_dir: ptr(&self.solv_cache_dir),
            pkg_cache_dir: ptr(&self.pkg_cache_dir),
        };
        f(&options)
    }
}

/// Backend that talks to libzypp through the C++ bridge.
///
/// The FFI boundary is coarse-grained: one C call per high-level operation.
/// Requests use typed arguments and responses are JSON, so libzypp's C++ types
/// never leak into Rust.
pub struct ZyppBackend {
    ctx: *mut SakuCtx,
    root: PathBuf,
    cache_dir: PathBuf,
    auto_refresh_delay: Duration,
    releasever: Option<String>,
    config: Config,
}

// libzypp owns a single session per process and is not thread-safe;
// keep `Send` for single-owner moves without claiming `Sync`.
unsafe impl Send for ZyppBackend {}

impl ZyppBackend {
    pub fn open(config: &Config) -> Result<Self> {
        let root = cstring(&config.root.to_string_lossy())?;
        let options = SakuOptionsOwned::from_config(config)?;
        let mut error = ptr::null_mut();
        let ctx =
            options.with_c(|options| unsafe { saku_open(root.as_ptr(), options, &mut error) });

        if ctx.is_null() {
            return Err(unsafe { take_error(error) });
        }

        Ok(Self {
            ctx,
            root: config.root.clone(),
            cache_dir: config.cache_dir.clone(),
            auto_refresh_delay: config.auto_refresh_delay,
            releasever: config.releasever.clone(),
            config: config.clone(),
        })
    }

    fn call_no_arg<T: DeserializeOwned>(
        &self,
        call: unsafe extern "C" fn(*mut SakuCtx, *mut *mut c_char) -> *mut c_char,
    ) -> Result<T> {
        let mut error = ptr::null_mut();
        let output = unsafe { call(self.ctx, &mut error) };
        let text = take_output(output, error)?;
        serde_json::from_str(&text).map_err(Into::into)
    }

    fn search_text(
        &self,
        query: &str,
        kind: PackageKind,
        options: &SearchOptions,
    ) -> Result<String> {
        let query = cstring(query)?;
        let kind = cstring(kind.as_str())?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_search(
                self.ctx,
                query.as_ptr(),
                options.descriptions as c_int,
                options.match_exact as c_int,
                options.case_sensitive as c_int,
                options.file_list as c_int,
                options.installed_only as c_int,
                kind.as_ptr(),
                &mut error,
            )
        };
        take_output(output, error)
    }

    fn info_text(
        &self,
        specs: &[String],
        kind: PackageKind,
        match_substrings: bool,
    ) -> Result<String> {
        let (owned, pointers) = cstring_vec(specs)?;
        let kind = cstring(kind.as_str())?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_info(
                self.ctx,
                pointers.as_ptr(),
                pointers.len(),
                match_substrings as c_int,
                kind.as_ptr(),
                &mut error,
            )
        };
        drop(owned);
        take_output(output, error)
    }

    fn what_provides_text(&self, capabilities: &[String], kind: PackageKind) -> Result<String> {
        let (owned, pointers) = cstring_vec(capabilities)?;
        let kind = cstring(kind.as_str())?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_what_provides(
                self.ctx,
                pointers.as_ptr(),
                pointers.len(),
                kind.as_ptr(),
                &mut error,
            )
        };
        drop(owned);
        take_output(output, error)
    }

    fn packages_text(&self, filter: &PackageFilter) -> Result<String> {
        let kind = cstring(filter.kind.as_str())?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_packages(
                self.ctx,
                filter.installed_only as c_int,
                filter.available_only as c_int,
                filter.updates_only as c_int,
                filter.all_updates as c_int,
                kind.as_ptr(),
                &mut error,
            )
        };
        take_output(output, error)
    }

    fn patches_text(&self) -> Result<String> {
        let mut error = ptr::null_mut();
        let output = unsafe { saku_patches(self.ctx, &mut error) };
        take_output(output, error)
    }
}

impl Backend for ZyppBackend {
    fn name(&self) -> &'static str {
        "zypp"
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn ignore_unknown(&self) -> bool {
        self.config.ignore_unknown
    }

    fn repos(&self) -> Result<Vec<Repo>> {
        #[derive(serde::Deserialize)]
        struct Repos {
            repos: Vec<Repo>,
        }
        let response: Repos = self.call_no_arg(saku_repos)?;
        Ok(response.repos)
    }

    fn set_repo_filter(&self, aliases: &[String]) -> Result<()> {
        let (owned, pointers) = cstring_vec(aliases)?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_set_repo_filter(self.ctx, pointers.as_ptr(), pointers.len(), &mut error)
        };
        drop(owned);
        let _: serde_json::Value = parse_output(output, error)?;
        Ok(())
    }

    fn add_repo(&self, request: &AddRepoRequest) -> Result<Repo> {
        #[derive(serde::Deserialize)]
        struct Added {
            repo: Repo,
        }

        let alias = request
            .alias
            .clone()
            .unwrap_or_else(|| derive_alias(&request.url));
        let alias = cstring(&alias)?;
        let name = cstring(request.name.as_deref().unwrap_or(""))?;
        let url = cstring(&request.url)?;
        let gpgkey = cstring(request.gpgkey.as_deref().unwrap_or(""))?;
        let mut error = ptr::null_mut();

        let output = unsafe {
            saku_add_repo(
                self.ctx,
                alias.as_ptr(),
                name.as_ptr(),
                url.as_ptr(),
                gpgkey.as_ptr(),
                request.enabled as c_int,
                request.gpg_check as c_int,
                request.priority.unwrap_or(0),
                request.autorefresh as c_int,
                request.keeppackages as c_int,
                &mut error,
            )
        };
        let response: Added = parse_output(output, error)?;
        Ok(response.repo)
    }

    fn modify_repo(&self, request: &ModifyRepoRequest) -> Result<Repo> {
        #[derive(serde::Deserialize)]
        struct Modified {
            repo: Repo,
        }

        let alias = cstring(&request.alias)?;
        let name = request.name.as_deref().map(cstring).transpose()?;
        let optional_flag = |value: Option<bool>| match value {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        };
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_modify_repo(
                self.ctx,
                alias.as_ptr(),
                name.as_ref().map_or(ptr::null(), |value| value.as_ptr()),
                optional_flag(request.enabled),
                optional_flag(request.gpg_check),
                request.priority.unwrap_or(-1),
                optional_flag(request.autorefresh),
                optional_flag(request.keeppackages),
                &mut error,
            )
        };
        let response: Modified = parse_output(output, error)?;
        Ok(response.repo)
    }

    fn remove_repo(&self, alias: &str) -> Result<()> {
        let alias = cstring(alias)?;
        let mut error = ptr::null_mut();
        let output = unsafe { saku_remove_repo(self.ctx, alias.as_ptr(), &mut error) };
        let _: serde_json::Value = parse_output(output, error)?;
        Ok(())
    }

    fn rename_repo(&self, old_alias: &str, new_alias: &str) -> Result<Repo> {
        #[derive(serde::Deserialize)]
        struct Envelope {
            repo: Repo,
        }
        let old_alias = cstring(old_alias)?;
        let new_alias = cstring(new_alias)?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_rename_repo(self.ctx, old_alias.as_ptr(), new_alias.as_ptr(), &mut error)
        };
        let envelope: Envelope = parse_output(output, error)?;
        Ok(envelope.repo)
    }

    fn refresh(
        &self,
        aliases: &[String],
        force: bool,
        sink: &mut dyn EventSink,
    ) -> Result<RefreshReport> {
        let (owned, pointers) = cstring_vec(aliases)?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_refresh_sources(self.ctx, pointers.as_ptr(), pointers.len(), &mut error)
        };
        drop(owned);
        let sources: RepoSet = parse_output(output, error)?;
        let importer = ZyppImporter {
            backend: self,
            force,
        };
        refresh::run(&importer, sources, force, &self.cache_dir, sink)
    }

    fn auto_refresh(&self, aliases: &[String], sink: &mut dyn EventSink) -> Result<RefreshReport> {
        if self.config.disable_repositories {
            return Ok(RefreshReport { repos: Vec::new() });
        }
        let (owned, pointers) = cstring_vec(aliases)?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_auto_refresh_sources(self.ctx, pointers.as_ptr(), pointers.len(), &mut error)
        };
        drop(owned);
        let mut sources: RepoSet = parse_output(output, error)?;
        let now = std::time::SystemTime::now();
        sources.repos.retain(|repo| {
            refresh::is_refresh_due(&repo.metadata_dir, now, self.auto_refresh_delay)
        });
        if sources.repos.is_empty() {
            return Ok(RefreshReport { repos: Vec::new() });
        }
        let importer = ZyppImporter {
            backend: self,
            force: false,
        };
        let report = refresh::run(&importer, sources, false, &self.cache_dir, sink)?;
        let failed: Vec<String> = report
            .repos
            .iter()
            .filter(|repo| repo.error.is_some())
            .map(|repo| repo.alias.clone())
            .collect();
        if !failed.is_empty() {
            let (owned, pointers) = cstring_vec(&failed)?;
            let mut error = ptr::null_mut();
            let output =
                unsafe { saku_skip_repos(self.ctx, pointers.as_ptr(), pointers.len(), &mut error) };
            drop(owned);
            let _: serde_json::Value = parse_output(output, error)?;
        }
        Ok(report)
    }

    fn search(
        &self,
        query: &str,
        kind: PackageKind,
        options: &SearchOptions,
    ) -> Result<Vec<Package>> {
        #[derive(serde::Deserialize)]
        struct Packages {
            packages: Vec<Package>,
        }

        let text = self.search_text(query, kind, options)?;
        let response: Packages = serde_json::from_str(&text)?;
        Ok(response.packages)
    }

    fn search_json(
        &self,
        query: &str,
        kind: PackageKind,
        options: &SearchOptions,
    ) -> Result<Option<String>> {
        Ok(Some(self.search_text(query, kind, options)?))
    }

    fn info(
        &self,
        specs: &[String],
        kind: PackageKind,
        match_substrings: bool,
    ) -> Result<Vec<Package>> {
        #[derive(serde::Deserialize)]
        struct Packages {
            packages: Vec<Package>,
        }

        let text = self.info_text(specs, kind, match_substrings)?;
        let response: Packages = serde_json::from_str(&text)?;
        Ok(response.packages)
    }

    fn info_json(
        &self,
        specs: &[String],
        kind: PackageKind,
        match_substrings: bool,
    ) -> Result<Option<String>> {
        Ok(Some(self.info_text(specs, kind, match_substrings)?))
    }

    fn what_provides(&self, capabilities: &[String], kind: PackageKind) -> Result<Vec<Package>> {
        #[derive(serde::Deserialize)]
        struct Packages {
            packages: Vec<Package>,
        }

        let text = self.what_provides_text(capabilities, kind)?;
        let response: Packages = serde_json::from_str(&text)?;
        Ok(response.packages)
    }

    fn what_provides_json(
        &self,
        capabilities: &[String],
        kind: PackageKind,
    ) -> Result<Option<String>> {
        Ok(Some(self.what_provides_text(capabilities, kind)?))
    }

    fn packages(&self, filter: &PackageFilter) -> Result<Vec<Package>> {
        #[derive(serde::Deserialize)]
        struct Packages {
            packages: Vec<Package>,
        }

        let text = self.packages_text(filter)?;
        let response: Packages = serde_json::from_str(&text)?;
        Ok(response.packages)
    }

    fn packages_json(&self, filter: &PackageFilter) -> Result<Option<String>> {
        Ok(Some(self.packages_text(filter)?))
    }

    fn patches(&self) -> Result<Vec<Patch>> {
        #[derive(serde::Deserialize)]
        struct Patches {
            patches: Vec<Patch>,
        }

        let text = self.patches_text()?;
        let response: Patches = serde_json::from_str(&text)?;
        Ok(response.patches)
    }

    fn patches_json(&self) -> Result<Option<String>> {
        Ok(Some(self.patches_text()?))
    }

    fn resolve(
        &self,
        request: &PlanRequest,
        conflicts: &mut dyn ConflictResolver,
    ) -> Result<TransactionPlan> {
        let action = match request.action {
            PlanActionGroup::Install => "install",
            PlanActionGroup::Remove => "remove",
            PlanActionGroup::Update => "update",
            PlanActionGroup::Dup => "dup",
            PlanActionGroup::Patch => "patch",
            PlanActionGroup::Verify => "verify",
            PlanActionGroup::InstallNewRecommends => "inr",
            PlanActionGroup::PurgeKernels => "purge-kernels",
            PlanActionGroup::SourceInstall => "source-install",
            PlanActionGroup::RemovePtf => "removeptf",
        };
        let action = cstring(action)?;
        let kind = cstring(request.kind.as_str())?;
        let (owned, pointers) = cstring_vec(&request.specs)?;
        let (from_owned, from_pointers) = cstring_vec(&request.from_repos)?;
        let force_resolution = request
            .force_resolution
            .map(|value| value as c_int)
            .unwrap_or(-1);
        let mut error = ptr::null_mut();
        let mut forwarder = ConflictForwarder { conflicts };

        let output = unsafe {
            saku_resolve(
                self.ctx,
                action.as_ptr(),
                pointers.as_ptr(),
                pointers.len(),
                from_pointers.as_ptr(),
                from_pointers.len(),
                request.force as c_int,
                kind.as_ptr(),
                request.no_recommends as c_int,
                request.clean_deps as c_int,
                force_resolution,
                request.plan_only as c_int,
                request.build_deps_only as c_int,
                request.no_build_deps as c_int,
                request.oldpackage as c_int,
                request.replace_files as c_int,
                request.allow_vendor_change as c_int,
                Some(conflict_callback),
                &mut forwarder as *mut _ as *mut c_void,
                &mut error,
            )
        };
        drop(owned);
        drop(from_owned);
        parse_output(output, error)
    }

    fn commit(
        &self,
        plan_id: &str,
        download_only: bool,
        download_mode: DownloadMode,
        sink: &mut dyn EventSink,
    ) -> Result<CommitReport> {
        let plan_id = cstring(plan_id)?;
        if download_mode != DownloadMode::AsNeeded {
            let mut error = ptr::null_mut();
            let output = unsafe { saku_downloads(self.ctx, plan_id.as_ptr(), &mut error) };
            // Best effort: libzypp downloads whatever is still missing.
            if let Ok(packages) = parse_output::<PackageSet>(output, error) {
                let _ = package::prefetch(packages, sink);
            }
        }
        let download_mode = cstring(download_mode.as_str())?;
        let mut error = ptr::null_mut();
        let forwarder = SinkForwarder::new(sink);
        let output = unsafe {
            saku_commit(
                self.ctx,
                plan_id.as_ptr(),
                0,
                download_only as c_int,
                download_mode.as_ptr(),
                Some(key_callback),
                &forwarder as *const _ as *mut c_void,
                Some(progress_callback),
                &forwarder as *const _ as *mut c_void,
                &mut error,
            )
        };
        parse_output(output, error)
    }

    fn clean(&self, request: &CleanRequest) -> Result<CleanReport> {
        let (owned, pointers) = cstring_vec(&request.aliases)?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_clean(
                self.ctx,
                pointers.as_ptr(),
                pointers.len(),
                request.packages as c_int,
                request.metadata as c_int,
                request.raw_metadata as c_int,
                &mut error,
            )
        };
        drop(owned);
        parse_output(output, error)
    }

    fn locks(&self) -> Result<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct Locks {
            locks: Vec<String>,
        }
        let response: Locks = self.call_no_arg(saku_locks)?;
        Ok(response.locks)
    }

    fn add_lock(&self, spec: &str, kind: PackageKind) -> Result<()> {
        let spec = cstring(spec)?;
        let kind = cstring(kind.as_str())?;
        let mut error = ptr::null_mut();
        let output = unsafe { saku_add_lock(self.ctx, spec.as_ptr(), kind.as_ptr(), &mut error) };
        let _: serde_json::Value = parse_output(output, error)?;
        Ok(())
    }

    fn remove_lock(&self, spec: &str, kind: PackageKind) -> Result<()> {
        let spec = cstring(spec)?;
        let kind = cstring(kind.as_str())?;
        let mut error = ptr::null_mut();
        let output =
            unsafe { saku_remove_lock(self.ctx, spec.as_ptr(), kind.as_ptr(), &mut error) };
        let _: serde_json::Value = parse_output(output, error)?;
        Ok(())
    }

    fn processes(&self) -> Result<Vec<ProcessInfo>> {
        procfs::scan_processes(&self.root)
    }

    fn needs_rebooting(&self) -> Result<bool> {
        Ok(self.root.join("run/reboot-needed").exists())
    }

    fn system_architecture(&self) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Architecture {
            architecture: String,
        }
        let mut error = ptr::null_mut();
        let output = unsafe { saku_system_architecture(&mut error) };
        let text = take_output(output, error)?;
        let parsed: Architecture = serde_json::from_str(&text)?;
        Ok(parsed.architecture)
    }

    fn target_os(&self) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct TargetOs {
            target_os: String,
        }
        let root = cstring(&self.root.to_string_lossy())?;
        let mut error = ptr::null_mut();
        let output = unsafe { saku_target_os(root.as_ptr(), &mut error) };
        let text = take_output(output, error)?;
        let parsed: TargetOs = serde_json::from_str(&text)?;
        Ok(parsed.target_os)
    }

    fn licenses(&self) -> Result<Vec<PackageLicense>> {
        #[derive(serde::Deserialize)]
        struct Licenses {
            packages: Vec<PackageLicense>,
        }
        let response: Licenses = self.call_no_arg(saku_licenses)?;
        Ok(response.packages)
    }

    fn requested_locales(&self) -> Result<Vec<String>> {
        read_requested_locales(&self.root)
    }

    fn set_requested_locales(&self, locales: &[String]) -> Result<()> {
        write_requested_locales(&self.root, locales)
    }

    fn available_locales(&self) -> Result<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct Locales {
            locales: Vec<String>,
        }
        let response: Locales = self.call_no_arg(saku_available_locales)?;
        Ok(response.locales)
    }

    fn locale_packages(&self, locales: &[String]) -> Result<HashMap<String, Vec<Package>>> {
        #[derive(serde::Deserialize)]
        struct LocalePackages {
            packages: Vec<Package>,
        }
        #[derive(serde::Deserialize)]
        struct Locales {
            locales: HashMap<String, LocalePackages>,
        }
        let (owned, pointers) = cstring_vec(locales)?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_locale_packages(self.ctx, pointers.as_ptr(), pointers.len(), &mut error)
        };
        drop(owned);
        let response: Locales = parse_output(output, error)?;
        Ok(response
            .locales
            .into_iter()
            .map(|(locale, packages)| (locale, packages.packages))
            .collect())
    }

    fn locale_removal_packages(
        &self,
        removed: &[String],
        remaining: &[String],
    ) -> Result<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct Packages {
            packages: Vec<String>,
        }
        let (removed_owned, removed_ptrs) = cstring_vec(removed)?;
        let (remaining_owned, remaining_ptrs) = cstring_vec(remaining)?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_locale_removal_packages(
                self.ctx,
                removed_ptrs.as_ptr(),
                removed_ptrs.len(),
                remaining_ptrs.as_ptr(),
                remaining_ptrs.len(),
                &mut error,
            )
        };
        drop(removed_owned);
        drop(remaining_owned);
        let response: Packages = parse_output(output, error)?;
        Ok(response.packages)
    }

    fn clean_locks(&self, only_duplicates: bool, only_empty: bool) -> Result<usize> {
        #[derive(serde::Deserialize)]
        struct Cleaned {
            removed: usize,
        }
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_cleanlocks(
                self.ctx,
                only_duplicates as c_int,
                only_empty as c_int,
                &mut error,
            )
        };
        let response: Cleaned = parse_output(output, error)?;
        Ok(response.removed)
    }

    fn services(&self) -> Result<Vec<Service>> {
        #[derive(serde::Deserialize)]
        struct Services {
            services: Vec<Service>,
        }
        let response: Services = self.call_no_arg(saku_services)?;
        Ok(response.services)
    }

    fn add_service(&self, request: &AddServiceRequest) -> Result<Service> {
        #[derive(serde::Deserialize)]
        struct Added {
            service: Service,
        }
        let alias = cstring(&request.alias)?;
        let name = cstring(request.name.as_deref().unwrap_or(""))?;
        let url = cstring(&request.url)?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_add_service(
                self.ctx,
                alias.as_ptr(),
                name.as_ptr(),
                url.as_ptr(),
                request.enabled as c_int,
                request.autorefresh as c_int,
                &mut error,
            )
        };
        let response: Added = parse_output(output, error)?;
        Ok(response.service)
    }

    fn modify_service(&self, request: &ModifyServiceRequest) -> Result<Service> {
        #[derive(serde::Deserialize)]
        struct Modified {
            service: Service,
        }
        let alias = cstring(&request.alias)?;
        let name = request.name.as_deref().map(cstring).transpose()?;
        let optional_flag = |value: Option<bool>| match value {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        };
        let (ar_enable_owned, ar_enable_ptr) = cstring_vec(&request.ar_to_enable)?;
        let (ar_disable_owned, ar_disable_ptr) = cstring_vec(&request.ar_to_disable)?;
        let (rr_enable_owned, rr_enable_ptr) = cstring_vec(&request.rr_to_enable)?;
        let (rr_disable_owned, rr_disable_ptr) = cstring_vec(&request.rr_to_disable)?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_modify_service(
                self.ctx,
                alias.as_ptr(),
                name.as_ref().map_or(ptr::null(), |value| value.as_ptr()),
                optional_flag(request.enabled),
                optional_flag(request.autorefresh),
                ar_enable_ptr.as_ptr(),
                ar_enable_ptr.len(),
                ar_disable_ptr.as_ptr(),
                ar_disable_ptr.len(),
                rr_enable_ptr.as_ptr(),
                rr_enable_ptr.len(),
                rr_disable_ptr.as_ptr(),
                rr_disable_ptr.len(),
                request.cl_to_enable as c_int,
                request.cl_to_disable as c_int,
                &mut error,
            )
        };
        drop(ar_enable_owned);
        drop(ar_disable_owned);
        drop(rr_enable_owned);
        drop(rr_disable_owned);
        let response: Modified = parse_output(output, error)?;
        Ok(response.service)
    }

    fn remove_service(&self, alias: &str) -> Result<()> {
        let alias = cstring(alias)?;
        let mut error = ptr::null_mut();
        let output = unsafe { saku_remove_service(self.ctx, alias.as_ptr(), &mut error) };
        let _: serde_json::Value = parse_output(output, error)?;
        Ok(())
    }

    fn refresh_services(&self, force: bool, restore_status: bool) -> Result<()> {
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_refresh_services(
                self.ctx,
                force as c_int,
                restore_status as c_int,
                &mut error,
            )
        };
        let _: serde_json::Value = parse_output(output, error)?;
        Ok(())
    }

    fn plan_downloads(&self, plan_id: &str) -> Result<Vec<PlanDownload>> {
        #[derive(serde::Deserialize)]
        struct Downloads {
            files: Vec<PlanDownload>,
        }
        let plan_id = cstring(plan_id)?;
        let mut error = ptr::null_mut();
        let output = unsafe { saku_downloads(self.ctx, plan_id.as_ptr(), &mut error) };
        let response: Downloads = parse_output(output, error)?;
        Ok(response.files)
    }

    fn package_cache_dir(&self) -> std::path::PathBuf {
        self.config.package_cache_dir()
    }

    fn source_packages(&self) -> Result<Vec<SourcePackage>> {
        #[derive(serde::Deserialize)]
        struct Packages {
            packages: Vec<SourcePackage>,
        }
        let response: Packages = self.call_no_arg(saku_source_packages)?;
        Ok(response.packages)
    }

    fn download_source_package(&self, package: &SourcePackage, destination: &Path) -> Result<()> {
        let name = cstring(&package.name)?;
        let version = cstring(&package.version)?;
        let arch = cstring(&package.arch)?;
        let destination = cstring(&destination.to_string_lossy())?;
        let mut error = ptr::null_mut();
        let output = unsafe {
            saku_source_download(
                self.ctx,
                name.as_ptr(),
                version.as_ptr(),
                arch.as_ptr(),
                destination.as_ptr(),
                &mut error,
            )
        };
        let _: serde_json::Value = parse_output(output, error)?;
        Ok(())
    }
}

/// Name of the hidden helper command, see [`build_cache`].
pub const BUILD_CACHE_COMMAND: &str = "__build-cache";

/// Helper process of a refresh: builds the solv cache of one repository.
pub fn build_cache(root: &str, alias: &str) -> Result<()> {
    let (root, alias) = (cstring(root)?, cstring(alias)?);
    let options = SakuOptionsOwned::from_build_cache_env()?;
    let mut error = ptr::null_mut();
    let output = options.with_c(|options| unsafe {
        saku_build_cache(root.as_ptr(), alias.as_ptr(), options, &mut error)
    });
    let _: serde_json::Value = parse_output(output, error)?;
    Ok(())
}

struct ZyppImporter<'a> {
    backend: &'a ZyppBackend,
    force: bool,
}

impl RepoImporter for ZyppImporter<'_> {
    fn import(&self, alias: &str, staged: Option<&Path>, sink: &mut dyn EventSink) -> Result<()> {
        let alias = cstring(alias)?;
        let staged = staged
            .map(|dir| cstring(&dir.to_string_lossy()))
            .transpose()?;
        let mut error = ptr::null_mut();
        let forwarder = SinkForwarder::new(sink);
        let output = unsafe {
            saku_refresh_metadata(
                self.backend.ctx,
                alias.as_ptr(),
                staged.as_ref().map_or(ptr::null(), |dir| dir.as_ptr()),
                self.force as c_int,
                Some(key_callback),
                &forwarder as *const _ as *mut c_void,
                &mut error,
            )
        };
        let _: serde_json::Value = parse_output(output, error)?;
        Ok(())
    }

    fn load(&self, alias: &str, sink: &mut dyn EventSink) -> Result<RepoLoad> {
        #[derive(serde::Deserialize)]
        struct Loaded {
            packages: usize,
            #[serde(default)]
            updated_packages: usize,
        }
        let alias = cstring(alias)?;
        let mut error = ptr::null_mut();
        let forwarder = SinkForwarder::new(sink);
        let output = unsafe {
            saku_load_repo(
                self.backend.ctx,
                alias.as_ptr(),
                Some(key_callback),
                &forwarder as *const _ as *mut c_void,
                &mut error,
            )
        };
        let loaded: Loaded = parse_output(output, error)?;
        Ok(RepoLoad {
            packages: loaded.packages,
            updated_packages: loaded.updated_packages,
        })
    }

    fn cache_builder(&self, alias: &str) -> Option<Command> {
        // Temporary --plus-repo repositories are not stored in RepoManager;
        // load() builds their cache in this process with their RepoInfo.
        if alias.starts_with("~plus-repo-") {
            return None;
        }
        let mut command = Command::new(std::env::current_exe().ok()?);
        command
            .arg(BUILD_CACHE_COMMAND)
            .arg(&self.backend.root)
            .arg(alias);
        if let Some(releasever) = &self.backend.releasever {
            command.env("ZYPP_REPO_RELEASEVER", releasever);
        }
        let config = &self.backend.config;
        command.env(BUILD_CACHE_REPOS_DIR, &config.repos_dir);
        command.env(BUILD_CACHE_SERVICES_DIR, &config.services_dir);
        if config.cache_dir_explicit {
            command.env(BUILD_CACHE_CACHE_DIR, &config.cache_dir);
        }
        if let Some(path) = &config.raw_cache_dir {
            command.env(BUILD_CACHE_RAW_CACHE_DIR, path);
        }
        if let Some(path) = &config.solv_cache_dir {
            command.env(BUILD_CACHE_SOLV_CACHE_DIR, path);
        }
        if let Some(path) = &config.pkg_cache_dir {
            command.env(BUILD_CACHE_PKG_CACHE_DIR, path);
        }
        Some(command)
    }
}

impl Drop for ZyppBackend {
    fn drop(&mut self) {
        unsafe { saku_close(self.ctx) };
    }
}

fn cstring(value: &str) -> Result<CString> {
    CString::new(value)
        .map_err(|_| Error::Backend("argument contains an interior NUL byte".to_string()))
}

struct SinkForwarder<'a> {
    sink: *mut (dyn EventSink + 'a),
    lock: std::sync::Mutex<()>,
}

impl<'a> SinkForwarder<'a> {
    fn new(sink: &'a mut dyn EventSink) -> Self {
        Self {
            sink: sink as *mut (dyn EventSink + 'a),
            lock: std::sync::Mutex::new(()),
        }
    }
}

struct ConflictForwarder<'a> {
    conflicts: &'a mut dyn ConflictResolver,
}

/// Trampoline from the C++ resolver into Rust's interactive conflict handler.
unsafe extern "C" fn conflict_callback(json: *const c_char, userdata: *mut c_void) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if json.is_null() || userdata.is_null() {
            return -1;
        }

        let forwarder = unsafe { &mut *(userdata as *mut ConflictForwarder<'static>) };
        let text = unsafe { CStr::from_ptr(json) }.to_string_lossy();
        let Ok(problem) = serde_json::from_str::<ResolverProblem>(&text) else {
            return -1;
        };

        match forwarder.conflicts.choose(&problem) {
            Ok(Some(index)) if index < problem.solutions.len() => index as c_int,
            _ => -1,
        }
    }))
    .unwrap_or(-1)
}

/// Trampoline from the C++ bridge for signing-key decisions.
unsafe extern "C" fn key_callback(json: *const c_char, userdata: *mut c_void) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if json.is_null() || userdata.is_null() {
            return 0;
        }

        let text = unsafe { CStr::from_ptr(json) }.to_string_lossy();
        let Ok(key) = serde_json::from_str::<SigningKey>(&text) else {
            return 0;
        };

        let forwarder = unsafe { &*(userdata as *const SinkForwarder<'_>) };
        let _guard = forwarder
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let sink = unsafe { &mut *forwarder.sink };
        match sink.ask_key_trust(&key) {
            KeyTrust::Reject => 0,
            KeyTrust::Temporarily => 1,
            KeyTrust::Always => 2,
        }
    }))
    .unwrap_or(0)
}

/// Trampoline from the C++ bridge into the Rust `EventSink`.
///
/// The bridge invokes this synchronously for the duration of the libzypp
/// operation, so the sink behind `userdata` is valid for the whole callback.
/// Progress and key callbacks may arrive from different threads; the shared
/// lock keeps access to the sink exclusive.
unsafe extern "C" fn progress_callback(kind: c_int, json: *const c_char, userdata: *mut c_void) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if json.is_null() || userdata.is_null() {
            return;
        }

        let text = unsafe { CStr::from_ptr(json) }.to_string_lossy();
        let Ok(value) = serde_json::from_str::<ProgressPayload<'_>>(&text) else {
            return;
        };

        let forwarder = unsafe { &*(userdata as *const SinkForwarder<'_>) };
        let _guard = forwarder
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let sink = unsafe { &mut *forwarder.sink };

        match kind {
            2 => {
                let percent = value.percent.unwrap_or(0).min(100) as u8;
                let received = value.received.unwrap_or(0);
                let total = value.total.unwrap_or(0);
                if total > 0 || received > 0 {
                    sink.emit(&Event::DownloadProgress {
                        percent,
                        received,
                        total,
                    });
                }
            }
            5 => {
                if let Some(file) = &value.file {
                    sink.emit(&Event::DownloadFileStarted {
                        name: file.to_string(),
                    });
                }
            }
            6 => {
                if let Some(file) = &value.file {
                    sink.emit(&Event::DownloadFileFinished {
                        name: file.to_string(),
                    });
                }
            }
            3 => {
                let percent = value.percent.unwrap_or(0).min(100) as u8;
                let current = value.current.unwrap_or(0) as usize;
                let total = value.total.unwrap_or(0) as usize;
                let name = value.name.as_deref().unwrap_or("").to_string();
                sink.emit(&Event::InstallProgress {
                    percent,
                    current,
                    total,
                    name,
                });
            }
            4 => {
                let percent = value.percent.unwrap_or(0).min(100) as u8;
                let current = value.current.unwrap_or(0) as usize;
                let total = value.total.unwrap_or(0) as usize;
                let name = value.name.as_deref().unwrap_or("").to_string();
                sink.emit(&Event::RemoveProgress {
                    percent,
                    current,
                    total,
                    name,
                });
            }
            _ => {}
        }
    }));
}

#[derive(serde::Deserialize)]
struct ProgressPayload<'a> {
    #[serde(default)]
    percent: Option<u64>,
    #[serde(default)]
    received: Option<u64>,
    #[serde(default)]
    total: Option<u64>,
    #[serde(default, borrow)]
    file: Option<std::borrow::Cow<'a, str>>,
    #[serde(default)]
    current: Option<u64>,
    #[serde(default, borrow)]
    name: Option<std::borrow::Cow<'a, str>>,
}

fn cstring_vec(values: &[String]) -> Result<(Vec<CString>, Vec<*const c_char>)> {
    let owned: Vec<CString> = values
        .iter()
        .map(|value| cstring(value))
        .collect::<Result<_>>()?;
    let pointers = owned.iter().map(|value| value.as_ptr()).collect();
    Ok((owned, pointers))
}

fn derive_alias(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or_default();
    let alias = last.strip_suffix(".repo").unwrap_or(last);
    if alias.is_empty() {
        "repo".to_string()
    } else {
        alias.to_string()
    }
}

fn parse_output<T: DeserializeOwned>(output: *mut c_char, error: *mut c_char) -> Result<T> {
    let text = take_output(output, error)?;
    serde_json::from_str(&text).map_err(Into::into)
}

fn take_output(output: *mut c_char, error: *mut c_char) -> Result<String> {
    if output.is_null() {
        return Err(unsafe { take_error(error) });
    }
    unsafe { take_c_string(output) }
        .ok_or_else(|| Error::Backend("libzypp bridge returned an empty response".into()))
}

/// Takes ownership of a string returned by the bridge and frees it.
unsafe fn take_c_string(value: *mut c_char) -> Option<String> {
    if value.is_null() {
        return None;
    }

    let text = unsafe { CStr::from_ptr(value) }
        .to_string_lossy()
        .into_owned();
    unsafe { saku_string_free(value) };
    Some(text)
}

const BRIDGE_ERROR_PREFIX: &str = "[saku:";

/// Classifies structured errors returned by the C++ bridge. The bridge encodes
/// the error category as a stable machine-readable prefix and keeps the human
/// diagnostic after it. Plain messages from older bridges are classified by
/// their stable internal prefixes as a fallback.
fn classify_bridge_error(message: String) -> Error {
    if let Some(rest) = message.strip_prefix(BRIDGE_ERROR_PREFIX)
        && let Some((kind, body)) = rest.split_once("] ")
    {
        let body = body.to_string();
        return match kind {
            "not-found" => Error::NotFound(body),
            "repo-not-found" => Error::InvalidArgs(body),
            "already-exists" => Error::AlreadyExists(body),
            "invalid-args" => Error::InvalidArgs(body),
            "zypp" => Error::Zypp(body),
            "commit" => Error::CommitFailed(body),
            "privileges" => Error::Privileges(body),
            "no-repos" => Error::NoRepos(body),
            _ => Error::Backend(message),
        };
    }
    if message.starts_with("package/capability not found")
        || message.starts_with("package not found: ")
        || message.starts_with("patch not found: ")
        || message.starts_with("source package not found: ")
        || message.starts_with("package/capability has no installable candidate")
        || message.starts_with("patch has no installable candidate")
        || message.starts_with("source package has no installable candidate")
    {
        return Error::NotFound(message);
    }
    if message.starts_with("repository not found: ")
        || message.starts_with("repository excluded by --repo: ")
        || message.starts_with("service not found: ")
        || message.starts_with("service alias is required")
        || message.starts_with("service URL is required")
        || message.starts_with("invalid capability: ")
        || message.starts_with("capability must not be empty")
    {
        return Error::InvalidArgs(message);
    }
    if message.starts_with("service already exists: ") {
        return Error::AlreadyExists(message);
    }
    if message.starts_with("dependency resolution failed") {
        return Error::Zypp(message);
    }
    if message.starts_with("transaction commit failed") {
        return Error::CommitFailed(message);
    }
    Error::Backend(message)
}

unsafe fn take_error(error: *mut c_char) -> Error {
    match unsafe { take_c_string(error) } {
        Some(message) => classify_bridge_error(message),
        None => Error::Backend("libzypp bridge failed without an error message".to_string()),
    }
}

/// Bridge version, useful for diagnostics.
#[allow(dead_code)]
pub fn bridge_version() -> String {
    let value = unsafe { saku_bridge_version() };
    if value.is_null() {
        "unknown".to_string()
    } else {
        unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned()
    }
}
