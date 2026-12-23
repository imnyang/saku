#ifndef SAKU_ZYPP_BRIDGE_INTERNAL_H
#define SAKU_ZYPP_BRIDGE_INTERNAL_H

#include "saku_zypp.h"
#include "json_writer.h"

#include <algorithm>
#include <chrono>
#include <climits>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <limits>
#include <list>
#include <map>
#include <memory>
#include <mutex>
#include <new>
#include <set>
#include <sstream>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>
#include <sys/stat.h>
#include <unistd.h>

#include <zypp/Arch.h>
#include <zypp/CheckSum.h>
#include <zypp/Capability.h>
#include <zypp/DownloadMode.h>
#include <zypp/Edition.h>
#include <zypp/KeyRing.h>
#include <zypp/Package.h>
#include <zypp/PathInfo.h>
#include <zypp/Pathname.h>
#include <zypp/Patch.h>
#include <zypp/PoolItem.h>
#include <zypp/PoolItemBest.h>
#include <zypp/Locks.h>
#include <zypp/PoolQuery.h>
#include <zypp/PurgeKernels.h>
#include <zypp/ResKind.h>
#include <zypp/RepoInfo.h>
#include <zypp/RepoManager.h>
#include <zypp/SrcPackage.h>
#include <zypp/RepoManagerOptions.h>
#include <zypp/Repository.h>
#include <zypp/ResPool.h>
#include <zypp/ResStatus.h>
#include <zypp/Resolver.h>
#include <zypp/Target.h>
#include <zypp/Capabilities.h>
#include <zypp/Locale.h>
#include <zypp/Url.h>
#include <zypp/VendorAttr.h>
#include <zypp/sat/Queue.h>
#include <zypp/ZConfig.h>
#include <zypp/ZYpp.h>
#include <zypp/ZYppCallbacks.h>
#include <zypp/ZYppCommitPolicy.h>
#include <zypp/ZYppCommitResult.h>
#include <zypp/ZYppFactory.h>
#include <zypp/repo/RepoException.h>
#include <zypp/repo/RepoProvideFile.h>
#include <zypp/repo/RepoType.h>
#include <zypp/repo/SrcPackageProvider.h>
#include <zypp/sat/Pool.h>
#include <zypp/sat/Solvable.h>
#include <zypp/sat/SolvAttr.h>
#include <zypp/sat/Transaction.h>
#include <zypp/target/rpm/RpmCallbacks.h>
#include <zypp/target/rpm/RpmHeader.h>

namespace saku_detail {
using Clock = std::chrono::steady_clock;
using saku_json::Writer;
std::string key_request_json(const zypp::PublicKey& key,
                             const zypp::KeyContext& context,
                             bool allow_import);
} // namespace saku_detail

namespace saku_detail {

using saku_json::Writer;

/// Machine-readable error categories crossing the C ABI. The prefix is parsed
/// by the Rust frontend, which strips it before displaying the diagnostic.
enum class SakuErrorKind {
    Generic,
    InvalidArgs,
    NotFound,
    RepoNotFound,
    AlreadyExists,
    Zypp,
    Commit,
    Privileges,
    NoRepos,
};

inline const char* error_prefix(SakuErrorKind kind) {
    switch (kind) {
    case SakuErrorKind::InvalidArgs:
        return "[saku:invalid-args] ";
    case SakuErrorKind::NotFound:
        return "[saku:not-found] ";
    case SakuErrorKind::RepoNotFound:
        return "[saku:repo-not-found] ";
    case SakuErrorKind::AlreadyExists:
        return "[saku:already-exists] ";
    case SakuErrorKind::Zypp:
        return "[saku:zypp] ";
    case SakuErrorKind::Commit:
        return "[saku:commit] ";
    case SakuErrorKind::Privileges:
        return "[saku:privileges] ";
    case SakuErrorKind::NoRepos:
        return "[saku:no-repos] ";
    case SakuErrorKind::Generic:
        return "";
    }
    return "";
}

class SakuException : public zypp::Exception {
public:
    SakuException(SakuErrorKind kind, const std::string& message)
        : zypp::Exception(message), _kind(kind) {}
    SakuErrorKind kind() const { return _kind; }

private:
    SakuErrorKind _kind;
};

// libzypp returns CheckSum by value but does not export its accessors, so they
// cannot be linked. Naming the members in an explicit instantiation is the
// standard-conforming way around that; if they change, this fails to compile.
template <std::string zypp::CheckSum::*Type, std::string zypp::CheckSum::*Value>
struct ChecksumAccess {
    friend const std::string& checksum_type(const zypp::CheckSum& sum) { return sum.*Type; }
    friend const std::string& checksum_value(const zypp::CheckSum& sum) { return sum.*Value; }
};
// Explicit instantiation lives in saku_zypp.cpp.
const std::string& checksum_type(const zypp::CheckSum& sum);
const std::string& checksum_value(const zypp::CheckSum& sum);

struct ProgressBridge {
    saku_progress_cb callback = nullptr;
    void* userdata = nullptr;
    unsigned install_current = 0;
    unsigned install_total = 0;
    unsigned remove_current = 0;
    unsigned remove_total = 0;
    std::mutex mutex;

    void emit(int kind, const std::string& json) {
        std::lock_guard<std::mutex> lock(mutex);
        if (callback != nullptr) {
            callback(kind, json.c_str(), userdata);
        }
    }
};

struct KeyRingBridge {
    bool auto_import_keys = false;
    bool rejected = false;
    saku_key_cb callback = nullptr;
    void* userdata = nullptr;
    std::mutex mutex;

    zypp::KeyRingReport::KeyTrust answer(const std::string& json, bool allow_temporary) {
        std::lock_guard<std::mutex> lock(mutex);
        if (auto_import_keys) {
            return zypp::KeyRingReport::KEY_TRUST_AND_IMPORT;
        }
        if (callback == nullptr) {
            rejected = true;
            return zypp::KeyRingReport::KEY_DONT_TRUST;
        }
        switch (callback(json.c_str(), userdata)) {
        case 1:
            if (allow_temporary) {
                return zypp::KeyRingReport::KEY_TRUST_TEMPORARILY;
            }
            break;
        case 2:
            return zypp::KeyRingReport::KEY_TRUST_AND_IMPORT;
        default:
            break;
        }
        rejected = true;
        return zypp::KeyRingReport::KEY_DONT_TRUST;
    }

    bool rejection_seen() {
        std::lock_guard<std::mutex> lock(mutex);
        return rejected;
    }
};

struct KeyRingReceiver : public zypp::callback::ReceiveReport<zypp::KeyRingReport> {
    KeyRingBridge* bridge = nullptr;

    zypp::KeyRingReport::KeyTrust askUserToAcceptKey(
        const zypp::PublicKey& key, const zypp::KeyContext& context) override {
        if (bridge == nullptr) {
            return zypp::KeyRingReport::KEY_DONT_TRUST;
        }
        return bridge->answer(key_request_json(key, context, true), true);
    }

    void report(const zypp::callback::UserData& data) override {
        if (data.type() != zypp::ContentType(zypp::KeyRingReport::ACCEPT_PACKAGE_KEY_REQUEST)) {
            return;
        }
        if (!data.hasvalue("PublicKey") || !data.hasvalue("KeyContext")) {
            return;
        }
        const zypp::PublicKey& key = data.get<zypp::PublicKey>("PublicKey");
        const zypp::KeyContext& context = data.get<zypp::KeyContext>("KeyContext");
        const zypp::KeyRingReport::KeyTrust trust =
            bridge != nullptr
                ? bridge->answer(key_request_json(key, context, false), false)
                : zypp::KeyRingReport::KEY_DONT_TRUST;
        data.set("TrustKey", trust == zypp::KeyRingReport::KEY_TRUST_AND_IMPORT);
    }
};

/// Connects the commit preload report. libzypp only runs the parallel
/// download/preload phase when someone is listening on this report.
struct PreloadReceiver
    : public zypp::callback::ReceiveReport<zypp::media::CommitPreloadReport> {
    ProgressBridge* bridge = nullptr;
    int last_value = -1;

    bool progress(int value, const UserData& data) override {
        if (bridge == nullptr) {
            return true;
        }
        if (value == last_value) {
            return true;
        }
        last_value = value;
        double received = 0;
        double total = 0;
        double speed = -1;
        if (data.haskey("bytesReceived")) {
            received = data.get<double>("bytesReceived");
        }
        if (data.haskey("bytesRequired")) {
            total = data.get<double>("bytesRequired");
        }
        if (data.haskey("dbps_current")) {
            speed = data.get<double>("dbps_current");
        }

        auto clamp_bytes = [](double v) -> unsigned long long {
            if (!std::isfinite(v) || v < 0.0) {
                return 0;
            }
            constexpr double max_ull =
                static_cast<double>(std::numeric_limits<unsigned long long>::max());
            if (v >= max_ull) {
                return std::numeric_limits<unsigned long long>::max();
            }
            return static_cast<unsigned long long>(v);
        };

        Writer out;
        out.begin_object();
        out.number_field("percent", value);
        out.number_field("received", clamp_bytes(received));
        out.number_field("total", clamp_bytes(total));
        out.number_field("speed", speed);
        out.end_object();
        bridge->emit(2, out.str());
        return true;
    }

    static std::string downloadName(const zypp::Pathname& localfile,
                                    const UserData& data) {
        std::string name;
        try {
            name = localfile.basename();
        } catch (...) {
        }
        if (name.empty() && data.haskey("Url")) {
            try {
                const std::string url = data.get<zypp::Url>("Url").asString();
                const size_t slash = url.find_last_of('/');
                name = slash == std::string::npos ? url : url.substr(slash + 1);
            } catch (...) {
            }
        }
        if (name.empty()) {
            name = localfile.asString();
        }
        return name;
    }

    void fileStart(const zypp::Pathname& localfile,
                   const UserData& data = UserData()) override {
        if (bridge == nullptr) {
            return;
        }
        last_value = -1;
        Writer out;
        out.begin_object();
        out.string_field("file", downloadName(localfile, data));
        out.end_object();
        bridge->emit(5, out.str());
    }

    void fileDone(const zypp::Pathname& localfile, Error,
                  const UserData& data = UserData()) override {
        if (bridge == nullptr) {
            return;
        }
        Writer out;
        out.begin_object();
        out.string_field("file", downloadName(localfile, data));
        out.end_object();
        bridge->emit(6, out.str());
    }
};

static std::string resolvableName(const zypp::Resolvable::constPtr& resolvable) {
    if (!resolvable) {
        return std::string();
    }
    try {
        return resolvable->name();
    } catch (...) {
        return std::string();
    }
}

/// RPM install/upgrade progress.
struct InstallReceiver
    : public zypp::callback::ReceiveReport<zypp::target::rpm::InstallResolvableReport> {
    ProgressBridge* bridge = nullptr;
    std::string current_name;

    void start(zypp::Resolvable::constPtr resolvable) override {
        if (bridge == nullptr) {
            return;
        }
        bridge->install_current++;
        current_name = resolvableName(resolvable);
        emit(3, 0, true);
    }

    bool progress(int value, zypp::Resolvable::constPtr resolvable) override {
        const std::string name = resolvableName(resolvable);
        if (!name.empty()) {
            current_name = name;
        }
        emit(3, value < 0 ? 0 : static_cast<unsigned>(value), false);
        return true;
    }

    void finish(zypp::Resolvable::constPtr resolvable, Error,
                const std::string&, RpmLevel) override {
        const std::string name = resolvableName(resolvable);
        if (!name.empty()) {
            current_name = name;
        }
        emit(3, 100, true);
    }

private:
    unsigned last_percent = 101;

    void emit(int kind, unsigned percent, bool force) {
        if (bridge == nullptr) {
            return;
        }
        if (!force && percent == last_percent) {
            return;
        }
        last_percent = percent;
        Writer out;
        out.begin_object();
        out.number_field("percent", percent);
        out.number_field("current", bridge->install_current);
        out.number_field("total", bridge->install_total);
        out.string_field("name", current_name);
        out.end_object();
        bridge->emit(kind, out.str());
    }
};

/// RPM removal progress.
struct RemoveReceiver
    : public zypp::callback::ReceiveReport<zypp::target::rpm::RemoveResolvableReport> {
    ProgressBridge* bridge = nullptr;
    std::string current_name;

    void start(zypp::Resolvable::constPtr resolvable) override {
        if (bridge == nullptr) {
            return;
        }
        bridge->remove_current++;
        current_name = resolvableName(resolvable);
        last_percent = 101;
        emit(4, 0, true);
    }

    bool progress(int value, zypp::Resolvable::constPtr resolvable) override {
        const std::string name = resolvableName(resolvable);
        if (!name.empty()) {
            current_name = name;
        }
        emit(4, value < 0 ? 0 : static_cast<unsigned>(value), false);
        return true;
    }

    void finish(zypp::Resolvable::constPtr resolvable, Error,
                const std::string&) override {
        const std::string name = resolvableName(resolvable);
        if (!name.empty()) {
            current_name = name;
        }
        emit(4, 100, true);
    }

private:
    unsigned last_percent = 101;

    void emit(int kind, unsigned percent, bool force) {
        if (bridge == nullptr) {
            return;
        }
        if (!force && percent == last_percent) {
            return;
        }
        last_percent = percent;
        Writer out;
        out.begin_object();
        out.number_field("percent", percent);
        out.number_field("current", bridge->remove_current);
        out.number_field("total", bridge->remove_total);
        out.string_field("name", current_name);
        out.end_object();
        bridge->emit(kind, out.str());
    }
};

inline bool looks_like_url(const std::string& value) {
    const std::string::size_type pos = value.find(':');
    if (pos == std::string::npos) {
        return false;
    }
    const std::string scheme = value.substr(0, pos);
    return zypp::Url::isRegisteredScheme(scheme) || scheme == "obs";
}

inline zypp::Url make_repo_url(const std::string& value) {
    if (value.empty()) {
        throw SakuException(SakuErrorKind::InvalidArgs, "repository URI is empty");
    }
    if (!looks_like_url(value)) {
        zypp::Pathname path;
        if (value[0] == '/') {
            path = value;
        } else {
            char cwd[PATH_MAX];
            if (::getcwd(cwd, sizeof(cwd)) == nullptr) {
                throw SakuException(SakuErrorKind::Generic,
                                    "cannot resolve local repository path: " + value);
            }
            path = std::string(cwd) + "/" + value;
        }
        if (!zypp::PathInfo(path).isExist()) {
            throw SakuException(
                SakuErrorKind::InvalidArgs,
                "specified local path does not exist or is not accessible: " + value);
        }
        return path.absolutename().asDirUrl();
    }
    const zypp::Url url(value);
    if (!url.isValid()) {
        throw SakuException(SakuErrorKind::InvalidArgs,
                            "invalid repository URI: " + value);
    }
    return url;
}

/// Temporary `--plus-repo` repositories, modeled after zypper's
/// RuntimeData::temporary_repos: they stay outside RepoManager (and therefore
/// repos.d), use a private metadata cache directory, and are removed with the
/// context.
struct TemporaryRepoStore {
    zypp::Pathname root;
    std::vector<zypp::RepoInfo> repos;

    ~TemporaryRepoStore() {
        if (!root.asString().empty()) {
            try {
                zypp::filesystem::recursive_rmdir(root);
            } catch (...) {
            }
        }
    }

    void ensure_root() {
        if (!root.asString().empty()) {
            return;
        }
        std::string tmpl = "/var/tmp/saku-plus-repo-XXXXXX";
        std::vector<char> buffer(tmpl.begin(), tmpl.end());
        buffer.push_back('\0');
        char* created = ::mkdtemp(buffer.data());
        if (created == nullptr) {
            throw zypp::Exception("cannot create temporary directory for --plus-repo");
        }
        root = zypp::Pathname(created);
    }

    void add(const std::string& uri, const zypp::RepoManagerOptions& options) {
        ensure_root();
        const zypp::Url url = make_repo_url(uri);
        const std::string alias = "~plus-repo-" + std::to_string(repos.size() + 1);
        zypp::RepoInfo repo;
        repo.addBaseUrl(url);
        repo.setEnabled(true);
        repo.setAutorefresh(true);
        repo.setAlias(alias);
        repo.setName(url.asString());
        repo.setMetadataPath(root / alias / "%AUTO%");
        repo.setPackagesPath(options.repoPackagesCachePath / "@System");
        repos.push_back(repo);
    }
};

/// Solvables of a repository before its metadata was refreshed, used to count
/// which packages changed in the new metadata.
struct RefreshBaseline {
    bool had_cache = false;
    std::set<std::string> solvables;
};

} // namespace saku_detail

struct saku_ctx {
    std::string root;
    zypp::ZYpp::Ptr zypp;
    std::unique_ptr<zypp::RepoManager> repo_manager;
    saku_detail::ProgressBridge progress;
    saku_detail::KeyRingBridge key_bridge;
    saku_detail::KeyRingReceiver key_receiver;
    saku_detail::PreloadReceiver preload_receiver;
    saku_detail::InstallReceiver install_receiver;
    saku_detail::RemoveReceiver remove_receiver;
    bool pool_loaded = false;
    bool target_initialized = false;
    bool target_loaded = false;
    bool has_repo_filter = false;
    bool disable_repositories = false;
    bool no_cd = false;
    bool no_remote = false;
    bool disable_system_resolvables = false;
    bool ignore_unknown = false;
    bool plus_content_applied = false;
    std::set<std::string> active_repos;
    std::set<std::string> skipped_repos;
    std::vector<std::string> plus_content;
    std::set<std::string> plus_content_enabled;
    std::unique_ptr<zypp::RepoManagerOptions> repo_options;
    saku_detail::TemporaryRepoStore temporary_repos;
    std::map<std::string, saku_detail::RefreshBaseline> refresh_baselines;

    /// Locks file inside the announced system root. `ZConfig::locksFile()`
    /// stays at the absolute default, so `--root` must be threaded through
    /// explicitly.
    zypp::Pathname locks_file() const {
        return zypp::Pathname(root) / "etc/zypp/locks";
    }

    std::string pending_plan_id;
    bool pending_oldpackage = false;
    bool pending_replace_files = false;
    zypp::sat::Transaction pending_transaction;
    /// Source packages requested without build dependencies; libzypp's
    /// resolver deliberately skips source packages there, so they are
    /// installed via ZYpp::installSrcPackage after the transaction commit.
    std::vector<zypp::SrcPackage::constPtr> pending_source_packages;
    unsigned long pending_download_bytes = 0;
    long long pending_install_bytes = 0;
    unsigned long next_plan = 1;

    /// Temporary plaindir repository backing local .rpm files given on the
    /// command line (e.g. `saku install ./pkg.rpm`). The staging directory
    /// holds hardlink/copies of the requested files and doubles as the
    /// repository's metadata cache, so the whole repository dies with it.
    struct LocalRpmStaging {
        std::string alias;
        zypp::Pathname dir;
        ~LocalRpmStaging() {
            if (!dir.empty()) {
                try {
                    zypp::filesystem::recursive_rmdir(dir);
                } catch (...) {
                }
            }
        }
    } local_rpm;
};

namespace saku_detail {

inline std::string json_object_with_string(std::string_view key,
                                    std::string_view value) {
    Writer out;
    out.begin_object();
    out.string_field(key, value);
    out.end_object();
    return out.take();
}

template <typename T>
std::string json_object_with_number(std::string_view key, T value) {
    Writer out;
    out.begin_object();
    out.number_field(key, value);
    out.end_object();
    return out.take();
}

inline std::string json_object_with_raw(std::string_view key,
                                 std::string_view raw_value) {
    Writer out;
    out.begin_object();
    out.raw_field(key, raw_value);
    out.end_object();
    return out.take();
}

inline void timing(const char* label, Clock::time_point start) {
    if (std::getenv("SAKU_TIMING") == nullptr) {
        return;
    }
    const auto elapsed =
        std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now() - start).count();
    std::fprintf(stderr, "[saku timing] %s: %lld ms\n", label,
                 static_cast<long long>(elapsed));
}

inline void clear_error(char** error_out) {
    if (error_out != nullptr) {
        *error_out = nullptr;
    }
}

inline void set_error(char** error_out, const std::string& message) {
    if (error_out == nullptr) {
        return;
    }

    const size_t size = message.size() + 1;
    char* buffer = static_cast<char*>(std::malloc(size));
    if (buffer == nullptr) {
        *error_out = nullptr;
        return;
    }

    std::memcpy(buffer, message.c_str(), size);
    *error_out = buffer;
}

inline void set_error(char** error_out, SakuErrorKind kind, const std::string& message) {
    set_error(error_out, std::string(error_prefix(kind)) + message);
}

inline char* dup_string(const std::string& value) {
    char* buffer = static_cast<char*>(std::malloc(value.size() + 1));
    if (buffer == nullptr) {
        return nullptr;
    }
    std::memcpy(buffer, value.c_str(), value.size() + 1);
    return buffer;
}

inline saku_ctx& require_ctx(saku_ctx* ctx) {
    if (ctx == nullptr) {
        throw SakuException(SakuErrorKind::InvalidArgs,
                            "context must not be null");
    }
    return *ctx;
}

inline void require_array_not_null(const char* const* items, size_t count,
                            const char* name) {
    if (count > 0 && items == nullptr) {
        throw SakuException(SakuErrorKind::InvalidArgs,
                            std::string(name) + " must not be null");
    }
}

template <typename Fn>
char* guarded(char** error_out, Fn&& fn) {
    clear_error(error_out);
    try {
        std::string value = fn();
        char* result = dup_string(value);
        if (result == nullptr) {
            set_error(error_out, "out of memory");
        }
        return result;
    } catch (const SakuException& e) {
        set_error(error_out, e.kind(), e.asUserString());
        return nullptr;
    } catch (const zypp::repo::RepoAlreadyExistsException& e) {
        set_error(error_out, SakuErrorKind::AlreadyExists, e.asUserString());
        return nullptr;
    } catch (const zypp::repo::ServiceAlreadyExistsException& e) {
        set_error(error_out, SakuErrorKind::AlreadyExists, e.asUserString());
        return nullptr;
    } catch (const zypp::repo::RepoInvalidAliasException& e) {
        set_error(error_out, SakuErrorKind::InvalidArgs, e.asUserString());
        return nullptr;
    } catch (const zypp::repo::RepoNoAliasException& e) {
        set_error(error_out, SakuErrorKind::InvalidArgs, e.asUserString());
        return nullptr;
    } catch (const zypp::repo::ServiceInvalidAliasException& e) {
        set_error(error_out, SakuErrorKind::InvalidArgs, e.asUserString());
        return nullptr;
    } catch (const zypp::repo::ServiceNoUrlException& e) {
        set_error(error_out, SakuErrorKind::InvalidArgs, e.asUserString());
        return nullptr;
    } catch (const zypp::repo::RepoNoPermissionException& e) {
        set_error(error_out, SakuErrorKind::Privileges, e.asUserString());
        return nullptr;
    } catch (const zypp::repo::RepoNotFoundException& e) {
        set_error(error_out, SakuErrorKind::RepoNotFound, e.asUserString());
        return nullptr;
    } catch (const zypp::Exception& e) {
        set_error(error_out, SakuErrorKind::Zypp, e.asUserString());
        return nullptr;
    } catch (const std::exception& e) {
        set_error(error_out, e.what());
        return nullptr;
    } catch (...) {
        set_error(error_out, "unknown libzypp bridge error");
        return nullptr;
    }
}


using IdentId = zypp::IdString::IdType;
using PackageEntry = std::pair<std::string, std::string>;

bool available_before(const zypp::sat::Solvable& lhs, bool lblack,
                      const zypp::sat::Solvable& rhs, bool rblack);
bool installed_before(const zypp::sat::Solvable& lhs,
                      const zypp::sat::Solvable& rhs);
bool arch_compatible(const zypp::Arch& lhs, const zypp::Arch& rhs);
bool fast_blacklisted(const zypp::sat::Solvable& solv);

struct FastPackageEntry {
    std::string name;
    zypp::sat::Solvable installed;
    zypp::sat::Solvable available_best;
    zypp::sat::Solvable preferred;
    zypp::sat::Solvable same_arch;
    zypp::sat::Solvable highest_available;
    zypp::sat::Solvable candidate;
    bool available_best_black = false;
    bool preferred_black = false;
    bool same_arch_black = false;
    bool candidate_black = false;

    void add_installed(const zypp::sat::Solvable& solv) {
        if (!installed || installed_before(solv, installed)) {
            installed = solv;
        }
    }

    void add_available(const zypp::sat::Solvable& solv, bool allow_vendor_change,
                       bool need_candidates) {
        const bool black = fast_blacklisted(solv);
        if (!available_best
            || available_before(solv, black, available_best, available_best_black)) {
            available_best = solv;
            available_best_black = black;
        }
        if (!black
            && (!highest_available
                || solv.edition() > highest_available.edition())) {
            highest_available = solv;
        }
        if (!need_candidates || !installed) {
            return;
        }
        if (!arch_compatible(installed.arch(), solv.arch())) {
            return;
        }
        if (!same_arch
            || available_before(solv, black, same_arch, same_arch_black)) {
            same_arch = solv;
            same_arch_black = black;
        }
        if (!allow_vendor_change
            && zypp::VendorAttr::instance().equivalent(installed, solv)) {
            if (!preferred
                || available_before(solv, black, preferred, preferred_black)) {
                preferred = solv;
                preferred_black = black;
            }
        }
    }

    void finish(bool allow_vendor_change) {
        if (!available_best) {
            candidate = zypp::sat::Solvable();
            candidate_black = false;
            return;
        }
        if (!installed) {
            candidate = available_best;
            candidate_black = available_best_black;
            return;
        }
        if (!allow_vendor_change && preferred) {
            candidate = preferred;
            candidate_black = preferred_black;
        } else if (same_arch) {
            candidate = same_arch;
            candidate_black = same_arch_black;
        } else {
            candidate = available_best;
            candidate_black = available_best_black;
        }
    }

    zypp::sat::Solvable update_candidate(bool allow_vendor_change) const {
        if (!installed || !candidate || candidate_black) {
            return zypp::sat::Solvable();
        }
        if (!allow_vendor_change
            && !zypp::VendorAttr::instance().equivalent(installed, candidate)) {
            return zypp::sat::Solvable();
        }
        if (!arch_compatible(installed.arch(), candidate.arch())) {
            return zypp::sat::Solvable();
        }
        if (candidate.edition() <= installed.edition()) {
            return zypp::sat::Solvable();
        }
        return candidate;
    }
};

using FastCatalog =
    std::unordered_map<IdentId, FastPackageEntry>;


// Cross-unit helpers implemented in saku_zypp.cpp.
std::string safe_repo_alias(const zypp::sat::Solvable& solv);
bool repo_selected(const saku_ctx& ctx, const std::string& alias);
const std::set<std::string>* repo_filter_for(const saku_ctx& ctx);
std::string service_json(const zypp::ServiceInfo& info,
                         unsigned priority = zypp::RepoInfo::defaultPriority());
zypp::ResKind parse_kind(const std::string& kind);
void ensure_zypp(saku_ctx& ctx);
zypp::RepoManager& repo_manager(saku_ctx& ctx);
void load_repository_pool(saku_ctx& ctx, bool read_only = false, bool fast = false);
void load_system_only(saku_ctx& ctx);
std::string package_entry_json(const std::string& name, const zypp::ResKind& kind,
                               const zypp::sat::Solvable& selected,
                               const zypp::sat::Solvable& installed);
FastCatalog build_catalog(const zypp::ResKind& kind,
                          const std::unordered_set<IdentId>* filter = nullptr,
                          bool include_installed = true);
void write_entries_object(Writer& out, std::string_view key,
                          std::vector<PackageEntry> entries);
std::string packages_json(std::vector<PackageEntry> entries);

} // namespace saku_detail

#endif /* SAKU_ZYPP_BRIDGE_INTERNAL_H */
