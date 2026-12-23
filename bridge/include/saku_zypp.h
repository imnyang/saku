#ifndef SAKU_ZYPP_H
#define SAKU_ZYPP_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * C ABI between the Rust frontend and the libzypp C++ bridge.
 *
 * Conventions:
 *  - Every function that returns `char*` returns a heap-allocated, NUL-terminated
 *    UTF-8 JSON document. The caller must release it with saku_string_free().
 *  - On failure, NULL is returned and `error_out` (when non-NULL) receives a
 *    heap-allocated UTF-8 error message, also released with saku_string_free().
 *  - `error_out` is always set to NULL before work starts.
 *  - Requests use typed C arguments; responses are JSON. This keeps the FFI
 *    small and avoids shipping a JSON parser in the bridge.
 */

typedef struct saku_ctx saku_ctx;

/*
 * Progress callback. `kind` is a numeric event kind (see src/backend/zypp.rs), and
 * `json` points to a borrowed JSON payload valid only for the duration of the
 * call. It must not be freed by the callback.
 */
typedef void (*saku_progress_cb)(int kind, const char* json, void* userdata);

/*
 * Dependency-conflict callback. Receives a JSON problem document and returns
 * the chosen 0-based solution index, or -1 to cancel.
 */
typedef int (*saku_problem_cb)(const char* problem_json, void* userdata);

/*
 * Signing-key callback. Receives a JSON key document and returns
 * 0 (reject), 1 (trust temporarily) or 2 (trust and import).
 */
typedef int (*saku_key_cb)(const char* key_json, void* userdata);

const char* saku_bridge_version(void);

/*
 * Session options for saku_open() and saku_build_cache(). All pointer fields
 * may be NULL/zero for defaults. `releasever`, when non-NULL, overrides
 * libzypp's `$releasever` repository variable for this process (via
 * ZYPP_REPO_RELEASEVER). `plus_repos` are temporary repository URIs used for
 * this context only; they are never written to repos.d. `plus_content`
 * temporarily enables matching disabled repositories. The *_dir fields
 * override libzypp's repository/services/cache paths.
 */
typedef struct saku_options {
    const char* releasever;
    const char* const* plus_repos;
    size_t plus_repo_count;
    const char* const* plus_content;
    size_t plus_content_count;
    int gpg_auto_import_keys;
    int no_gpg_checks;
    int disable_repositories;
    int no_cd;
    int no_remote;
    int disable_system_resolvables;
    int ignore_unknown;
    const char* repos_dir;
    const char* services_dir;
    const char* cache_dir;
    const char* raw_cache_dir;
    const char* solv_cache_dir;
    const char* pkg_cache_dir;
} saku_options;

/*
 * Opens a libzypp context for `root` with the given options (may be NULL).
 */
saku_ctx* saku_open(const char* root,
                    const saku_options* options,
                    char** error_out);
void saku_close(saku_ctx* ctx);

char* saku_repos(saku_ctx* ctx, char** error_out);

/*
 * Restricts the active repository set to the given aliases. Unmentioned
 * repositories are hidden from queries, refreshes and the resolver.
 */
char* saku_set_repo_filter(saku_ctx* ctx,
                           const char* const* aliases,
                           size_t alias_count,
                           char** error_out);

/*
 * Exclude repositories from the rest of this process, e.g. after their
 * automatic refresh failed. This does not modify the repository configuration.
 */
char* saku_skip_repos(saku_ctx* ctx,
                      const char* const* aliases,
                      size_t alias_count,
                      char** error_out);

char* saku_add_repo(saku_ctx* ctx,
                    const char* alias,
                    const char* name,
                    const char* url,
                    const char* gpgkey,
                    int enabled,
                    int gpg_check,
                    int priority,
                    int autorefresh,
                    int keeppackages,
                    char** error_out);

/*
 * Applies changes to an existing repository. `name` is NULL when unchanged;
 * boolean and priority arguments use -1 for unchanged.
 */
char* saku_modify_repo(saku_ctx* ctx,
                       const char* alias,
                       const char* name,
                       int enabled,
                       int gpg_check,
                       int priority,
                       int autorefresh,
                       int keeppackages,
                       char** error_out);

char* saku_remove_repo(saku_ctx* ctx, const char* alias, char** error_out);

/*
 * Renames an existing repository while preserving all RepoInfo attributes
 * (service, type, content keywords, gpgcheck, packages path, etc.).
 */
char* saku_rename_repo(saku_ctx* ctx,
                       const char* old_alias,
                       const char* new_alias,
                       char** error_out);

/*
 * Describes where the metadata of the given (default: all enabled) repositories
 * comes from, so that the caller can download it ahead of
 * saku_refresh_metadata(). Repositories with multiple plain HTTP(S) base URLs
 * and/or a plain mirrorlist/metalink URL are reported with all their origins;
 * the downloader resolves the mirrorlist and falls back to libzypp on failure.
 */
char* saku_refresh_sources(saku_ctx* ctx,
                           const char* const* aliases,
                           size_t alias_count,
                           char** error_out);

/*
 * Like saku_refresh_sources(), for automatic refreshes before transactions:
 * includes enabled autorefresh repositories from `aliases` and disabled
 * repositories that may be selected by `--plus-content` (probed via their
 * repomd content keywords when no metadata is cached).
 */
char* saku_auto_refresh_sources(saku_ctx* ctx,
                                const char* const* aliases,
                                size_t alias_count,
                                char** error_out);

/*
 * Refreshes the metadata of one repository. `staged` is NULL to use the network,
 * or a local directory holding new metadata. libzypp verifies staged metadata
 * as usual and falls back to the network if it is not acceptable.
 */
char* saku_refresh_metadata(saku_ctx* ctx,
                            const char* alias,
                            const char* staged,
                            int force,
                            saku_key_cb key_callback,
                            void* key_userdata,
                            char** error_out);

/* Builds the solv cache if needed, loads the repository and reports its
 * package counts: `packages` in total and `updated_packages` added or changed
 * since the previous cache. */
char* saku_load_repo(saku_ctx* ctx,
                     const char* alias,
                     saku_key_cb key_callback,
                     void* key_userdata,
                     char** error_out);

/*
 * Builds the solv cache of one repository if needed. Works without a context
 * and takes no libzypp lock, so that helper processes can build several caches
 * in parallel while another process owns the context. `options` supplies the
 * same path overrides used by the parent context (may be NULL).
 */
char* saku_build_cache(const char* root,
                       const char* alias,
                       const saku_options* options,
                       char** error_out);

char* saku_search(saku_ctx* ctx,
                  const char* query,
                  int search_descriptions,
                  int match_exact,
                  int case_sensitive,
                  int file_list,
                  int installed_only,
                  const char* kind,
                  char** error_out);
char* saku_info(saku_ctx* ctx,
                const char* const* specs,
                size_t spec_count,
                int match_substrings,
                const char* kind,
                char** error_out);
char* saku_what_provides(saku_ctx* ctx,
                         const char* const* specs,
                         size_t spec_count,
                         const char* kind,
                         char** error_out);
char* saku_packages(saku_ctx* ctx,
                    int installed_only,
                    int available_only,
                    int updates_only,
                    int all_updates,
                    const char* kind,
                    char** error_out);

/* Lists known patches with zypper-style status/category/severity metadata. */
char* saku_patches(saku_ctx* ctx, char** error_out);

char* saku_resolve(saku_ctx* ctx,
                   const char* action,
                   const char* const* specs,
                   size_t spec_count,
                   const char* const* from_repos,
                   size_t from_repo_count,
                   int force,
                   const char* kind,
                   int no_recommends,
                   int clean_deps,
                   int force_resolution,
                   int plan_only,
                   int build_deps_only,
                   int no_build_deps,
                   int oldpackage,
                   int replace_files,
                   int allow_vendor_change,
                   saku_problem_cb problem_callback,
                   void* problem_userdata,
                   char** error_out);

/*
 * Lists the packages the plan needs to download, together with plain base URLs
 * and, where available, repository mirrorlist/metalink URLs so the downloader
 * can resolve mirrors ahead of libzypp. Checksum information stays mandatory.
 */
char* saku_downloads(saku_ctx* ctx, const char* plan_id, char** error_out);

char* saku_commit(saku_ctx* ctx,
                  const char* plan_id,
                  int dry_run,
                  int download_only,
                  const char* download_mode,
                  saku_key_cb key_callback,
                  void* key_userdata,
                  saku_progress_cb callback,
                  void* userdata,
                  char** error_out);

/*
 * Cleans the caches of the given (default: all, disabled ones included)
 * repositories: downloaded packages, the parsed metadata cache and/or the raw
 * metadata cache. Fails if something could not be removed. Returns
 * {"freed_bytes":N}.
 */
char* saku_clean(saku_ctx* ctx,
                 const char* const* aliases,
                 size_t alias_count,
                 int packages,
                 int metadata,
                 int raw_metadata,
                 char** error_out);

/*
 * Lists source packages covering all installed binary packages, grouped by
 * source package long name (name-version.src|nosrc). Does not need repositories.
 */
char* saku_source_packages(saku_ctx* ctx, char** error_out);

/*
 * Provides one source package from the enabled repositories and copies it to
 * `destination`. Fails if no repository provides that source package.
 */
char* saku_source_download(saku_ctx* ctx,
                           const char* source_name,
                           const char* source_version,
                           const char* source_type,
                           const char* destination,
                           char** error_out);

char* saku_locks(saku_ctx* ctx, char** error_out);
char* saku_system_architecture(char** error_out);
char* saku_target_os(const char* root, char** error_out);
char* saku_add_lock(saku_ctx* ctx, const char* spec, const char* kind, char** error_out);
char* saku_remove_lock(saku_ctx* ctx, const char* spec, const char* kind, char** error_out);

/* Licenses and EULAs of installed packages. */
char* saku_licenses(saku_ctx* ctx, char** error_out);
/* Locales supported by available packages. */
char* saku_available_locales(saku_ctx* ctx, char** error_out);
/*
 * Packages supporting each of the given locales. Returns
 * {"locales":{"de":{"packages":[...]},...}}.
 */
char* saku_locale_packages(saku_ctx* ctx,
                           const char* const* locales,
                           size_t locale_count,
                           char** error_out);
/*
 * Installed packages supporting a locale in `removed` (including locale
 * fallbacks) unless they also support a `remaining` locale or one of its
 * fallbacks. Returns {"packages":[...]}.
 */
char* saku_locale_removal_packages(saku_ctx* ctx,
                                   const char* const* removed,
                                   size_t removed_count,
                                   const char* const* remaining,
                                   size_t remaining_count,
                                   char** error_out);

/* Remove duplicate and/or empty locks. Returns {"removed":N}. */
char* saku_cleanlocks(saku_ctx* ctx,
                      int only_duplicates,
                      int only_empty,
                      char** error_out);

/* Repository index services. */
char* saku_services(saku_ctx* ctx, char** error_out);
char* saku_add_service(saku_ctx* ctx,
                       const char* alias,
                       const char* name,
                       const char* url,
                       int enabled,
                       int autorefresh,
                       char** error_out);
char* saku_modify_service(saku_ctx* ctx,
                          const char* alias,
                          const char* name,
                          int enabled,
                          int autorefresh,
                          const char* const* ar_to_enable,
                          size_t ar_to_enable_count,
                          const char* const* ar_to_disable,
                          size_t ar_to_disable_count,
                          const char* const* rr_to_enable,
                          size_t rr_to_enable_count,
                          const char* const* rr_to_disable,
                          size_t rr_to_disable_count,
                          int cl_to_enable,
                          int cl_to_disable,
                          char** error_out);
char* saku_remove_service(saku_ctx* ctx, const char* alias, char** error_out);
char* saku_refresh_services(saku_ctx* ctx,
                            int force,
                            int restore_status,
                            char** error_out);

void saku_string_free(char* value);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* SAKU_ZYPP_H */
