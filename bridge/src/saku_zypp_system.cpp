#include "bridge_internal.h"

namespace {

using saku_detail::SakuErrorKind;
using saku_detail::SakuException;
using saku_detail::FastCatalog;
using saku_detail::FastPackageEntry;
using saku_detail::IdentId;
using saku_detail::PackageEntry;
using saku_detail::Writer;
using saku_detail::build_catalog;
using saku_detail::packages_json;
using saku_detail::write_entries_object;
using saku_detail::ensure_zypp;
using saku_detail::guarded;
using saku_detail::json_object_with_number;
using saku_detail::json_object_with_raw;
using saku_detail::json_object_with_string;
using saku_detail::load_repository_pool;
using saku_detail::load_system_only;
using saku_detail::package_entry_json;
using saku_detail::parse_kind;
using saku_detail::repo_filter_for;
using saku_detail::repo_manager;
using saku_detail::repo_selected;
using saku_detail::require_array_not_null;
using saku_detail::require_ctx;
using saku_detail::safe_repo_alias;

} // namespace

/// Size of the regular files below `path` (or of `path` itself). Symlinks are
/// not followed, a missing path counts as empty.
unsigned long long tree_size(const zypp::Pathname& path) {
    namespace fs = std::filesystem;
    std::error_code ec;
    const fs::file_status status = fs::symlink_status(path.asString(), ec);
    if (ec || status.type() == fs::file_type::not_found) {
        return 0;
    }
    if (fs::is_regular_file(status)) {
        const auto size = fs::file_size(path.asString(), ec);
        return ec ? 0 : size;
    }
    if (!fs::is_directory(status)) {
        return 0;
    }
    unsigned long long total = 0;
    fs::recursive_directory_iterator it(path.asString(),
                                        fs::directory_options::skip_permission_denied, ec);
    for (; !ec && it != fs::recursive_directory_iterator(); it.increment(ec)) {
        struct stat info;
        if (::lstat(it->path().c_str(), &info) == 0 && S_ISREG(info.st_mode)) {
            total += static_cast<unsigned long long>(info.st_size);
        }
    }
    return total;
}

bool path_exists(const zypp::Pathname& path) {
    std::error_code ec;
    return std::filesystem::symlink_status(path.asString(), ec).type()
        != std::filesystem::file_type::not_found;
}

char* saku_clean(saku_ctx* ctx, const char* const* aliases, size_t alias_count, int packages,
                 int metadata, int raw_metadata, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        require_array_not_null(aliases, alias_count, "aliases");
        zypp::RepoManager& manager = repo_manager(*ctx);
        const zypp::RepoManagerOptions& options = *ctx->repo_options;
        const bool system_root = zypp::Pathname(ctx->root).emptyOrRoot();
        // libzypp's geoip cache is not relative to --root, so it is only
        // cleaned for the system root, as `RepoManager::cleanMetadata` does.
        const zypp::Pathname geoip = zypp::ZConfig::instance().geoipCachePath();

        // Unlike refresh, disabled repositories are cleaned as well.
        const bool all_repos = alias_count == 0 && !ctx->has_repo_filter;
        std::vector<zypp::RepoInfo> repos;
        if (alias_count == 0) {
            for (auto it = manager.repoBegin(); it != manager.repoEnd(); ++it) {
                if (repo_selected(*ctx, it->alias())) {
                    repos.push_back(*it);
                }
            }
        } else {
            for (size_t i = 0; i < alias_count; ++i) {
                const std::string alias = aliases[i] != nullptr ? aliases[i] : "";
                if (!manager.hasRepo(alias)) {
                    throw SakuException(SakuErrorKind::RepoNotFound,
                                        "repository not found: " + alias);
                }
                if (!repo_selected(*ctx, alias)) {
                    throw SakuException(SakuErrorKind::InvalidArgs,
                                        "repository excluded by --repo: " + alias);
                }
                repos.push_back(manager.getRepo(alias));
            }
        }

        // What must be gone afterwards.
        std::vector<zypp::Pathname> targets;
        // A user who may not write the system cache gets another packages
        // directory, which is where `.preload` then lives.
        std::vector<zypp::Pathname> alternate_packages;
        for (const auto& repo : repos) {
            const std::string name = repo.escaped_alias();
            if (packages != 0) {
                // Includes `.preload`, where the Rust downloader stores RPMs.
                targets.push_back(options.repoPackagesCachePath / name);
                if (repo.packagesPath() != targets.back()) {
                    alternate_packages.push_back(repo.packagesPath());
                }
            }
            if (metadata != 0) {
                targets.push_back(options.repoSolvCachePath / name);
            }
            if (raw_metadata != 0) {
                targets.push_back(options.repoRawCachePath / name);
            }
        }
        std::sort(alternate_packages.begin(), alternate_packages.end());
        alternate_packages.erase(
            std::unique(alternate_packages.begin(), alternate_packages.end()),
            alternate_packages.end());
        targets.insert(targets.end(), alternate_packages.begin(), alternate_packages.end());
        if (raw_metadata != 0 && system_root) {
            targets.push_back(geoip);
        }
        // Everything that may shrink, without overlaps: the freed size is the
        // difference over the whole call.
        std::vector<zypp::Pathname> measured;
        if (all_repos) {
            // Includes cache directories of repositories that no longer exist,
            // but only those belonging to the requested categories.
            if (packages != 0) {
                measured.push_back(options.repoPackagesCachePath);
            }
            if (metadata != 0) {
                measured.push_back(options.repoSolvCachePath);
                // zypper drops the installed packages' cache with the others.
                targets.push_back(options.repoSolvCachePath / "@System");
            }
            if (raw_metadata != 0) {
                measured.push_back(options.repoRawCachePath);
            }
            measured.insert(measured.end(), alternate_packages.begin(),
                            alternate_packages.end());
            if (raw_metadata != 0 && system_root) {
                measured.push_back(geoip);
            }
        } else {
            measured = targets;
        }

        unsigned long long before = 0;
        for (const auto& path : measured) {
            before += tree_size(path);
        }

        for (const auto& repo : repos) {
            if (packages != 0) {
                manager.cleanPackages(repo);
            }
            if (metadata != 0) {
                manager.cleanCache(repo);
            }
            if (raw_metadata != 0) {
                if (system_root) {
                    manager.cleanMetadata(repo);
                } else {
                    // cleanMetadata would wipe the host's geoip cache as well.
                    zypp::filesystem::recursive_rmdir(options.repoRawCachePath
                                                      / repo.escaped_alias());
                }
            }
        }
        for (const auto& path : alternate_packages) {
            zypp::filesystem::recursive_rmdir(path);
        }
        if (raw_metadata != 0 && system_root) {
            zypp::filesystem::recursive_rmdir(geoip);
        }
        if (all_repos) {
            manager.cleanCacheDirGarbage();
            if (metadata != 0) {
                zypp::filesystem::recursive_rmdir(options.repoSolvCachePath / "@System");
            }
        }
        ctx->pool_loaded = false;
        if (raw_metadata != 0) {
            ctx->plus_content_applied = false;
        }

        // libzypp ignores errors while removing; do not report success for a
        // cache that is still there, e.g. for lack of permission.
        for (const auto& path : targets) {
            if (path_exists(path)) {
                throw SakuException(SakuErrorKind::Zypp,
                                    "cannot remove " + path.asString()
                                        + (geteuid() != 0
                                               ? " (permission denied? try as root)"
                                               : ""));
            }
        }

        unsigned long long after = 0;
        for (const auto& path : measured) {
            after += tree_size(path);
        }
        return json_object_with_number(
            "freed_bytes", before > after ? before - after : 0);
    });
}

char* saku_system_architecture(char** error_out) {
    return guarded(error_out, []() {
        return json_object_with_string(
            "architecture", zypp::Arch::detectSystemArchitecture().asString());
    });
}

char* saku_target_os(const char* root, char** error_out) {
    return guarded(error_out, [&]() {
        const zypp::Pathname root_path((root != nullptr && *root != '\0') ? root : "/");
        return json_object_with_string(
            "target_os", zypp::Target::targetDistribution(root_path));
    });
}

char* saku_locks(saku_ctx* ctx, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        zypp::Locks& locks = zypp::Locks::instance();
        locks.read(ctx->locks_file());
        Writer out;
        out.begin_object();
        out.key("locks");
        out.begin_array();
        for (const auto& query : locks) {
            std::ostringstream desc;
            bool first_kind = true;
            for (const auto& kind : query.kinds()) {
                if (!first_kind) {
                    desc << ',';
                }
                first_kind = false;
                desc << kind;
            }
            if (first_kind) {
                desc << "any";
            }
            desc << ':';
            bool first_name = true;
            for (const auto& name : query.attribute(zypp::sat::SolvAttr::name)) {
                if (!first_name) {
                    desc << ',';
                }
                first_name = false;
                desc << name;
            }
            for (const auto& name : query.strings()) {
                if (!first_name) {
                    desc << ',';
                }
                first_name = false;
                desc << name;
            }
            if (query.editionRel() != zypp::Rel::ANY) {
                desc << ' ' << query.editionRel() << ' ' << query.edition();
            }
            if (!query.repos().empty()) {
                desc << " @";
                bool first_repo = true;
                for (const auto& repo : query.repos()) {
                    if (!first_repo) {
                        desc << ',';
                    }
                    first_repo = false;
                    desc << repo;
                }
            }
            out.string(desc.str());
        }
        out.end_array();
        out.end_object();
        return out.take();
    });
}

char* saku_add_lock(saku_ctx* ctx, const char* spec, const char* kind, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const std::string name = spec != nullptr ? spec : "";
        zypp::PoolQuery query;
        query.setMatchGlob();
        query.addKind(parse_kind(kind != nullptr ? kind : "package"));
        query.addAttribute(zypp::sat::SolvAttr::name, name);

        zypp::Locks& locks = zypp::Locks::instance();
        locks.read(ctx->locks_file());
        locks.addLock(query);
        locks.save(ctx->locks_file());
        return json_object_with_string("added", name);
    });
}

char* saku_remove_lock(saku_ctx* ctx, const char* spec, const char* kind, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const std::string name = spec != nullptr ? spec : "";
        zypp::PoolQuery query;
        query.setMatchGlob();
        query.addKind(parse_kind(kind != nullptr ? kind : "package"));
        query.addAttribute(zypp::sat::SolvAttr::name, name);

        zypp::Locks& locks = zypp::Locks::instance();
        locks.read(ctx->locks_file());
        locks.removeLock(query);
        locks.save(ctx->locks_file());
        return json_object_with_string("removed", name);
    });
}

char* saku_source_packages(saku_ctx* ctx, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        load_system_only(*ctx);
        struct Entry {
            std::string name;
            std::string version;
            std::string arch;
            std::string longname;
            std::vector<std::string> installed;
        };
        std::map<std::string, Entry> sources;
        const zypp::Repository system =
            zypp::sat::Pool::instance().findSystemRepo();
        if (system) {
            for (const auto& solv : system.solvables()) {
                if (!solv || !solv.isKind(zypp::ResKind::package)) {
                    continue;
                }
                zypp::Package::constPtr pkg = zypp::asKind<zypp::Package>(solv);
                if (!pkg) {
                    continue;
                }
                const std::string source_name = pkg->sourcePkgName();
                const std::string source_version = pkg->sourcePkgEdition().asString();
                std::string source_type = pkg->sourcePkgType();
                if (source_type.empty()) {
                    source_type = "src";
                }
                const std::string longname =
                    source_name + "-" + source_version + "." + source_type;
                Entry& entry = sources[longname];
                if (entry.longname.empty()) {
                    entry.name = source_name;
                    entry.version = source_version;
                    entry.arch = source_type;
                    entry.longname = longname;
                }
                entry.installed.push_back(solv.name() + "-"
                                          + solv.edition().asString() + "."
                                          + solv.arch().asString());
            }
        }
        Writer out;
        out.begin_object();
        out.key("packages");
        out.begin_array();
        for (auto& [longname, entry] : sources) {
            (void)longname;
            std::sort(entry.installed.begin(), entry.installed.end());
            out.begin_object();
            out.string_field("name", entry.name);
            out.string_field("version", entry.version);
            out.string_field("arch", entry.arch);
            out.string_field("longname", entry.longname);
            out.key("installed_packages");
            out.begin_array();
            for (const auto& installed : entry.installed) {
                out.string(installed);
            }
            out.end_array();
            out.end_object();
        }
        out.end_array();
        out.end_object();
        return out.take();
    });
}

char* saku_source_download(saku_ctx* ctx, const char* source_name,
                           const char* source_version, const char* source_type,
                           const char* destination, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const std::string name = source_name != nullptr ? source_name : "";
        const std::string version =
            source_version != nullptr ? source_version : "";
        const std::string type = source_type != nullptr ? source_type : "";
        const std::string dest = destination != nullptr ? destination : "";
        if (name.empty() || version.empty() || dest.empty()) {
            throw SakuException(
                SakuErrorKind::InvalidArgs,
                "source package name, version and destination are required");
        }
        const std::string longname = name + "-" + version + "." + type;
        load_repository_pool(*ctx, true);

        const zypp::Edition edition(version);
        zypp::SrcPackage::constPtr found;
        zypp::SrcPackage::constPtr fallback;
        zypp::ResPool pool(zypp::ResPool::instance());
        for (auto it = pool.byIdentBegin<zypp::SrcPackage>(name);
             it != pool.byIdentEnd<zypp::SrcPackage>(name); ++it) {
            zypp::SrcPackage::constPtr candidate =
                (*it)->asKind<zypp::SrcPackage>();
            if (!candidate || candidate->edition() != edition) {
                continue;
            }
            if (type.empty() || candidate->sourcePkgType() == type) {
                found = candidate;
                break;
            }
            if (!fallback) {
                fallback = candidate;
            }
        }
        if (!found) {
            found = fallback;
        }
        if (!found) {
            throw SakuException(SakuErrorKind::Generic,
                                "Source package '" + longname
                                    + "' is not provided by any repository.");
        }
        zypp::repo::RepoMediaAccess access;
        zypp::repo::SrcPackageProvider provider(access);
        zypp::ManagedFile localfile = provider.provideSrcPackage(found);
        const zypp::Pathname destination_path(dest);
        zypp::filesystem::assert_dir(destination_path.dirname());
        if (zypp::filesystem::hardlinkCopy(localfile, destination_path) != 0) {
            throw SakuException(SakuErrorKind::Generic,
                                "Error downloading source package '" + longname + "'.");
        }
        return json_object_with_string("path", destination_path.asString());
    });
}

char* saku_licenses(saku_ctx* ctx, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        load_system_only(*ctx);
        struct Entry {
            std::string sort_key;
            std::string json;
        };
        std::vector<Entry> entries;
        const zypp::Repository system =
            zypp::sat::Pool::instance().findSystemRepo();
        if (system) {
            for (const auto& solv : system.solvables()) {
                if (!solv || !solv.isKind(zypp::ResKind::package)) {
                    continue;
                }
                std::string license;
                try {
                    license = solv.lookupStrAttribute(zypp::sat::SolvAttr::license);
                } catch (...) {
                }
                if (license.empty()) {
                    try {
                        license = solv.licenseToConfirm();
                    } catch (...) {
                    }
                }
                std::string eula;
                try {
                    eula = solv.lookupStrAttribute(zypp::sat::SolvAttr::eula);
                } catch (...) {
                }
                Writer out;
                out.begin_object();
                out.string_field("name", solv.name());
                out.string_field("version", solv.edition().asString());
                out.string_field("arch", solv.arch().asString());
                out.string_field("license", license);
                out.string_field("eula", eula);
                out.end_object();
                const std::string key = solv.name() + "\n" + solv.edition().asString();
                entries.push_back({key, out.take()});
            }
        }
        std::sort(entries.begin(), entries.end(),
                  [](const Entry& lhs, const Entry& rhs) {
                      return lhs.sort_key < rhs.sort_key;
                  });
        Writer out;
        out.begin_object();
        out.key("packages");
        out.begin_array();
        for (const auto& entry : entries) {
            out.raw(entry.json);
        }
        out.end_array();
        out.end_object();
        return out.take();
    });
}

char* saku_available_locales(saku_ctx* ctx, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        load_repository_pool(*ctx, true);
        std::set<std::string> codes;
        for (const auto& solv : zypp::sat::Pool::instance().solvables()) {
            if (!solv || solv.isSystem() || !solv.isKind(zypp::ResKind::package)) {
                continue;
            }
            try {
                for (const auto& locale : solv.getSupportedLocales()) {
                    const std::string code = locale.code();
                    if (!code.empty()) {
                        codes.insert(code);
                    }
                }
            } catch (...) {
            }
        }
        Writer out;
        out.begin_object();
        out.key("locales");
        out.begin_array();
        for (const auto& code : codes) {
            out.string(code);
        }
        out.end_array();
        out.end_object();
        return out.take();
    });
}

char* saku_locale_packages(saku_ctx* ctx, const char* const* locale_texts,
                           size_t locale_count, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        require_array_not_null(locale_texts, locale_count, "locales");
        std::vector<std::string> names;
        names.reserve(locale_count);
        for (size_t i = 0; i < locale_count; ++i) {
            const std::string name =
                locale_texts != nullptr && locale_texts[i] != nullptr
                    ? locale_texts[i]
                    : "";
            if (name.empty()) {
                throw SakuException(SakuErrorKind::InvalidArgs,
                                    "locale must not be empty");
            }
            if (std::find(names.begin(), names.end(), name) == names.end()) {
                names.push_back(name);
            }
        }
        Writer out;
        out.begin_object();
        out.key("locales");
        out.begin_object();
        if (names.empty()) {
            out.end_object();
            out.end_object();
            return out.take();
        }

        load_repository_pool(*ctx, true);
        // libzypp's Solvable::supportsLocale(Locale) matches exact normalized
        // Locale equality (Locale strips '.encoding' and '@modifier'), with no
        // implicit language fallback. Group requested indices by that Locale so
        // each solvable's supported locale set only needs to be read once.
        std::unordered_map<zypp::Locale, std::vector<size_t>> requested;
        requested.reserve(names.size());
        for (size_t i = 0; i < names.size(); ++i) {
            requested[zypp::Locale(names[i])].push_back(i);
        }
        std::vector<std::unordered_set<IdentId>> locale_idents(names.size());
        std::unordered_set<IdentId> all_idents;
        for (const auto& solv : zypp::sat::Pool::instance().solvables()) {
            if (!solv || !solv.isKind(zypp::ResKind::package)) {
                continue;
            }
            zypp::LocaleSet supported;
            try {
                supported = solv.getSupportedLocales();
            } catch (...) {
                continue;
            }
            if (supported.empty()) {
                continue;
            }
            const IdentId ident = solv.ident().id();
            auto record = [&](const std::vector<size_t>& indices) {
                for (const size_t index : indices) {
                    locale_idents[index].insert(ident);
                }
                all_idents.insert(ident);
            };
            if (supported.size() <= requested.size()) {
                for (const auto& locale : supported) {
                    const auto it = requested.find(locale);
                    if (it != requested.end()) {
                        record(it->second);
                    }
                }
            } else {
                for (const auto& wanted : requested) {
                    if (supported.find(wanted.first) != supported.end()) {
                        record(wanted.second);
                    }
                }
            }
        }
        FastCatalog catalog;
        if (!all_idents.empty()) {
            catalog = build_catalog(zypp::ResKind::package, &all_idents, true);
        }
        const std::set<std::string>* repos = repo_filter_for(*ctx);
        for (size_t i = 0; i < names.size(); ++i) {
            out.key(names[i]);
            std::vector<PackageEntry> entries;
            entries.reserve(locale_idents[i].size());
            for (const IdentId ident : locale_idents[i]) {
                const auto it = catalog.find(ident);
                if (it == catalog.end()) {
                    continue;
                }
                FastPackageEntry& entry = it->second;
                const zypp::sat::Solvable selected =
                    entry.candidate ? entry.candidate : entry.installed;
                if (!selected) {
                    continue;
                }
                if (repos != nullptr
                    && repos->find(safe_repo_alias(selected)) == repos->end()) {
                    continue;
                }
                std::string json = package_entry_json(entry.name,
                                                      zypp::ResKind::package,
                                                      selected, entry.installed);
                entries.emplace_back(entry.name, std::move(json));
            }
            write_entries_object(out, "packages", std::move(entries));
        }
        out.end_object();
        out.end_object();
        return out.take();
    });
}

char* saku_locale_removal_packages(saku_ctx* ctx, const char* const* removed,
                                   size_t removed_count,
                                   const char* const* remaining,
                                   size_t remaining_count, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        require_array_not_null(removed, removed_count, "removed");
        require_array_not_null(remaining, remaining_count, "remaining");
        ensure_zypp(*ctx);
        load_system_only(*ctx);

        const auto expand_locale = [](const char* text,
                                      std::unordered_set<std::string>& out) {
            if (text == nullptr || *text == '\0') {
                return;
            }
            for (zypp::Locale locale(text); locale; locale = locale.fallback()) {
                const std::string code = locale.code();
                if (code.empty()) {
                    break;
                }
                out.insert(code);
            }
        };

        std::unordered_set<std::string> current_ids;
        for (size_t i = 0; i < remaining_count; ++i) {
            expand_locale(remaining[i], current_ids);
        }
        std::unordered_set<std::string> removed_ids;
        for (size_t i = 0; i < removed_count; ++i) {
            std::unordered_set<std::string> expanded;
            expand_locale(removed[i], expanded);
            for (const auto& code : expanded) {
                if (current_ids.find(code) == current_ids.end()) {
                    removed_ids.insert(code);
                }
            }
        }
        if (removed_ids.empty()) {
            return packages_json({});
        }

        std::set<std::string> names;
        for (const auto& solv : zypp::sat::Pool::instance().solvables()) {
            if (!solv || !solv.isSystem() || !solv.isKind(zypp::ResKind::package)) {
                continue;
            }
            bool supports_removed = false;
            bool supports_current = false;
            try {
                const zypp::LocaleSet locales = solv.getSupportedLocales();
                for (const auto& locale : locales) {
                    const std::string code = locale.code();
                    if (current_ids.find(code) != current_ids.end()) {
                        supports_current = true;
                        break;
                    }
                    if (removed_ids.find(code) != removed_ids.end()) {
                        supports_removed = true;
                    }
                }
            } catch (...) {
                continue;
            }
            if (supports_removed && !supports_current) {
                names.insert(solv.name());
            }
        }

        Writer out;
        out.begin_object();
        out.key("packages");
        out.begin_array();
        for (const auto& name : names) {
            out.string(name);
        }
        out.end_array();
        out.end_object();
        return out.take();
    });
}

char* saku_cleanlocks(saku_ctx* ctx, int only_duplicates, int only_empty,
                      char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        zypp::Locks& locks = zypp::Locks::instance();
        locks.read(ctx->locks_file());
        const size_t before = locks.size();
        if (only_duplicates == 0 || only_empty != 0) {
            try {
                load_repository_pool(*ctx, true);
            } catch (...) {
                // Duplicate cleanup and offline empty-lock checks still work
                // against the installed system repository.
                load_system_only(*ctx);
            }
            locks.apply();
        }
        if (only_duplicates != 0 || only_empty == 0) {
            locks.removeDuplicates();
        }
        if (only_empty != 0 || only_duplicates == 0) {
            locks.removeEmpty();
        }
        locks.save(ctx->locks_file());
        locks.read(ctx->locks_file());
        const size_t after = locks.size();
        return json_object_with_number(
            "removed", before > after ? before - after : 0);
    });
}

