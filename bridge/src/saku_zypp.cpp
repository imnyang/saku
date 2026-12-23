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

/*
 * Rust <-> libzypp bridge.
 *
 * All libzypp C++ types stay inside this file. Requests arrive as typed C
 * arguments; responses are JSON documents. Responses are assembled with the
 * small internal writer in json_writer.h because they are small and the
 * bridge should not grow a JSON dependency.
 */

// Exported by libzypp, but its header is not installed.
namespace zypp::zypp_readonly_hack {
void IWantIt();
}

namespace {
std::string key_request_json(const zypp::PublicKey& key,
                             const zypp::KeyContext& context,
                             bool allow_temporary);
}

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

const char* error_prefix(SakuErrorKind kind) {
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
template struct ChecksumAccess<&zypp::CheckSum::_type, &zypp::CheckSum::_checksum>;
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

bool looks_like_url(const std::string& value) {
    const std::string::size_type pos = value.find(':');
    if (pos == std::string::npos) {
        return false;
    }
    const std::string scheme = value.substr(0, pos);
    return zypp::Url::isRegisteredScheme(scheme) || scheme == "obs";
}

zypp::Url make_repo_url(const std::string& value) {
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

namespace {

using Clock = std::chrono::steady_clock;
using saku_detail::SakuErrorKind;
using saku_detail::SakuException;
using saku_detail::error_prefix;
using saku_json::Writer;

std::string json_object_with_string(std::string_view key,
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

std::string json_object_with_raw(std::string_view key,
                                 std::string_view raw_value) {
    Writer out;
    out.begin_object();
    out.raw_field(key, raw_value);
    out.end_object();
    return out.take();
}

void timing(const char* label, Clock::time_point start) {
    if (std::getenv("SAKU_TIMING") == nullptr) {
        return;
    }
    const auto elapsed =
        std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now() - start).count();
    std::fprintf(stderr, "[saku timing] %s: %lld ms\n", label,
                 static_cast<long long>(elapsed));
}

void clear_error(char** error_out) {
    if (error_out != nullptr) {
        *error_out = nullptr;
    }
}

void set_error(char** error_out, const std::string& message) {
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

void set_error(char** error_out, SakuErrorKind kind, const std::string& message) {
    set_error(error_out, std::string(error_prefix(kind)) + message);
}

char* dup_string(const std::string& value) {
    char* buffer = static_cast<char*>(std::malloc(value.size() + 1));
    if (buffer == nullptr) {
        return nullptr;
    }
    std::memcpy(buffer, value.c_str(), value.size() + 1);
    return buffer;
}

saku_ctx& require_ctx(saku_ctx* ctx) {
    if (ctx == nullptr) {
        throw SakuException(SakuErrorKind::InvalidArgs,
                            "context must not be null");
    }
    return *ctx;
}

void require_array_not_null(const char* const* items, size_t count,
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

std::string safe_repo_url(const zypp::RepoInfo& info) {
    try {
        return info.url().asString();
    } catch (...) {
        return std::string();
    }
}

std::string key_request_json(const zypp::PublicKey& key,
                             const zypp::KeyContext& context,
                             bool allow_temporary) {
    Writer out;
    out.begin_object();
    out.string_field("id", key.id());
    out.string_field("name", key.name());
    out.string_field("fingerprint", key.fingerprint());
    out.string_field("algorithm", key.algoName());
    out.string_field("created", key.created().asString());
    out.string_field("expires", key.expiresAsString());
    out.boolean_field("expired", key.expired());
    out.string_field("rpm_name", key.rpmName());
    out.key("repo");
    if (context.empty()) {
        out.null();
    } else {
        const zypp::RepoInfo info = context.repoInfo();
        out.begin_object();
        out.string_field("alias", info.alias());
        out.string_field("name", info.name());
        out.string_field("url", safe_repo_url(info));
        out.end_object();
    }
    out.boolean_field("allow_temporary", allow_temporary);
    out.end_object();
    return out.take();
}

std::string safe_repo_gpgkey(const zypp::RepoInfo& info) {
    try {
        const zypp::RepoInfo::url_set urls = info.rawGpgKeyUrls();
        if (!urls.empty()) {
            return urls.begin()->asString();
        }
    } catch (...) {
    }
    return std::string();
}

std::string safe_repo_alias(const zypp::sat::Solvable& solv) {
    try {
        return solv.repository().alias();
    } catch (...) {
        return solv.isSystem() ? "@System" : std::string();
    }
}

bool repo_selected(const saku_ctx& ctx, const std::string& alias) {
    if (ctx.skipped_repos.count(alias) != 0) {
        return false;
    }
    return !ctx.has_repo_filter || ctx.active_repos.count(alias) != 0;
}

const std::set<std::string>* repo_filter_for(const saku_ctx& ctx) {
    return ctx.has_repo_filter ? &ctx.active_repos : nullptr;
}

std::string repo_json(const zypp::RepoInfo& info, bool enabled_override = false) {
    const std::string gpgkey = safe_repo_gpgkey(info);
    const std::string service = info.service();
    Writer out;
    out.begin_object();
    out.string_field("alias", info.alias());
    out.string_field("name", info.name());
    out.string_field("url", safe_repo_url(info));
    out.boolean_field("enabled", info.enabled() || enabled_override);
    out.boolean_field("gpg_check", info.gpgCheck());
    out.key("gpgkey");
    if (gpgkey.empty()) {
        out.null();
    } else {
        out.string(gpgkey);
    }
    out.number_field("priority", info.priority());
    out.boolean_field("autorefresh", info.autorefresh());
    out.boolean_field("keeppackages", info.keepPackages());
    out.key("service");
    if (service.empty()) {
        out.null();
    } else {
        out.string(service);
    }
    out.end_object();
    return out.take();
}

std::string service_json(const zypp::ServiceInfo& info,
                         unsigned priority = zypp::RepoInfo::defaultPriority()) {
    std::string url;
    try {
        url = info.url().asString();
    } catch (...) {
    }
    std::string type;
    try {
        type = info.type().asString();
    } catch (...) {
    }
    Writer out;
    out.begin_object();
    out.string_field("alias", info.alias());
    out.string_field("name", info.name());
    out.string_field("url", url);
    out.boolean_field("enabled", info.enabled());
    out.boolean_field("autorefresh", info.autorefresh());
    out.string_field("type", type);
    out.number_field("priority", priority);
    out.key("repos_to_enable");
    out.begin_array();
    for (auto it = info.reposToEnableBegin(); it != info.reposToEnableEnd(); ++it) {
        out.string(std::string(*it));
    }
    out.end_array();
    out.key("repos_to_disable");
    out.begin_array();
    for (auto it = info.reposToDisableBegin(); it != info.reposToDisableEnd(); ++it) {
        out.string(std::string(*it));
    }
    out.end_array();
    out.end_object();
    return out.take();
}

using IdentId = zypp::IdString::IdType;

/// Mirrors ui::SelectableTraits::AVOrder: true when `lhs` is the better
/// available candidate (comes first in libzypp's ordering).
bool available_before(const zypp::sat::Solvable& lhs, bool lblack,
                      const zypp::sat::Solvable& rhs, bool rblack) {
    if (lblack != rblack) {
        return !lblack;
    }
    int lprio = lhs.repository().satInternalPriority();
    int rprio = rhs.repository().satInternalPriority();
    if (lprio != rprio) {
        return lprio > rprio;
    }
    const zypp::Arch larch = lhs.arch();
    const zypp::Arch rarch = rhs.arch();
    if (larch != zypp::Arch_noarch && rarch != zypp::Arch_noarch) {
        const int res = larch.compare(rarch);
        if (res != 0) {
            return res > 0;
        }
    }
    int res = lhs.edition().compare(rhs.edition());
    if (res != 0) {
        return res > 0;
    }
    const zypp::Date lbuild = lhs.buildtime();
    const zypp::Date rbuild = rhs.buildtime();
    if (lbuild != rbuild) {
        return lbuild > rbuild;
    }
    lprio = lhs.repository().satInternalSubPriority();
    rprio = rhs.repository().satInternalSubPriority();
    if (lprio != rprio) {
        return lprio > rprio;
    }
    return lhs.id() < rhs.id();
}

/// Mirrors ui::SelectableTraits::IOrder.
bool installed_before(const zypp::sat::Solvable& lhs,
                      const zypp::sat::Solvable& rhs) {
    int res = lhs.arch().compare(rhs.arch());
    if (res != 0) {
        return res > 0;
    }
    res = lhs.edition().compare(rhs.edition());
    if (res != 0) {
        return res > 0;
    }
    const zypp::Date ltime = lhs.installtime();
    const zypp::Date rtime = rhs.installtime();
    if (ltime != rtime) {
        return ltime > rtime;
    }
    return lhs.id() < rhs.id();
}

bool arch_compatible(const zypp::Arch& lhs, const zypp::Arch& rhs) {
    return lhs == rhs || lhs == zypp::Arch_noarch || rhs == zypp::Arch_noarch;
}

bool fast_blacklisted(const zypp::sat::Solvable& solv) {
    if (solv.isKind(zypp::ResKind::package)) {
        const zypp::Capabilities deps = solv.dep_provides();
        return deps.matches(zypp::Capability(zypp::sat::Solvable::retractedToken.id()))
            || deps.matches(zypp::Capability(zypp::sat::Solvable::ptfMasterToken.id()))
            || deps.matches(zypp::Capability(zypp::sat::Solvable::ptfPackageToken.id()));
    }
    if (solv.isKind(zypp::ResKind::patch)) {
        try {
            return solv.lookupStrAttribute(zypp::sat::SolvAttr::updateStatus)
                == "retracted";
        } catch (...) {
            return false;
        }
    }
    return false;
}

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

/// Solvables already returned by a name query, split so the system repo can be
/// fed to FastPackageEntry before available candidates (see build_catalog).
struct MatchedSolvables {
    std::vector<zypp::sat::Solvable> installed;
    std::vector<zypp::sat::Solvable> available;

    void add(const zypp::sat::Solvable& solv) {
        if (solv.isSystem()) {
            installed.push_back(solv);
        } else {
            available.push_back(solv);
        }
    }

    void append(const MatchedSolvables& other) {
        installed.insert(installed.end(), other.installed.begin(),
                         other.installed.end());
        available.insert(available.end(), other.available.begin(),
                         other.available.end());
    }

    bool empty() const { return installed.empty() && available.empty(); }
};

/// Build the same catalog as build_catalog() from an already known set of
/// matching solvables. This is only equivalent to filtering by ident when the
/// query matched an attribute shared by every solvable of an ident (such as
/// name): then all versions of a matched ident are present in the result and
/// no full pool scan is needed.
FastCatalog build_catalog_from_matched(const zypp::ResKind& kind,
                                       const MatchedSolvables& matched,
                                       bool need_candidates = true) {
    FastCatalog catalog;
    catalog.reserve(matched.installed.size() + matched.available.size());
    const bool allow_vendor_change =
        zypp::ZConfig::instance().solver_allowVendorChange();

    for (const auto& solv : matched.installed) {
        if (!solv || !solv.isKind(kind)) {
            continue;
        }
        const IdentId ident = solv.ident().id();
        auto [it, inserted] = catalog.try_emplace(ident);
        FastPackageEntry& entry = it->second;
        if (inserted) {
            entry.name = solv.name();
        }
        entry.add_installed(solv);
    }
    for (const auto& solv : matched.available) {
        if (!solv || solv.isSystem() || !solv.isKind(kind)) {
            continue;
        }
        const IdentId ident = solv.ident().id();
        auto [it, inserted] = catalog.try_emplace(ident);
        FastPackageEntry& entry = it->second;
        if (inserted) {
            entry.name = solv.name();
        }
        entry.add_available(solv, allow_vendor_change, need_candidates);
    }
    for (auto& [ident, entry] : catalog) {
        (void)ident;
        entry.finish(allow_vendor_change);
    }
    return catalog;
}

FastCatalog build_catalog(const zypp::ResKind& kind,
                          const std::unordered_set<IdentId>* only_idents = nullptr,
                          bool need_candidates = true) {
    FastCatalog catalog;
    if (only_idents != nullptr) {
        catalog.reserve(only_idents->size());
    }
    const bool allow_vendor_change =
        zypp::ZConfig::instance().solver_allowVendorChange();

    // Add the installed items first so available candidates can immediately
    // apply the same arch/vendor preference as Selectable::defaultCandidate.
    const zypp::Repository system =
        zypp::sat::Pool::instance().findSystemRepo();
    if (system) {
        for (const auto& solv : system.solvables()) {
            if (!solv) {
                continue;
            }
            const IdentId ident = solv.ident().id();
            if (only_idents != nullptr
                && only_idents->find(ident) == only_idents->end()) {
                continue;
            }
            if (!solv.isKind(kind)) {
                continue;
            }
            auto [it, inserted] = catalog.try_emplace(ident);
            FastPackageEntry& entry = it->second;
            if (inserted) {
                entry.name = solv.name();
            }
            entry.add_installed(solv);
        }
    }

    for (const auto& solv : zypp::sat::Pool::instance().solvables()) {
        if (!solv) {
            continue;
        }
        const IdentId ident = solv.ident().id();
        if (only_idents != nullptr
            && only_idents->find(ident) == only_idents->end()) {
            continue;
        }
        if (solv.isSystem() || !solv.isKind(kind)) {
            continue;
        }
        auto [it, inserted] = catalog.try_emplace(ident);
        FastPackageEntry& entry = it->second;
        if (inserted) {
            entry.name = solv.name();
        }
        entry.add_available(solv, allow_vendor_change, need_candidates);
    }
    for (auto& [ident, entry] : catalog) {
        (void)ident;
        entry.finish(allow_vendor_change);
    }
    return catalog;
}

void write_package_json(Writer& out, const std::string& name,
                        const zypp::ResKind& kind,
                        const zypp::sat::Solvable& selected,
                        const zypp::sat::Solvable& installed) {
    std::string summary;
    try {
        summary = selected.lookupStrAttribute(zypp::sat::SolvAttr::summary);
    } catch (...) {
    }

    out.begin_object();
    out.string_field("name", name);
    out.string_field("version", selected.edition().asString());
    out.key("installed_version");
    if (installed) {
        out.string(installed.edition().asString());
    } else {
        out.null();
    }
    out.string_field("arch", selected.arch().asString());
    out.string_field("repo", safe_repo_alias(selected));
    out.string_field("summary", summary);
    out.string_field("kind", kind.asString());
    out.end_object();
}

std::string package_entry_json(const std::string& name, const zypp::ResKind& kind,
                               const zypp::sat::Solvable& selected,
                               const zypp::sat::Solvable& installed) {
    Writer out(160);
    write_package_json(out, name, kind, selected, installed);
    return out.take();
}

struct PackageJsonRef {
    const std::string* name;
    zypp::sat::Solvable selected;
    zypp::sat::Solvable installed;
};

std::string packages_json_refs(const zypp::ResKind& kind,
                               std::vector<PackageJsonRef>& refs) {
    if (refs.size() > 1) {
        std::sort(refs.begin(), refs.end(),
                  [](const PackageJsonRef& lhs, const PackageJsonRef& rhs) {
                      return *lhs.name < *rhs.name;
                  });
    }
    Writer out(refs.size() * 160 + 16);
    out.begin_object();
    out.key("packages");
    out.begin_array();
    for (const auto& ref : refs) {
        write_package_json(out, *ref.name, kind, ref.selected, ref.installed);
    }
    out.end_array();
    out.end_object();
    return out.take();
}

bool exact_ident(const zypp::ResKind& kind, const std::string& name,
                 IdentId& out, MatchedSolvables* matched = nullptr) {
    zypp::PoolQuery query;
    query.addKind(kind);
    query.setMatchExact();
    query.setCaseSensitive(true);
    query.addAttribute(zypp::sat::SolvAttr::name, name);
    bool found = false;
    for (const auto& solv : query) {
        if (!solv || !solv.isKind(kind)) {
            continue;
        }
        const IdentId ident = solv.ident().id();
        if (!found) {
            out = ident;
            found = true;
        }
        // Same kind+name implies the same ident, and name queries return all
        // versions of that ident. Ignore any unexpected other ident, matching
        // the previous "use the first match's ident" behaviour.
        if (matched != nullptr && ident == out) {
            matched->add(solv);
        }
    }
    return found;
}

std::vector<IdentId> unique_idents(const zypp::PoolQuery& query,
                                   const zypp::ResKind& kind,
                                   MatchedSolvables* matched = nullptr) {
    std::vector<IdentId> idents;
    std::unordered_set<IdentId> seen;
    for (const auto& solv : query) {
        if (!solv || !solv.isKind(kind)) {
            continue;
        }
        if (matched != nullptr) {
            matched->add(solv);
        }
        const IdentId ident = solv.ident().id();
        if (seen.insert(ident).second) {
            idents.push_back(ident);
        }
    }
    return idents;
}

std::vector<IdentId> provided_idents(const zypp::ResKind& kind,
                                     const std::string& capability_text) {
    zypp::Capability capability(capability_text);
    if (!capability) {
        return {};
    }
    zypp::PoolQuery query;
    query.addKind(kind);
    query.setMatchExact();
    query.addDependency(zypp::sat::SolvAttr::dep_provides, capability);
    return unique_idents(query, kind);
}

std::unordered_set<IdentId> idents_from_pool(const zypp::ResKind& kind,
                                             bool installed) {
    std::unordered_set<IdentId> idents;
    for (const auto& solv : zypp::sat::Pool::instance().solvables()) {
        if (!solv || !solv.isKind(kind) || solv.isSystem() != installed) {
            continue;
        }
        idents.insert(solv.ident().id());
    }
    return idents;
}

using PackageEntry = std::pair<std::string, std::string>;

zypp::ResKind parse_kind(const std::string& kind) {
    if (kind == "patch") {
        return zypp::ResKind::patch;
    }
    if (kind == "pattern") {
        return zypp::ResKind::pattern;
    }
    if (kind == "product") {
        return zypp::ResKind::product;
    }
    return zypp::ResKind::package;
}

/// Lightweight stand-in for ui::Selectable covering one kind+name.
///
/// ui::Selectable::get() builds a ResPoolProxy for the whole pool, which takes
/// tens of milliseconds. This type gathers only the PoolItems of a single
/// ident on demand and implements the parts of Selectable's behaviour the
/// bridge needs.
struct Selection {
    zypp::ResKind kind = zypp::ResKind::package;
    std::string name;
    std::vector<zypp::PoolItem> installed;
    std::vector<zypp::PoolItem> available;
    zypp::PoolItem chosen_candidate;
    bool exists = false;

    static Selection find(const zypp::ResKind& kind, const std::string& name) {
        Selection sel;
        sel.kind = kind;
        sel.name = name;
        zypp::PoolQuery query;
        query.addKind(kind);
        query.setMatchExact();
        query.setCaseSensitive(true);
        query.addAttribute(zypp::sat::SolvAttr::name, name);
        for (const auto& solv : query) {
            if (!solv || !solv.isKind(kind)) {
                continue;
            }
            zypp::PoolItem item(solv);
            if (!item) {
                continue;
            }
            sel.exists = true;
            if (item.status().isInstalled()) {
                sel.installed.push_back(item);
            } else {
                sel.available.push_back(item);
            }
        }
        sel.sort_items();
        return sel;
    }

    void add_item(const zypp::PoolItem& item) {
        if (!item) {
            return;
        }
        exists = true;
        if (item.status().isInstalled()) {
            installed.push_back(item);
        } else {
            available.push_back(item);
        }
    }

    void sort_items() {
        if (installed.size() > 1) {
            std::sort(installed.begin(), installed.end(),
                      [](const zypp::PoolItem& lhs, const zypp::PoolItem& rhs) {
                          return installed_before(lhs.satSolvable(), rhs.satSolvable());
                      });
        }
        sort_available_items(available);
    }

    static void sort_available_items(std::vector<zypp::PoolItem>& available) {
        if (available.size() <= 1) {
            return;
        }
        struct Entry {
            zypp::PoolItem item;
            bool black;
        };
        std::vector<Entry> entries;
        entries.reserve(available.size());
        for (const auto& item : available) {
            entries.push_back({item, fast_blacklisted(item.satSolvable())});
        }
        std::sort(entries.begin(), entries.end(),
                  [](const Entry& lhs, const Entry& rhs) {
                      return available_before(lhs.item.satSolvable(), lhs.black,
                                              rhs.item.satSolvable(), rhs.black);
                  });
        for (size_t i = 0; i < entries.size(); ++i) {
            available[i] = entries[i].item;
        }
    }

    zypp::PoolItem installed_obj() const {
        for (const auto& item : installed) {
            if (item.status().transacts()) {
                return item;
            }
        }
        return installed.empty() ? zypp::PoolItem() : installed.front();
    }

    zypp::PoolItem transacting_candidate() const {
        for (const auto& item : available) {
            if (item.status().transacts()) {
                return item;
            }
        }
        return zypp::PoolItem();
    }

    bool allow_vendor_change() const {
        return zypp::ResPool::instance().resolver().allowVendorChange();
    }

    zypp::PoolItem default_candidate() const {
        if (!installed.empty()) {
            const bool allow = allow_vendor_change();
            for (const auto& ipi : installed) {
                zypp::PoolItem same_arch;
                for (const auto& api : available) {
                    if (!arch_compatible(ipi.satSolvable().arch(),
                                         api.satSolvable().arch())) {
                        continue;
                    }
                    if (!allow) {
                        if (zypp::VendorAttr::instance().equivalent(
                                ipi.satSolvable(), api.satSolvable())) {
                            return api;
                        }
                        if (!same_arch) {
                            same_arch = api;
                        }
                    } else {
                        return api;
                    }
                }
                if (same_arch) {
                    return same_arch;
                }
            }
        }
        return available.empty() ? zypp::PoolItem() : available.front();
    }

    zypp::PoolItem candidate_obj() const {
        zypp::PoolItem ret = transacting_candidate();
        if (!ret) {
            ret = chosen_candidate ? chosen_candidate : default_candidate();
        }
        return ret;
    }

    zypp::PoolItem update_candidate_obj() const {
        const zypp::PoolItem default_cand = default_candidate();
        if (!default_cand
            || fast_blacklisted(default_cand.satSolvable())) {
            return zypp::PoolItem();
        }
        if (installed.empty()) {
            return default_cand;
        }
        const zypp::PoolItem inst = installed_obj();
        if (!inst) {
            return default_cand;
        }
        if (!(allow_vendor_change()
              || zypp::VendorAttr::instance().equivalent(
                  default_cand.satSolvable(), inst.satSolvable()))) {
            return zypp::PoolItem();
        }
        if (!arch_compatible(default_cand.satSolvable().arch(),
                             inst.satSolvable().arch())) {
            return zypp::PoolItem();
        }
        if (default_cand->edition() <= inst->edition()) {
            return zypp::PoolItem();
        }
        return default_cand;
    }

    bool identical_installed(const zypp::PoolItem& item) const {
        for (const auto& inst : installed) {
            if (inst == item || inst.satSolvable().identical(item.satSolvable())) {
                return true;
            }
        }
        return false;
    }

    bool has_locks() const {
        for (const auto& item : available) {
            if (item.status().isLocked()) {
                return true;
            }
        }
        for (const auto& item : installed) {
            if (item.status().isLocked()) {
                return true;
            }
        }
        return false;
    }

    void unlock_candidates(zypp::ResStatus::TransactByValue causer) {
        for (auto& item : available) {
            item.status().setTransact(false, causer);
            item.status().setLock(false, causer);
        }
    }

    void set_install_status(const zypp::PoolItem& cand,
                            zypp::ResStatus::TransactByValue causer) {
        if (!cand) {
            return;
        }
        if (!installed.empty()) {
            for (auto& inst : installed) {
                inst.status().setTransact(false, causer);
                inst.status().setLock(false, causer);
                if (!cand.satSolvable().multiversionInstall()) {
                    inst.status().setTransact(true, zypp::ResStatus::SOLVER);
                }
            }
        }
        unlock_candidates(causer);
        cand.status().setTransact(true, causer);
    }

    zypp::PoolItem set_candidate(const zypp::PoolItem& new_candidate,
                                 zypp::ResStatus::TransactByValue causer) {
        zypp::PoolItem new_cand;
        for (const auto& item : available) {
            if (item == new_candidate) {
                new_cand = item;
                break;
            }
        }
        if (new_cand) {
            const zypp::PoolItem trans = transacting_candidate();
            if (trans && trans != new_cand) {
                if (trans.status().maySetTransact(false, causer)
                    && new_cand.status().maySetTransact(true, causer)) {
                    trans.status().setTransact(false, causer);
                    new_cand.status().setTransact(true, causer);
                } else {
                    return zypp::PoolItem();
                }
            }
        }
        chosen_candidate = new_cand;
        return chosen_candidate;
    }

    bool set_on_system(const zypp::PoolItem& new_candidate,
                       zypp::ResStatus::TransactByValue causer) {
        if (!new_candidate) {
            return false;
        }
        if (identical_installed(new_candidate)) {
            for (auto& inst : installed) {
                inst.status().setTransact(false, causer);
                inst.status().setLock(false, causer);
            }
            unlock_candidates(causer);
            return true;
        }
        if (!set_candidate(new_candidate, causer)) {
            return false;
        }
        zypp::PoolItem cand = candidate_obj();
        if (!cand) {
            return false;
        }
        set_install_status(cand, causer);
        return true;
    }

    bool is_satisfied() const {
        const zypp::PoolItem cand = candidate_obj();
        return cand && cand.status().isSatisfied();
    }

    bool is_broken() const {
        const zypp::PoolItem cand = candidate_obj();
        return cand && cand.status().isBroken();
    }

    bool is_relevant() const {
        const zypp::PoolItem cand = candidate_obj();
        return cand && !cand.status().isNonRelevant();
    }

    bool all_installed_locked() const {
        if (installed.empty()) {
            return false;
        }
        for (const auto& item : installed) {
            if (!item.status().isLocked()) {
                return false;
            }
        }
        return true;
    }

    bool all_candidates_locked() const {
        if (available.empty()) {
            return false;
        }
        for (const auto& item : available) {
            if (!item.status().isLocked()) {
                return false;
            }
        }
        return true;
    }

    bool locked_status() const {
        const zypp::PoolItem inst = installed_obj();
        const zypp::PoolItem cand = candidate_obj();
        if (cand && cand.status().transacts()) {
            return false;
        }
        if (inst && inst.status().transacts()) {
            return false;
        }
        if (inst && all_installed_locked()) {
            return true;
        }
        return !inst && all_candidates_locked();
    }

    bool is_needed() const {
        const zypp::PoolItem cand = candidate_obj();
        if (cand && cand.status().transacts()) {
            return true;
        }
        return !locked_status() && is_broken();
    }

    bool is_unwanted() const {
        return locked_status() && is_broken();
    }

    zypp::PoolItem update_from_repos(
        const std::set<std::string>& from_repos) const {
        const zypp::PoolItem inst = installed_obj();
        if (!inst) {
            return zypp::PoolItem();
        }
        zypp::PoolItem best;
        for (const auto& item : available) {
            if (!item || item->isSystem()) {
                continue;
            }
            if (from_repos.find(safe_repo_alias(item.satSolvable()))
                == from_repos.end()) {
                continue;
            }
            if (!best || item->edition() > best->edition()) {
                best = item;
            }
        }
        if (best && best->edition() > inst->edition()) {
            return best;
        }
        return zypp::PoolItem();
    }
};

/// Resolve a command-line spec as either a name or a capability of `kind`.
/// `installed_only` is used by remove/update, which must target an installed
/// provider (e.g. "vi" -> installed vim).
Selection find_selection(const std::string& spec, bool installed_only,
                         const zypp::ResKind& kind) {
    Selection exact = Selection::find(kind, spec);
    if (exact.exists && (!installed_only || exact.installed_obj())) {
        return exact;
    }

    try {
        zypp::Capability capability(spec);
        if (!capability) {
            return installed_only ? Selection() : exact;
        }

        zypp::PoolQuery query;
        query.addKind(kind);
        query.setMatchExact();
        query.addDependency(zypp::sat::SolvAttr::dep_provides, capability);

        std::vector<std::pair<IdentId, std::string>> idents;
        std::unordered_set<IdentId> seen;
        for (const auto& solv : query) {
            if (!solv || !solv.isKind(kind)) {
                continue;
            }
            const IdentId ident = solv.ident().id();
            if (seen.insert(ident).second) {
                idents.emplace_back(ident, solv.name());
            }
        }

        // Resolve all providers in one grouped pass over the pool instead of
        // issuing a separate PoolQuery per provided name.
        std::unordered_map<IdentId, size_t> ident_index;
        ident_index.reserve(idents.size());
        std::vector<Selection> selections(idents.size());
        for (size_t i = 0; i < idents.size(); ++i) {
            ident_index.emplace(idents[i].first, i);
            selections[i].kind = kind;
            selections[i].name = idents[i].second;
        }
        if (!idents.empty()) {
            for (const auto& solv : zypp::sat::Pool::instance().solvables()) {
                if (!solv || !solv.isKind(kind)) {
                    continue;
                }
                const auto found = ident_index.find(solv.ident().id());
                if (found == ident_index.end()) {
                    continue;
                }
                zypp::PoolItem item(solv);
                if (item) {
                    selections[found->second].add_item(item);
                }
            }
        }

        Selection fallback;
        for (auto& candidate : selections) {
            if (!candidate.exists) {
                continue;
            }
            candidate.sort_items();
            if (installed_only) {
                if (candidate.installed_obj()) {
                    return candidate;
                }
                continue;
            }
            if (candidate.candidate_obj()) {
                return candidate;
            }
            if (!fallback.exists) {
                fallback = std::move(candidate);
            }
        }
        if (installed_only) {
            return Selection();
        }
        return fallback.exists ? fallback : exact;
    } catch (...) {
        return installed_only ? Selection() : exact;
    }
}

Selection selection_from_best(const zypp::PoolQuery& query, const zypp::ResKind& kind) {
    zypp::PoolItemBest best(query.begin(), query.end());
    Selection selection;
    selection.kind = kind;
    for (const auto& item : best) {
        if (!item) {
            continue;
        }
        selection.add_item(item);
        if (selection.name.empty()) {
            selection.name = item.satSolvable().name();
        }
    }
    if (selection.exists) {
        selection.sort_items();
    }
    return selection;
}

/// Match a binary or source package by name/glob/version, like zypper's
/// source_find() first step (names only, no capability provides).
Selection find_named_selection(const std::string& spec, const zypp::ResKind& kind) {
    try {
        const zypp::Capability cap(spec);
        if (!cap) {
            return Selection();
        }
        const zypp::sat::Solvable::SplitIdent splid(kind, cap.detail().name());
        zypp::PoolQuery query;
        query.setMatchGlob();
        query.setCaseSensitive(true);
        query.addKind(kind);
        query.addDependency(zypp::sat::SolvAttr::name, splid.name().asString(),
                            cap.detail().op(), cap.detail().ed(),
                            zypp::Arch(cap.detail().arch()));
        return selection_from_best(query, kind);
    } catch (...) {
        return Selection();
    }
}

/// Resolve a `source-install` argument the way zypper's source_find() does:
/// source packages by name first, then the source package of a named binary.
Selection find_source_selection(const std::string& spec) {
    Selection source = find_named_selection(spec, zypp::ResKind::srcpackage);
    if (source.exists) {
        return source;
    }
    const Selection binary = find_named_selection(spec, zypp::ResKind::package);
    if (!binary.exists) {
        return source;
    }
    for (const auto& item : binary.available) {
        const zypp::Package::constPtr pkg =
            zypp::asKind<zypp::Package>(item.satSolvable());
        if (!pkg) {
            continue;
        }
        const std::string source_name = pkg->sourcePkgName();
        if (source_name.empty()) {
            continue;
        }
        const zypp::Edition source_edition = pkg->sourcePkgEdition();
        const Selection all = Selection::find(zypp::ResKind::srcpackage, source_name);
        Selection matched;
        matched.kind = zypp::ResKind::srcpackage;
        matched.name = source_name;
        for (const auto& candidate : all.installed) {
            if (candidate->edition() == source_edition) {
                matched.add_item(candidate);
            }
        }
        for (const auto& candidate : all.available) {
            if (candidate->edition() == source_edition) {
                matched.add_item(candidate);
            }
        }
        if (matched.exists) {
            matched.sort_items();
            if (matched.candidate_obj()) {
                return matched;
            }
        }
    }
    return Selection();
}

zypp::PoolItem find_from_repo_item(const std::string& spec, const zypp::ResKind& kind,
                                   const std::set<std::string>& repos) {
    zypp::Capability cap(spec);
    if (!cap) {
        return zypp::PoolItem();
    }
    zypp::sat::Solvable::SplitIdent splid(cap.detail().name());
    zypp::PoolQuery query;
    query.setMatchGlob();
    query.setCaseSensitive(true);
    query.addKind(kind);
    for (const auto& repo : repos) {
        query.addRepo(repo);
    }
    query.addDependency(zypp::sat::SolvAttr::name, splid.name().asString(),
                        cap.detail().op(), cap.detail().ed(),
                        zypp::Arch(cap.detail().arch()));
    zypp::PoolItemBest best(query.begin(), query.end(),
                           zypp::PoolItemBest::preferNotLocked);
    if (best.empty()) {
        return zypp::PoolItem();
    }
    return *best.begin();
}

void mark_requested(std::set<std::string>& names, const Selection& selection) {
    if (!selection.exists) {
        return;
    }
    names.insert(selection.name);
    zypp::PoolItem item = selection.candidate_obj();
    if (!item) {
        item = selection.installed_obj();
    }
    if (item) {
        names.insert(item.satSolvable().name());
    }
}

bool is_requested(const std::string& name, const zypp::sat::Solvable& solv,
                  const std::set<std::string>& requested_names) {
    if (requested_names.find(name) != requested_names.end()) {
        return true;
    }
    if (solv
        && requested_names.find(solv.name()) != requested_names.end()) {
        return true;
    }
    return false;
}

void add_lock_require(zypp::Resolver& resolver, const zypp::PoolItem& item) {
    const zypp::sat::Solvable solv = item.satSolvable();
    zypp::Capability cap(solv.arch(), solv.name(), zypp::Rel::EQ, solv.edition(),
                         solv.kind());
    resolver.addRequire(cap);
}

void add_lock_conflict(zypp::Resolver& resolver, const zypp::PoolItem& item) {
    const zypp::sat::Solvable solv = item.satSolvable();
    zypp::Capability cap(solv.arch(), solv.name(), zypp::Rel::EQ, solv.edition(),
                         solv.kind());
    resolver.addConflict(cap);
}

void write_entries_object(Writer& out, std::string_view key,
                          std::vector<PackageEntry> entries) {
    if (entries.size() > 1) {
        std::sort(entries.begin(), entries.end(),
                  [](const PackageEntry& lhs, const PackageEntry& rhs) {
                      return lhs.first < rhs.first;
                  });
    }

    out.begin_object();
    out.key(key);
    out.begin_array();
    for (const auto& entry : entries) {
        out.raw(entry.second);
    }
    out.end_array();
    out.end_object();
}

std::string entries_json(const char* key, std::vector<PackageEntry> entries) {
    Writer out;
    write_entries_object(out, key, std::move(entries));
    return out.take();
}

std::string packages_json(std::vector<PackageEntry> entries) {
    return entries_json("packages", std::move(entries));
}

std::string patches_json(std::vector<PackageEntry> entries) {
    return entries_json("patches", std::move(entries));
}

void ensure_zypp(saku_ctx& ctx) {
    if (ctx.zypp) {
        return;
    }
    const zypp::Pathname root(ctx.root);
    // Warm the target metadata used by libzypp's HTTP User-Agent and the
    // anonymous-id/distribution-flavor headers. libzypp caches these in
    // function-local statics, so they must be populated before the first
    // media request or they stay empty for the whole process.
    static_cast<void>(zypp::Target::targetDistribution(root));
    static_cast<void>(zypp::Target::distributionFlavor(root));
    static_cast<void>(zypp::Target::anonymousUniqueId(root));
    ctx.zypp = zypp::ZYppFactory::instance().getZYpp();
}

zypp::RepoManager& repo_manager(saku_ctx& ctx) {
    if (!ctx.repo_manager) {
        if (!ctx.repo_options) {
            ctx.repo_options = std::make_unique<zypp::RepoManagerOptions>(
                zypp::Pathname(ctx.root));
        }
        ctx.repo_manager =
            std::make_unique<zypp::RepoManager>(*ctx.repo_options);
    }
    return *ctx.repo_manager;
}

const zypp::RepoInfo* find_temporary_repo(const saku_ctx& ctx, const std::string& alias) {
    for (const auto& repo : ctx.temporary_repos.repos) {
        if (repo.alias() == alias) {
            return &repo;
        }
    }
    return nullptr;
}

bool find_repository(const saku_ctx& ctx, zypp::RepoManager& manager, const std::string& alias,
                     zypp::RepoInfo* result = nullptr) {
    if (const zypp::RepoInfo* temporary = find_temporary_repo(ctx, alias)) {
        if (result != nullptr) {
            *result = *temporary;
        }
        return true;
    }
    if (manager.hasRepo(alias)) {
        if (result != nullptr) {
            *result = manager.getRepo(alias);
        }
        return true;
    }
    return false;
}

std::vector<zypp::RepoInfo> all_repositories(const saku_ctx& ctx, zypp::RepoManager& manager) {
    std::vector<zypp::RepoInfo> repos;
    for (auto it = manager.repoBegin(); it != manager.repoEnd(); ++it) {
        repos.push_back(*it);
    }
    repos.insert(repos.end(), ctx.temporary_repos.repos.begin(),
                 ctx.temporary_repos.repos.end());
    return repos;
}

/// Apply zypper's `--no-cd` / `--no-remote` URL scheme rules.
bool repo_ignored_by_options(const saku_ctx& ctx, const zypp::RepoInfo& repo) {
    if (!ctx.no_cd && !ctx.no_remote) {
        return false;
    }
    try {
        const zypp::Url url = repo.url();
        if (ctx.no_cd && url.schemeIsVolatile()) {
            return true;
        }
        if (ctx.no_remote && !url.schemeIsLocal()) {
            return true;
        }
    } catch (...) {
    }
    return false;
}

struct PlusContentSelection {
    std::set<std::string> exact_aliases;
    std::set<std::string> keywords;
};

bool repo_matches_plus_content_spec(const zypp::RepoInfo& repo,
                                    const std::string& spec, size_t number) {
    const std::string number_text = std::to_string(number);
    if (spec == repo.alias() || spec == repo.name()
        || spec == "#" + number_text || spec == number_text) {
        return true;
    }
    try {
        for (const auto& url : repo.baseUrls()) {
            if (spec == url.asString() || spec + "/" == url.asString()) {
                return true;
            }
        }
    } catch (...) {
    }
    return false;
}

PlusContentSelection plus_content_selection(const saku_ctx& ctx) {
    PlusContentSelection selection;
    if (ctx.plus_content.empty()) {
        return selection;
    }
    zypp::RepoManager& manager = repo_manager(const_cast<saku_ctx&>(ctx));
    const auto repos = all_repositories(ctx, manager);
    for (const auto& spec : ctx.plus_content) {
        bool exact = false;
        size_t number = 0;
        for (const auto& repo : repos) {
            ++number;
            if (repo_matches_plus_content_spec(repo, spec, number)) {
                selection.exact_aliases.insert(repo.alias());
                exact = true;
            }
        }
        if (!exact) {
            selection.keywords.insert(spec);
        }
    }
    return selection;
}

bool read_saku_content_keywords(const zypp::RepoInfo& repo,
                                std::set<std::string>& keywords) {
    if (repo.metadataPath().asString().empty()) {
        return false;
    }
    const zypp::Pathname path = repo.metadataPath() / ".saku-content-keywords";
    if (!zypp::PathInfo(path).isFile()) {
        return false;
    }
    std::ifstream file(path.asString());
    if (!file) {
        return false;
    }
    std::string line;
    while (std::getline(file, line)) {
        const size_t first = line.find_first_not_of(" \t\r\n");
        if (first == std::string::npos) {
            continue;
        }
        const size_t last = line.find_last_not_of(" \t\r\n");
        keywords.insert(line.substr(first, last - first + 1));
    }
    return true;
}

/// Whether `repo` has cached content information, either libzypp's repomd
/// metadata or the keyword sidecar written by a content-only probe.
bool repo_cached_content_keywords(const zypp::RepoInfo& repo,
                                  std::set<std::string>& keywords) {
    keywords.clear();
    try {
        if (repo.hasContent()) {
            for (const auto& keyword : repo.contentKeywords()) {
                keywords.insert(keyword);
            }
            return true;
        }
    } catch (...) {
    }
    keywords.clear();
    return read_saku_content_keywords(repo, keywords);
}

bool content_keywords_match(const std::set<std::string>& content,
                            const std::set<std::string>& wanted) {
    for (const auto& keyword : wanted) {
        if (content.count(keyword) != 0) {
            return true;
        }
    }
    return false;
}

void write_saku_content_keywords(const zypp::RepoInfo& repo,
                                 const std::set<std::string>& keywords) {
    if (repo.metadataPath().asString().empty()) {
        return;
    }
    std::error_code ec;
    const std::string directory = repo.metadataPath().asString();
    std::filesystem::create_directories(directory, ec);
    std::ofstream out((zypp::Pathname(directory) / ".saku-content-keywords").asString(),
                      std::ios::trunc);
    for (const auto& keyword : keywords) {
        out << keyword << '\n';
    }
}

bool parse_local_repomd_keywords(const zypp::Pathname& path,
                                 std::set<std::string>& keywords) {
    std::ifstream input(path.asString());
    if (!input) {
        return false;
    }
    const std::string text((std::istreambuf_iterator<char>(input)),
                           std::istreambuf_iterator<char>());
    static const std::string open = "<content>";
    static const std::string close = "</content>";
    size_t position = 0;
    while ((position = text.find(open, position)) != std::string::npos) {
        const size_t start = position + open.size();
        const size_t end = text.find(close, start);
        if (end == std::string::npos) {
            break;
        }
        const std::string value = text.substr(start, end - start);
        const size_t first = value.find_first_not_of(" \t\r\n");
        if (first != std::string::npos) {
            const size_t last = value.find_last_not_of(" \t\r\n");
            keywords.insert(value.substr(first, last - first + 1));
        }
        position = end + close.size();
    }
    return true;
}

bool local_repo_content_keywords(const zypp::RepoInfo& repo,
                                 std::set<std::string>& keywords) {
    keywords.clear();
    try {
        for (const auto& url : repo.baseUrls()) {
            const std::string text = url.asString();
            std::string directory;
            if (text.rfind("file:", 0) == 0) {
                directory = text.substr(5);
                if (directory.rfind("//", 0) == 0) {
                    directory = directory.substr(2);
                }
            } else if (text.rfind("dir:", 0) == 0) {
                directory = text.substr(4);
            } else if (!text.empty() && text[0] == '/') {
                directory = text;
            } else {
                continue;
            }
            const zypp::Pathname base(directory);
            const zypp::Pathname repomd = base / "repodata/repomd.xml";
            if (zypp::PathInfo(repomd).isFile()) {
                return parse_local_repomd_keywords(repomd, keywords);
            }
            const zypp::Pathname content = base / "content";
            if (zypp::PathInfo(content).isFile()) {
                std::ifstream input(content.asString());
                if (input) {
                    std::string line;
                    while (std::getline(input, line)) {
                        std::istringstream words(line);
                        std::string magic;
                        if (!(words >> magic) || magic != "REPOKEYWORDS") {
                            continue;
                        }
                        std::string word;
                        while (words >> word) {
                            keywords.insert(word);
                        }
                    }
                    return true;
                }
            }
        }
    } catch (...) {
    }
    keywords.clear();
    return false;
}

/// Temporarily enable disabled repositories selected by `--plus-content`:
/// either by repository spec (alias, name, number or URL) or by content
/// keyword present in cached metadata (repomd content tags or a probe
/// sidecar). Repositories with no content information yet are left for a
/// refresh scan to decide.
void apply_plus_content(saku_ctx& ctx) {
    if (ctx.plus_content_applied) {
        return;
    }
    ctx.plus_content_applied = true;
    ctx.plus_content_enabled.clear();
    if (ctx.plus_content.empty() || ctx.disable_repositories) {
        return;
    }
    zypp::RepoManager& manager = repo_manager(ctx);
    const auto repos = all_repositories(ctx, manager);
    const PlusContentSelection selection = plus_content_selection(ctx);
    ctx.plus_content_enabled.insert(selection.exact_aliases.begin(),
                                    selection.exact_aliases.end());
    if (selection.keywords.empty()) {
        return;
    }
    for (const auto& repo : repos) {
        if (repo.enabled() || repo_ignored_by_options(ctx, repo)) {
            continue;
        }
        std::set<std::string> content;
        if (repo_cached_content_keywords(repo, content)
            && content_keywords_match(content, selection.keywords)) {
            ctx.plus_content_enabled.insert(repo.alias());
        }
    }
}

bool repo_active(saku_ctx& ctx, const zypp::RepoInfo& repo) {
    if (ctx.disable_repositories || !repo_selected(ctx, repo.alias())
        || repo_ignored_by_options(ctx, repo)) {
        return false;
    }
    apply_plus_content(ctx);
    return repo.enabled() || ctx.plus_content_enabled.count(repo.alias()) != 0;
}

void ensure_target(saku_ctx& ctx) {
    if (ctx.target_initialized) {
        return;
    }
    ensure_zypp(ctx);
    ctx.zypp->initializeTarget(zypp::Pathname(ctx.root));
    ctx.target_initialized = true;
}

void ensure_target_loaded(saku_ctx& ctx) {
    if (ctx.target_loaded) {
        return;
    }
    ctx.zypp->target()->load();
    // Populate the target attributes used by libzypp's mirror selection
    // (AnonymousUniqueId and X-ZYpp-DistributionFlavor headers). Without
    // these, download.opensuse.org may redirect to a far/slow mirror.
    static_cast<void>(ctx.zypp->target()->anonymousUniqueId());
    static_cast<void>(ctx.zypp->target()->distributionFlavor());
    ctx.target_loaded = true;
}

bool newest_mtime_before(const zypp::Pathname& path, const std::filesystem::file_time_type& limit) {
    namespace fs = std::filesystem;
    std::error_code ec;
    const fs::file_status root_status = fs::status(path.asString(), ec);
    if (ec || !fs::exists(root_status)) {
        return true;
    }
    if (fs::is_regular_file(root_status)) {
        const auto mtime = fs::last_write_time(path.asString(), ec);
        return ec || mtime <= limit;
    }
    if (!fs::is_directory(root_status)) {
        return true;
    }
    fs::path iter_root = fs::canonical(path.asString(), ec);
    if (ec) {
        ec.clear();
        iter_root = path.asString();
    }
    fs::recursive_directory_iterator it(iter_root,
                                        fs::directory_options::skip_permission_denied, ec);
    for (; !ec && it != fs::recursive_directory_iterator(); it.increment(ec)) {
        std::error_code entry_ec;
        const std::string name = it->path().filename().string();
        if (name == ".rpm.lock") {
            continue;
        }
        const fs::file_status status = fs::status(it->path().string(), entry_ec);
        if (entry_ec || !fs::is_regular_file(status)) {
            continue;
        }
        const auto mtime = fs::last_write_time(it->path().string(), entry_ec);
        if (!entry_ec && mtime > limit) {
            return false;
        }
    }
    return true;
}

bool system_solv_cache_fresh(const saku_ctx& ctx, const zypp::Pathname& base) {
    const zypp::Pathname solvfile = base / "solv";
    const zypp::Pathname cookie = base / "cookie";
    if (!zypp::PathInfo(solvfile).isExist() || !zypp::PathInfo(cookie).isExist()) {
        return false;
    }
    std::error_code ec;
    const auto cookie_time = std::filesystem::last_write_time(cookie.asString(), ec);
    if (ec) {
        return false;
    }
    const zypp::Pathname root(ctx.root);
    // The cookie is written after the rpm database was read. If any rpmdb
    // file or the product metadata changed afterwards, rebuild via Target.
    return newest_mtime_before(root / "var/lib/rpm", cookie_time)
        && newest_mtime_before(root / "etc/products.d", cookie_time);
}

std::string trim_line(std::string line) {
    const size_t first = line.find_first_not_of(" \t\r\n");
    if (first == std::string::npos) {
        return std::string();
    }
    const size_t last = line.find_last_not_of(" \t\r\n");
    return line.substr(first, last - first + 1);
}

void configure_target_pool_state(saku_ctx& ctx) {
    zypp::sat::Pool satpool = zypp::sat::Pool::instance();
    const zypp::Pathname root(ctx.root);
    const zypp::Pathname home = root / "var/lib/zypp";

    std::ifstream locales_file((home / "RequestedLocales").asString());
    if (locales_file) {
        zypp::LocaleSet locales;
        std::string line;
        while (std::getline(locales_file, line)) {
            line = trim_line(std::move(line));
            if (!line.empty() && line[0] != '#') {
                locales.emplace(line);
            }
        }
        if (!locales.empty()) {
            satpool.initRequestedLocales(locales);
        }
    }

    zypp::sat::StringQueue queue;
    std::ifstream auto_file((home / "AutoInstalled").asString());
    if (auto_file) {
        std::string line;
        while (std::getline(auto_file, line)) {
            line = trim_line(std::move(line));
            if (!line.empty() && line[0] != '#') {
                queue.push(zypp::IdString(line).id());
            }
        }
    }
    satpool.setAutoInstalled(queue);
}

struct NeedRebootRules {
    std::unordered_set<std::string> idents;
    std::vector<zypp::Capability> provides;

    bool matches(const zypp::sat::Solvable& solv) const {
        if (idents.find(solv.ident().asString()) != idents.end()) {
            return true;
        }
        if (provides.empty()) {
            return false;
        }
        const zypp::Capabilities deps = solv.dep_provides();
        for (const auto& cap : provides) {
            if (deps.matches(cap)) {
                return true;
            }
        }
        return false;
    }
};

void parse_needreboot_file(const zypp::Pathname& file, NeedRebootRules& rules) {
    std::ifstream input(file.asString());
    if (!input) {
        return;
    }
    std::string line;
    while (std::getline(input, line)) {
        line = trim_line(std::move(line));
        if (line.empty() || line[0] == '#') {
            continue;
        }
        if (line.rfind("provides:", 0) == 0) {
            rules.provides.emplace_back(line.substr(9));
        } else {
            rules.idents.insert(std::move(line));
        }
    }
}

NeedRebootRules need_reboot_rules(const saku_ctx& ctx) {
    NeedRebootRules rules;
    rules.provides.emplace_back("installhint(reboot-needed)");
    rules.provides.emplace_back("kernel");
    const zypp::ZConfig& config = zypp::ZConfig::instance();
    const zypp::Pathname root(ctx.root);
    parse_needreboot_file(
        zypp::Pathname::assertprefix(root, config.needrebootFile()), rules);
    const zypp::Pathname dir =
        zypp::Pathname::assertprefix(root, config.needrebootPath());
    if (zypp::PathInfo(dir).isDir()) {
        std::error_code ec;
        for (std::filesystem::directory_iterator it(dir.asString(), ec);
             !ec && it != std::filesystem::directory_iterator(); it.increment(ec)) {
            const std::string name = it->path().filename().string();
            if (name.empty() || name[0] == '.') {
                continue;
            }
            const auto ends_with = [&](const char* suffix) {
                const size_t len = std::strlen(suffix);
                return name.size() >= len
                    && name.compare(name.size() - len, len, suffix) == 0;
            };
            if (ends_with(".rpmnew") || ends_with(".rpmsave")
                || ends_with(".rpmorig")) {
                continue;
            }
            if (it->is_regular_file(ec)) {
                parse_needreboot_file(zypp::Pathname(it->path().string()), rules);
            }
        }
    }
    return rules;
}

/// Load only the system repository. For read-only listing commands this also
/// skips constructing Target; for transactions the caller has already
/// initialized Target and the pool state is restored explicitly.
bool load_system_repo_fast(saku_ctx& ctx, bool with_target_state) {
    const zypp::Pathname root(ctx.root);
    if (with_target_state) {
        if (zypp::ZConfig::instance().apply_locks_file()
            && zypp::PathInfo(ctx.locks_file()).isExist()) {
            return false;
        }
        if (!zypp::PathInfo(root / "var/lib/zypp/AutoInstalled").isFile()
            || !zypp::PathInfo(root / "var/lib/zypp/LastDistributionFlavor").isFile()) {
            return false;
        }
    }
    const zypp::Pathname base =
        ctx.repo_options
            ? (ctx.repo_options->repoSolvCachePath
               / zypp::sat::Pool::instance().systemRepoAlias())
            : zypp::Pathname::assertprefix(
                  root, zypp::ZConfig::instance().repoSolvfilesPath()
                            / zypp::sat::Pool::instance().systemRepoAlias());
    if (!system_solv_cache_fresh(ctx, base)) {
        return false;
    }

    zypp::sat::Pool satpool = zypp::sat::Pool::instance();
    zypp::Repository system = satpool.findSystemRepo();
    try {
        if (!system) {
            system = satpool.systemRepo();
        }
        if (system.solvablesEmpty()) {
            system.addSolv(base / "solv");
        }
    } catch (...) {
        try {
            if (system) {
                system.eraseFromPool();
            }
        } catch (...) {
        }
        return false;
    }
    satpool.rootDir(root);
    if (with_target_state) {
        try {
            configure_target_pool_state(ctx);
        } catch (...) {
            try {
                if (system) {
                    system.eraseFromPool();
                }
            } catch (...) {
            }
            return false;
        }
    }
    return true;
}

bool load_target_resolvables_fast(saku_ctx& ctx) {
    if (ctx.target_loaded) {
        return true;
    }
    if (ctx.disable_system_resolvables) {
        ctx.target_loaded = true;
        return true;
    }
    if (!load_system_repo_fast(ctx, true)) {
        return false;
    }
    ctx.target_loaded = true;
    return true;
}

void load_target_resolvables(saku_ctx& ctx) {
    if (ctx.target_loaded) {
        return;
    }
    if (ctx.disable_system_resolvables) {
        ctx.target_loaded = true;
        return;
    }

    ensure_target(ctx);
    ensure_target_loaded(ctx);
    zypp::Locks::instance().readAndApply();
    ctx.target_loaded = true;
}

void load_repository_pool(saku_ctx& ctx, bool read_only = false,
                          bool plan_only = false) {
    if (ctx.pool_loaded && ctx.target_loaded) {
        return;
    }

    if (!ctx.pool_loaded) {
        if (!read_only && !plan_only) {
            const auto start = Clock::now();
            ensure_target(ctx);
            timing("ensure_target", start);
        }
        if (!ctx.disable_repositories) {
            const auto repos_start = Clock::now();
            zypp::RepoManager& manager = repo_manager(ctx);
            apply_plus_content(ctx);
            for (const auto& repo : all_repositories(ctx, manager)) {
                if (!repo_active(ctx, repo)) {
                    continue;
                }

                try {
                    if (!manager.isCached(repo)) {
                        manager.buildCache(repo, zypp::RepoManager::BuildIfNeeded);
                    }
                    manager.loadFromCache(repo);
                } catch (const zypp::Exception& e) {
                    throw zypp::Exception("repository '" + repo.alias() + "': "
                                          + e.asUserString() + " (run 'saku refresh' first)");
                }
            }
            timing("load_repo_caches", repos_start);
        }
        ctx.pool_loaded = true;
    }

    if (read_only) {
        if (!ctx.target_loaded) {
            const auto target_start = Clock::now();
            if (ctx.disable_system_resolvables) {
                ensure_zypp(ctx);
                ctx.target_loaded = true;
            } else if (load_system_repo_fast(ctx, false)) {
                ctx.target_loaded = true;
            } else {
                ensure_target(ctx);
                ensure_target_loaded(ctx);
            }
            timing("load_target", target_start);
        }
        return;
    }

    if (plan_only) {
        if (!ctx.target_loaded) {
            const auto target_start = Clock::now();
            ensure_zypp(ctx);
            if (ctx.disable_system_resolvables) {
                ctx.target_loaded = true;
            } else if (load_target_resolvables_fast(ctx)) {
                timing("load_target", target_start);
            } else {
                ensure_target(ctx);
                load_target_resolvables(ctx);
            }
        }
        return;
    }

    load_target_resolvables(ctx);
}

/// Load only the installed system repository for installed-only queries.
void load_system_only(saku_ctx& ctx) {
    if (ctx.target_loaded) {
        return;
    }
    if (ctx.disable_system_resolvables) {
        ensure_zypp(ctx);
        ctx.target_loaded = true;
        return;
    }
    const auto start = Clock::now();
    if (load_system_repo_fast(ctx, false)) {
        ctx.target_loaded = true;
    } else {
        ensure_target(ctx);
        ensure_target_loaded(ctx);
    }
    timing("load_target", start);
}

/// Whether a spec refers to an rpm file on disk, mirroring zypper's
/// looks_like_rpm_file(): ends with .rpm or starts with ./ or ../.
bool looks_like_rpm_file(const std::string& spec) {
    if (spec.size() <= 4) {
        return false;
    }
    return spec.rfind(".rpm") == spec.size() - 4 || spec.rfind("./") == 0
        || spec.rfind("../") == 0;
}

/// Discards the temporary local rpm repository from a previous resolve.
void cleanup_local_rpm_staging(saku_ctx& ctx) {
    if (ctx.local_rpm.alias.empty()) {
        return;
    }
    try {
        zypp::sat::Pool::instance().reposErase(ctx.local_rpm.alias);
    } catch (...) {
    }
    try {
        zypp::filesystem::recursive_rmdir(ctx.local_rpm.dir);
    } catch (...) {
    }
    ctx.local_rpm.alias.clear();
    ctx.local_rpm.dir = zypp::Pathname();
}

/// Copies a local rpm into the staging directory that backs the temporary
/// plaindir repository (zypper's "%CLI%" rpm cache). Returns the staged path.
/// Staging isolates the repository from other rpms that may live in the same
/// directory as the given file.
zypp::Pathname stage_local_rpm(saku_ctx& ctx, const std::string& spec) {
    const zypp::Pathname source(spec);
    if (!zypp::PathInfo(source).isFile()) {
        throw SakuException(SakuErrorKind::Generic, "rpm file not found: " + spec);
    }
    if (ctx.local_rpm.dir.empty()) {
        std::string tmpl = "/var/tmp/saku-rpm-XXXXXX";
        std::vector<char> buffer(tmpl.begin(), tmpl.end());
        buffer.push_back('\0');
        char* created = ::mkdtemp(buffer.data());
        if (created == nullptr) {
            throw SakuException(
                SakuErrorKind::Generic,
                "cannot create staging directory for local rpm install");
        }
        ctx.local_rpm.dir = zypp::Pathname(created);
        ctx.local_rpm.alias = "_tmpRPMcache_";
    }
    const zypp::Pathname staged = ctx.local_rpm.dir / source.basename();
    if (zypp::filesystem::hardlinkCopy(source, staged) != 0) {
        throw SakuException(SakuErrorKind::Generic,
                            "cannot read local rpm file: " + spec);
    }
    return staged;
}

/// Builds and loads the temporary plaindir repository from the staged rpms.
/// The metadata cache lives inside the staging directory, so nothing leaks
/// into the repositories' own cache.
void load_local_rpm_repo(saku_ctx& ctx) {
    zypp::RepoInfo repo;
    repo.setAlias(ctx.local_rpm.alias);
    repo.setName("Local RPM files");
    repo.setBaseUrl(ctx.local_rpm.dir.asDirUrl());
    repo.setMetadataPath(ctx.local_rpm.dir / "%AUTO%");
    repo.setType(zypp::repo::RepoType::RPMPLAINDIR);
    repo.setEnabled(true);
    repo.setAutorefresh(false);
    repo.setGpgCheck(false);

    try {
        repo_manager(ctx).buildCache(repo, zypp::RepoManager::BuildIfNeeded);
        repo_manager(ctx).loadFromCache(repo);
    } catch (const zypp::Exception& e) {
        throw SakuException(SakuErrorKind::Generic,
                            "local rpm staging: " + e.asUserString());
    }
}

/// Reads the rpm header of the given spec and returns its package's pool item
/// from the temporary repository.
zypp::PoolItem find_local_rpm_item(saku_ctx& ctx, const std::string& spec) {
    const zypp::target::rpm::RpmHeader::constPtr header =
        zypp::target::rpm::RpmHeader::readPackage(
            zypp::Pathname(spec), zypp::target::rpm::RpmHeader::NOSIGNATURE);
    if (!header || header->tag_name().empty()) {
        throw SakuException(SakuErrorKind::Generic,
                            "cannot read rpm header, is it an rpm file?: " + spec);
    }
    const std::string name = header->tag_name();
    const zypp::Edition edition(header->tag_version(), header->tag_release(),
                                header->tag_epoch());

    zypp::PoolItem item;
    try {
        const zypp::Repository repo =
            zypp::sat::Pool::instance().reposFind(ctx.local_rpm.alias);
        for (const auto& solv : repo.solvables()) {
            if (solv.kind() == zypp::ResKind::package && solv.name() == name
                && solv.edition() == edition) {
                item = zypp::PoolItem(solv);
                break;
            }
        }
    } catch (const zypp::Exception&) {
    }
    if (!item) {
        throw SakuException(SakuErrorKind::Generic,
                            "rpm package not found after staging: " + spec);
    }
    return item;
}

struct RefreshTarget {
    zypp::RepoInfo repo;
    /// Non-empty for a disabled repository scanned by `--plus-content`: its
    /// repomd content keywords must match one of these before importing.
    std::vector<std::string> plus_content_keywords;
};

/// Whether a disabled repository should be probed for `--plus-content`
/// keywords. Cached content decides immediately (matching or not); without
/// content information the caller receives the keywords to probe.
bool disabled_repo_needs_content_scan(const zypp::RepoInfo& repo,
                                      const PlusContentSelection& selection,
                                      std::vector<std::string>& required) {
    if (selection.keywords.empty()) {
        return false;
    }
    try {
        if (repo.url().schemeIsVolatile()) {
            return false;
        }
    } catch (...) {
    }
    std::set<std::string> content;
    if (repo_cached_content_keywords(repo, content)) {
        return content_keywords_match(content, selection.keywords);
    }
    if (local_repo_content_keywords(repo, content)) {
        if (content_keywords_match(content, selection.keywords)) {
            return true;
        }
        write_saku_content_keywords(repo, content);
        return false;
    }
    required.assign(selection.keywords.begin(), selection.keywords.end());
    return true;
}

/// Refresh targets: the named repositories, or all enabled ones. Disabled
/// repositories selected by `--plus-content` are included; when a keyword was
/// given and a disabled repository has no cached content information yet, it
/// is included as a probe candidate so the refresh can discover its keywords.
std::vector<RefreshTarget> refresh_targets(saku_ctx& ctx, const char* const* aliases,
                                           size_t alias_count, bool automatic) {
    require_array_not_null(aliases, alias_count, "aliases");
    zypp::RepoManager& manager = repo_manager(ctx);
    apply_plus_content(ctx);
    const PlusContentSelection selection = plus_content_selection(ctx);
    std::vector<RefreshTarget> targets;
    if (automatic || alias_count == 0) {
        std::set<std::string> requested;
        for (size_t i = 0; i < alias_count; ++i) {
            requested.insert(aliases[i] != nullptr ? aliases[i] : "");
        }
        for (const auto& repo : all_repositories(ctx, manager)) {
            if (!repo_selected(ctx, repo.alias())
                || repo_ignored_by_options(ctx, repo)) {
                continue;
            }
            if (alias_count > 0 && requested.count(repo.alias()) == 0) {
                continue;
            }
            if (automatic && !repo.autorefresh()) {
                continue;
            }
            if (repo.enabled()
                || ctx.plus_content_enabled.count(repo.alias()) != 0) {
                targets.push_back(RefreshTarget{repo, {}});
                continue;
            }
            std::vector<std::string> required;
            if (disabled_repo_needs_content_scan(repo, selection, required)) {
                targets.push_back(RefreshTarget{repo, std::move(required)});
            }
        }
        return targets;
    }
    for (size_t i = 0; i < alias_count; ++i) {
        const std::string alias = aliases[i] != nullptr ? aliases[i] : "";
        zypp::RepoInfo repo;
        if (!find_repository(ctx, manager, alias, &repo)) {
            throw SakuException(SakuErrorKind::RepoNotFound,
                                "repository not found: " + alias);
        }
        if (!repo_selected(ctx, alias)) {
            throw SakuException(SakuErrorKind::InvalidArgs,
                                "repository excluded by --repo: " + alias);
        }
        if (repo_ignored_by_options(ctx, repo)) {
            continue;
        }
        targets.push_back(RefreshTarget{std::move(repo), {}});
    }
    return targets;
}

/// Whether a plain HTTP client can access `url`. Credentials and libzypp's
/// transfer options (both may be query parameters) require libzypp itself.
bool is_plain_http(const zypp::Url& url) {
    const std::string scheme = url.getScheme();
    return (scheme == "http" || scheme == "https") && url.getUsername().empty()
        && url.getQueryString().empty();
}

/// `url` on the server libzypp found to be closest, e.g. cdn.opensuse.org for
/// download.opensuse.org. Mirrors libzypp's findGeoIPRedirect(), which is not
/// exported: a refresh leaves one file per redirected host, naming the other.
zypp::Url nearest_url(zypp::Url url) {
    const zypp::ZConfig& config = zypp::ZConfig::instance();
    if (config.geoipEnabled()) {
        std::ifstream file((config.geoipCachePath() / url.getHost()).asString());
        std::string host;
        if (file >> host) {
            url.setHost(host);
        }
    }
    return url;
}

/// Transfer settings for the Rust download layer.
std::string download_settings_json(const saku_ctx& ctx) {
    const zypp::ZConfig& config = zypp::ZConfig::instance();
    const zypp::Pathname root(ctx.root);
    Writer out;
    out.begin_object();
    out.number_field("max_connections",
                     std::max(1L, config.download_max_concurrent_connections()));
    out.boolean_field("throttled", config.download_max_download_speed() > 0);
    out.key("opensuse_headers");
    out.begin_object();
    out.string_field("X-ZYpp-AnonymousId",
                     zypp::Target::anonymousUniqueId(root));
    out.string_field("X-ZYpp-DistributionFlavor",
                     zypp::Target::distributionFlavor(root));
    out.end_object();
    out.end_object();
    return out.take();
}

/// Describe refresh targets (with their origins) to the Rust download layer.
std::string refresh_sources_json(saku_ctx& ctx,
                                 const std::vector<RefreshTarget>& targets) {
    std::set<std::string> locales;
    const auto add_locale = [&](zypp::Locale locale) {
        for (; locale; locale = locale.fallback()) {
            locales.insert(locale.code());
        }
    };
    add_locale(zypp::ZConfig::instance().textLocale());
    for (const auto& locale : zypp::ZConfig::instance().repoRefreshLocales()) {
        add_locale(locale);
    }

    Writer out;
    out.begin_object();
    out.raw_field("settings", download_settings_json(ctx));
    out.key("locales");
    out.begin_array();
    for (const auto& locale : locales) {
        out.string(locale);
    }
    out.end_array();
    out.key("repos");
    out.begin_array();
    for (const auto& target : targets) {
        const zypp::RepoInfo& repo = target.repo;
        // Plain base URLs (possibly several) and a plain mirrorlist/metalink
        // URL can be handled by the Rust downloader. Repositories with a
        // sub-path, signature plugins or libzypp-only URL features stay on
        // libzypp's own refresh path.
        std::vector<zypp::Url> base_urls;
        bool plain = repo.path().emptyOrRoot()
            && !repo.hasExtraValue("repo_sigcheck_plugin");
        bool has_base_url = false;
        if (plain) {
            for (const auto& url : repo.baseUrls()) {
                has_base_url = true;
                if (!is_plain_http(url)) {
                    plain = false;
                    break;
                }
                base_urls.push_back(nearest_url(url));
            }
        }
        const zypp::Url mirror = repo.mirrorListUrl();
        const bool has_mirror = mirror.isValid() && !mirror.asString().empty();
        if (has_mirror && !is_plain_http(mirror)) {
            plain = false;
        }
        if (!has_base_url && !has_mirror) {
            plain = false;
        }
        if (!plain) {
            base_urls.clear();
        }
        out.begin_object();
        out.string_field("alias", repo.alias());
        out.key("urls");
        out.begin_array();
        if (plain) {
            for (const auto& url : base_urls) {
                out.string(url.asString());
            }
        }
        out.end_array();
        out.key("mirrorlist");
        if (plain && has_mirror) {
            out.string(mirror.asString());
        } else {
            out.null();
        }
        out.string_field("metadata_dir", repo.metadataPath().asString());
        out.key("gpg_keys");
        out.begin_array();
        for (const auto& key : repo.gpgKeyUrls()) {
            // Keep the position, see refresh_from_staging().
            if (is_plain_http(key)) {
                out.string(key.asString());
            } else {
                out.null();
            }
        }
        out.end_array();
        out.key("plus_content_keywords");
        out.begin_array();
        for (const auto& keyword : target.plus_content_keywords) {
            out.string(keyword);
        }
        out.end_array();
        out.end_object();
    }
    out.end_array();
    out.end_object();
    return out.take();
}

/// Refresh from a local directory that mirrors the repository. Only the
/// location differs, so libzypp applies the repository's own gpg settings.
bool refresh_from_staging(saku_ctx& ctx, zypp::RepoManager& manager,
                          const zypp::RepoInfo& repo, const std::string& directory) {
    try {
        zypp::RepoInfo staged(repo);
        staged.setBaseUrl(zypp::Pathname(directory).asDirUrl());
        // The staged metadata already holds everything; do not let libzypp
        // contact the original mirrorlist/metalink while importing it.
        staged.setMirrorlistUrl(zypp::Url());
        staged.setMetalinkUrl(zypp::Url());
        // libzypp fetches the configured keys on every refresh; use the copies
        // downloaded from the same URLs where there are any.
        std::list<zypp::Url> keys;
        size_t index = 0;
        for (const auto& url : repo.gpgKeyUrls()) {
            const zypp::Pathname key =
                zypp::Pathname(directory) / "saku-keys" / std::to_string(index++);
            keys.push_back(zypp::PathInfo(key).isFile() ? key.asFileUrl() : url);
        }
        if (!keys.empty()) {
            staged.setGpgKeyUrls(std::move(keys));
        }
        manager.refreshMetadata(staged, zypp::RepoManager::RefreshForced);
        return true;
    } catch (const zypp::Exception&) {
        // Do not retry over the network when the user rejected the key: that
        // would ask the same question again.
        if (ctx.key_bridge.rejection_seen()) {
            throw;
        }
        return false;
    }
}

/// libzypp's current ZYppCommitPolicy has no license auto-agreement switch;
/// zypper itself confirms licenses before committing by inspecting the pool.
/// Collect Solvable::licenseToConfirm()/needToAcceptLicense() for the resolved
/// transaction so the frontend can display and confirm them before any
/// download or commit happens.
std::string plan_json(saku_ctx& ctx, const zypp::sat::Transaction& transaction,
                      const std::string& plan_id,
                      const std::set<std::string>& requested_names,
                      const std::vector<std::string>& warnings) {
    unsigned long download_bytes = 0;
    long long install_bytes = 0;
    std::vector<std::pair<std::string, std::vector<std::string>>> licenses;

    // Installed packages grouped by ident, so each transaction step can find
    // its previous version without building a ResPoolProxy. Only collect the
    // idents referenced by the transaction; a full scan/sort of the installed
    // pool is wasteful when only a few packages are affected.
    std::unordered_set<IdentId> plan_idents;
    for (const auto& step : transaction.action()) {
        if (step.stepType() == zypp::sat::Transaction::TRANSACTION_IGNORE) {
            continue;
        }
        const zypp::sat::Solvable solv = step.satSolvable();
        if (solv) {
            plan_idents.insert(solv.ident().id());
        }
    }
    std::unordered_map<IdentId, std::vector<zypp::PoolItem>> installed_by_ident;
    if (!plan_idents.empty()) {
        const zypp::Repository system_repo =
            zypp::sat::Pool::instance().findSystemRepo();
        if (system_repo) {
            installed_by_ident.reserve(plan_idents.size());
            for (const auto& installed_solv : system_repo.solvables()) {
                if (!installed_solv) {
                    continue;
                }
                const IdentId ident = installed_solv.ident().id();
                if (plan_idents.find(ident) == plan_idents.end()) {
                    continue;
                }
                zypp::PoolItem item(installed_solv);
                if (item) {
                    installed_by_ident[ident].push_back(item);
                }
            }
            for (auto& [ident, items] : installed_by_ident) {
                (void)ident;
                if (items.size() > 1) {
                    std::sort(items.begin(), items.end(),
                              [](const zypp::PoolItem& lhs,
                                 const zypp::PoolItem& rhs) {
                                  return installed_before(lhs.satSolvable(),
                                                          rhs.satSolvable());
                              });
                }
            }
        }
    }

    Writer out;
    out.begin_object();
    out.string_field("id", plan_id);
    out.key("actions");
    out.begin_array();

    for (const auto& step : transaction.action()) {
        const auto type = step.stepType();
        if (type == zypp::sat::Transaction::TRANSACTION_IGNORE) {
            continue;
        }

        const zypp::sat::Solvable solv = step.satSolvable();
        std::string name;
        std::string arch;
        std::string version;
        std::string repo;
        std::string before;
        std::string after;
        std::string kind;
        bool has_before = false;
        bool has_after = false;

        if (solv) {
            name = solv.name();
            arch = solv.arch().asString();
            version = solv.edition().asString();
            repo = safe_repo_alias(solv);
        } else {
            name = step.ident().c_str();
            arch = step.arch().asString();
            version = step.edition().asString();
        }

        if (type == zypp::sat::Transaction::TRANSACTION_ERASE) {
            kind = "remove";
            before = version;
            has_before = true;
            if (solv) {
                try {
                    const unsigned long long size =
                        solv.lookupNumAttribute(zypp::sat::SolvAttr::installsize);
                    install_bytes -= static_cast<long long>(size);
                } catch (...) {
                }
            }
        } else {
            after = version;
            has_after = true;
            if (solv) {
                try {
                    download_bytes += solv.lookupNumAttribute(zypp::sat::SolvAttr::downloadsize);
                    install_bytes += static_cast<long long>(
                        solv.lookupNumAttribute(zypp::sat::SolvAttr::installsize));
                } catch (...) {
                }
            }

            const std::vector<zypp::PoolItem>* installed_items = nullptr;
            if (solv) {
                const auto found = installed_by_ident.find(solv.ident().id());
                if (found != installed_by_ident.end()) {
                    installed_items = &found->second;
                }
            }
            zypp::PoolItem installed;
            if (installed_items != nullptr) {
                for (const auto& item : *installed_items) {
                    if (item.status().transacts()) {
                        installed = item;
                        break;
                    }
                }
                if (!installed && !installed_items->empty()) {
                    installed = installed_items->front();
                }
            }
            if (installed) {
                before = installed->edition().asString();
                has_before = true;
                kind = (before == after) ? "reinstall" : "upgrade";
            } else {
                kind = "install";
            }

            if (solv) {
                try {
                    const std::string license = solv.licenseToConfirm();
                    if (!license.empty()) {
                        bool differs = true;
                        if (installed_items != nullptr && !installed_items->empty()) {
                            differs = false;
                            for (const auto& installed_item : *installed_items) {
                                std::string old_license;
                                try {
                                    old_license = installed_item.satSolvable()
                                                      .licenseToConfirm();
                                } catch (...) {
                                }
                                if (old_license != license) {
                                    differs = true;
                                    break;
                                }
                            }
                        }
                        if (differs) {
                            const bool product = solv.isKind(zypp::ResKind::product);
                            std::string kind_name = "package";
                            if (product) {
                                kind_name = "product";
                            } else if (solv.isKind(zypp::ResKind::patch)) {
                                kind_name = "patch";
                            } else if (solv.isKind(zypp::ResKind::pattern)) {
                                kind_name = "pattern";
                            }
                            bool requires_acceptance = true;
                            try {
                                requires_acceptance = solv.needToAcceptLicense();
                            } catch (...) {
                            }
                            std::string display_name = solv.name();
                            if (product) {
                                try {
                                    const std::string summary = solv.summary();
                                    if (!summary.empty()) {
                                        display_name = summary;
                                    }
                                } catch (...) {
                                }
                            }
                            Writer subject;
                            subject.begin_object();
                            subject.string_field("name", solv.name());
                            subject.string_field("kind", kind_name);
                            subject.boolean_field("product", product);
                            subject.boolean_field("requires_acceptance",
                                                  requires_acceptance);
                            subject.string_field("display_name", display_name);
                            subject.end_object();
                            auto entry = std::find_if(
                                licenses.begin(), licenses.end(),
                                [&](const std::pair<std::string,
                                                    std::vector<std::string>>& item) {
                                    return item.first == license;
                                });
                            if (entry == licenses.end()) {
                                licenses.emplace_back(
                                    license,
                                    std::vector<std::string>{subject.take()});
                            } else {
                                entry->second.push_back(subject.take());
                            }
                        }
                    }
                } catch (...) {
                }
            }
        }

        out.begin_object();
        out.string_field("kind", kind);
        out.string_field("name", name);
        out.string_field("arch", arch);
        out.string_field("repo", repo);
        out.key("version_before");
        if (has_before) {
            out.string(before);
        } else {
            out.null();
        }
        out.key("version_after");
        if (has_after) {
            out.string(after);
        } else {
            out.null();
        }
        out.boolean_field("requested",
                          is_requested(name, solv, requested_names));
        out.end_object();
    }
    // Source packages selected with `source-install --no-build-deps` are
    // installed outside the solver transaction; still report them in the plan.
    for (const auto& source : ctx.pending_source_packages) {
        if (!source) {
            continue;
        }
        const zypp::sat::Solvable solv = source->satSolvable();
        try {
            download_bytes += solv.lookupNumAttribute(zypp::sat::SolvAttr::downloadsize);
            install_bytes += static_cast<long long>(
                solv.lookupNumAttribute(zypp::sat::SolvAttr::installsize));
        } catch (...) {
        }
        out.begin_object();
        out.string_field("kind", "install");
        out.string_field("name", solv.name());
        out.string_field("arch", solv.arch().asString());
        out.string_field("repo", safe_repo_alias(solv));
        out.key("version_before");
        out.null();
        out.key("version_after");
        out.string(solv.edition().asString());
        out.boolean_field("requested", is_requested(solv.name(), solv, requested_names));
        out.end_object();
    }

    out.end_array();
    out.number_field("download_bytes", download_bytes);
    out.number_field("install_bytes", install_bytes);
    out.key("warnings");
    out.begin_array();
    for (const auto& warning : warnings) {
        out.string(warning);
    }
    out.end_array();
    out.key("licenses");
    out.begin_array();
    for (const auto& license : licenses) {
        out.begin_object();
        out.string_field("text", license.first);
        out.key("packages");
        out.begin_array();
        for (const auto& subject : license.second) {
            out.raw(subject);
        }
        out.end_array();
        out.end_object();
    }
    out.end_array();
    out.end_object();

    ctx.pending_download_bytes = download_bytes;
    ctx.pending_install_bytes = install_bytes;
    return out.take();
}

std::string resolver_problem_text(zypp::Resolver& resolver) {
    std::ostringstream out;
    const zypp::ResolverProblemList problems = resolver.problems();
    size_t index = 0;
    for (const auto& problem : problems) {
        if (index++ > 0) {
            out << "\n";
        }
        out << "- " << problem->description();
        if (!problem->details().empty()) {
            out << "\n  " << problem->details();
        }
        size_t solution_index = 0;
        for (const auto& solution : problem->solutions()) {
            out << "\n  solution " << ++solution_index << ": " << solution->description();
            if (!solution->details().empty()) {
                out << " (" << solution->details() << ")";
            }
        }
    }
    return out.str();
}

[[noreturn]] void throw_resolution_failure(zypp::Resolver& resolver) {
    const std::string details = resolver_problem_text(resolver);
    if (details.empty()) {
        throw zypp::Exception("dependency resolution failed");
    }
    throw zypp::Exception("dependency resolution failed:\n" + details);
}

std::string problem_json(const zypp::ResolverProblem& problem) {
    Writer out;
    out.begin_object();
    out.string_field("description", problem.description());
    out.string_field("details", problem.details());
    out.key("solutions");
    out.begin_array();
    for (const auto& solution : problem.solutions()) {
        out.begin_object();
        out.string_field("description", solution->description());
        out.string_field("details", solution->details());
        out.end_object();
    }
    out.end_array();
    out.end_object();
    return out.take();
}

template <typename SolveFn>
bool solve_with_prompts(zypp::Resolver& resolver, SolveFn&& solve_once,
                        saku_problem_cb callback, void* userdata) {
    constexpr int max_rounds = 20;
    for (int round = 0; round < max_rounds; ++round) {
        if (solve_once()) {
            return true;
        }

        const zypp::ResolverProblemList problems = resolver.problems();
        if (problems.empty() || callback == nullptr) {
            return false;
        }

        zypp::ProblemSolutionList selected;
        for (const auto& problem : problems) {
            const std::string json = problem_json(*problem);
            const int choice = callback(json.c_str(), userdata);
            if (choice < 0
                || static_cast<size_t>(choice) >= problem->solutions().size()) {
                return false;
            }
            auto it = problem->solutions().begin();
            std::advance(it, choice);
            selected.push_back(*it);
        }
        resolver.applySolutions(selected);
    }
    return false;
}

std::string resolve_request(saku_ctx& ctx, const std::string& action,
                            const std::vector<std::string>& specs,
                            const std::set<std::string>& from_repos, bool force,
                            const zypp::ResKind& kind, bool no_recommends,
                            bool clean_deps, int force_resolution, bool plan_only,
                            bool build_deps_only, bool no_build_deps,
                            bool oldpackage, bool replace_files,
                            bool allow_vendor_change,
                            saku_problem_cb problem_callback,
                            void* problem_userdata) {
    const auto start = Clock::now();
    const bool ignore_unknown = ctx.ignore_unknown;
    ctx.pending_source_packages.clear();
    ctx.pending_oldpackage = oldpackage;
    ctx.pending_replace_files = replace_files;
    cleanup_local_rpm_staging(ctx);
    // Removal only needs the installed packages, like zypper: loading every
    // repository cache adds no solvables the solver could use for a removal.
    if (action == "remove") {
        if (plan_only) {
            ensure_zypp(ctx);
            const auto load_start = Clock::now();
            if (load_target_resolvables_fast(ctx)) {
                timing("load_target", load_start);
            } else {
                ensure_target(ctx);
                load_target_resolvables(ctx);
            }
        } else {
            const auto target_start = Clock::now();
            ensure_target(ctx);
            timing("ensure_target", target_start);
            const auto load_start = Clock::now();
            load_target_resolvables(ctx);
            timing("load_target", load_start);
        }
    } else {
        load_repository_pool(ctx, false, plan_only);
    }
    timing("resolve.load_pool", start);

    ensure_zypp(ctx);
    zypp::Resolver_Ptr resolver = ctx.zypp->resolver();
    resolver->reset();
    resolver->setDefaultSolverFlags(true);
    if (no_recommends) {
        resolver->setOnlyRequires(true);
    }
    if (oldpackage) {
        resolver->setAllowDowngrade(true);
    }
    if (allow_vendor_change) {
        resolver->setAllowVendorChange(true);
    }
    if (action == "remove") {
        resolver->setCleandepsOnRemove(clean_deps);
        resolver->setForceResolve(force_resolution != -1 ? (force_resolution != 0) : true);
    } else if (force_resolution != -1) {
        resolver->setForceResolve(force_resolution != 0);
    }
    // Locks must be re-applied after Resolver::reset(), otherwise the reset
    // drops the lock status flags from the pool.
    zypp::Locks::instance().readAndApply();

    std::set<std::string> requested_names;
    std::vector<std::string> warnings;

    if (action == "install") {
        // Stage local .rpm files (e.g. `saku install ./pkg.rpm`) into a
        // temporary plaindir repository, mirroring zypper: the staged pool
        // items are then installed like repository packages, and their
        // dependencies still resolve from the configured repositories.
        std::map<std::string, zypp::PoolItem> local_items;
        std::set<std::string> staged_specs;
        bool staged_any = false;
        for (const auto& spec : specs) {
            if (!looks_like_rpm_file(spec) || !staged_specs.insert(spec).second) {
                continue;
            }
            stage_local_rpm(ctx, spec);
            staged_any = true;
        }
        if (staged_any) {
            load_local_rpm_repo(ctx);
            for (const auto& spec : specs) {
                if (looks_like_rpm_file(spec)) {
                    local_items.emplace(spec, find_local_rpm_item(ctx, spec));
                }
            }
        }

        for (const auto& spec : specs) {
            zypp::PoolItem local_item;
            zypp::PoolItem from_item;
            Selection selectable;
            const auto staged = local_items.find(spec);
            if (staged != local_items.end()) {
                local_item = staged->second;
                // Force the staged rpm as the candidate so a same-named
                // repository package with higher priority cannot shadow it.
                selectable = Selection::find(
                    zypp::ResKind::package, local_item.satSolvable().name());
                if (!selectable.exists) {
                    if (ignore_unknown) {
                        warnings.push_back("rpm package not found after staging: " + spec);
                        continue;
                    }
                    throw SakuException(SakuErrorKind::Generic,
                                        "rpm package not found after staging: " + spec);
                }
                selectable.set_candidate(local_item, zypp::ResStatus::USER);
            } else if (!from_repos.empty()) {
                from_item = find_from_repo_item(spec, kind, from_repos);
                if (!from_item) {
                    if (ignore_unknown) {
                        warnings.push_back(
                            "package/capability not found in specified repository: "
                            + spec);
                        continue;
                    }
                    throw SakuException(
                        SakuErrorKind::NotFound,
                        "package/capability not found in specified repository: " + spec);
                }
                selectable = Selection::find(from_item.satSolvable().kind(),
                                             from_item.satSolvable().name());
                if (!selectable.exists) {
                    throw SakuException(SakuErrorKind::NotFound, "package/capability not found: " + spec);
                }
            } else {
                selectable = find_selection(spec, false, kind);
            }
            if (!selectable.exists) {
                if (ignore_unknown) {
                    warnings.push_back("package/capability not found: " + spec);
                    continue;
                }
                throw SakuException(SakuErrorKind::NotFound, "package/capability not found: " + spec);
            }
            mark_requested(requested_names, selectable);

            zypp::PoolItem installed = selectable.installed_obj();
            if (selectable.has_locks()) {
                zypp::PoolItem target = from_item ? from_item : selectable.candidate_obj();
                if (!target) {
                    target = installed;
                }
                if (target) {
                    add_lock_require(*resolver, target);
                    continue;
                }
            }

            if (installed) {
                if (from_item && from_item->edition() < installed->edition()) {
                    if (force) {
                        throw zypp::Exception(
                            "package from specified repository is older than the installed "
                            "version: " + spec);
                    }
                    warnings.push_back("'" + spec
                                       + "' is already installed (use --force to reinstall)");
                    continue;
                }
                if (force) {
                    // --force on an installed package: reinstall the installed
                    // edition from a repository. setToBeInstalled() on the
                    // @System item is a no-op, so select the repo solvable
                    // explicitly. If a newer candidate exists, install it.
                    zypp::PoolItem candidate = from_item ? from_item : selectable.candidate_obj();
                    if (candidate && !candidate->isSystem()
                        && candidate->edition() > installed->edition()) {
                        selectable.set_on_system(candidate, zypp::ResStatus::USER);
                        continue;
                    }

                    zypp::PoolItem repo_item;
                    if (from_item && from_item->edition() == installed->edition()) {
                        repo_item = from_item;
                    }
                    if (local_item && !local_item->isSystem()
                        && local_item->edition() == installed->edition()) {
                        // Prefer the exact file given on the command line.
                        repo_item = local_item;
                    }
                    for (const auto& available : selectable.available) {
                        if (!repo_item && !available->isSystem()
                            && available->edition() == installed->edition()) {
                            repo_item = available;
                            break;
                        }
                    }
                    if (!repo_item && candidate && !candidate->isSystem()
                        && candidate->edition() == installed->edition()) {
                        repo_item = candidate;
                    }
                    if (!repo_item && local_item) {
                        // A staged rpm can also reinstall (or downgrade to)
                        // the exact file given on the command line.
                        selectable.set_candidate(local_item, zypp::ResStatus::USER);
                        local_item.status().setToBeInstalled(zypp::ResStatus::USER);
                        continue;
                    }
                    if (!repo_item) {
                        throw zypp::Exception(
                            "no repository package available to reinstall: " + spec);
                    }

                    selectable.set_candidate(repo_item, zypp::ResStatus::USER);
                    repo_item.status().setToBeInstalled(zypp::ResStatus::USER);
                    continue;
                }

                if (from_item) {
                    if (from_item->edition() <= installed->edition()) {
                        warnings.push_back("'" + spec
                                           + "' is already installed (use --force to reinstall)");
                        continue;
                    }
                    selectable.set_on_system(from_item, zypp::ResStatus::USER);
                    continue;
                }

                zypp::PoolItem candidate = selectable.candidate_obj();
                if (!candidate || candidate->edition() <= installed->edition()) {
                    warnings.push_back("'" + spec
                                       + "' is already installed (use --force to reinstall)");
                    continue;
                }
                selectable.set_on_system(candidate, zypp::ResStatus::USER);
                continue;
            }

            zypp::PoolItem candidate = from_item ? from_item : selectable.candidate_obj();
            if (!candidate) {
                throw SakuException(
                    SakuErrorKind::NotFound,
                    "package/capability has no installable candidate: " + spec);
            }
            selectable.set_on_system(candidate, zypp::ResStatus::USER);
        }

        if (!solve_with_prompts(*resolver, [&]() { return resolver->resolvePool(); },
                                problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else if (action == "patch") {
        if (specs.empty()) {
            // Apply every needed patch, like `zypper patch`. Optional patches
            // are skipped unless requested explicitly.
            std::unordered_map<IdentId, Selection> selections;
            for (const auto& solv : zypp::sat::Pool::instance().solvables()) {
                if (!solv || !solv.isKind(zypp::ResKind::patch)) {
                    continue;
                }
                const IdentId ident = solv.ident().id();
                auto [it, inserted] = selections.try_emplace(ident);
                Selection& selection = it->second;
                if (inserted) {
                    selection.kind = zypp::ResKind::patch;
                    selection.name = solv.name();
                    selection.exists = true;
                }
                selection.add_item(zypp::PoolItem(solv));
            }
            for (auto& [ident, selection] : selections) {
                (void)ident;
                selection.sort_items();
                if (!selection.is_needed()) {
                    continue;
                }
                zypp::PoolItem candidate = selection.candidate_obj();
                if (!candidate) {
                    continue;
                }
                try {
                    zypp::Patch::constPtr patch =
                        zypp::asKind<zypp::Patch>(candidate.satSolvable());
                    if (patch && patch->categoryEnum() == zypp::Patch::CAT_OPTIONAL) {
                        continue;
                    }
                } catch (...) {
                }
                mark_requested(requested_names, selection);
                if (selection.has_locks()) {
                    add_lock_require(*resolver, candidate);
                    continue;
                }
                selection.set_on_system(candidate, zypp::ResStatus::USER);
            }
        } else {
            for (const auto& spec : specs) {
                Selection selectable =
                    find_selection(spec, false, zypp::ResKind::patch);
                if (!selectable.exists) {
                    if (ignore_unknown) {
                        warnings.push_back("patch not found: " + spec);
                        continue;
                    }
                    throw SakuException(SakuErrorKind::NotFound, "patch not found: " + spec);
                }
                mark_requested(requested_names, selectable);
                if (selectable.is_satisfied()) {
                    warnings.push_back("patch '" + spec + "' is already applied");
                    continue;
                }
                zypp::PoolItem candidate = selectable.candidate_obj();
                if (!candidate) {
                    throw SakuException(SakuErrorKind::NotFound, "patch has no installable candidate: " + spec);
                }
                if (selectable.has_locks()) {
                    add_lock_require(*resolver, candidate);
                    continue;
                }
                selectable.set_on_system(candidate, zypp::ResStatus::USER);
            }
        }
        if (!solve_with_prompts(*resolver, [&]() { return resolver->resolvePool(); },
                                problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else if (action == "verify") {
        resolver->setSystemVerification(true);
        if (!solve_with_prompts(*resolver, [&]() { return resolver->resolvePool(); },
                                problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else if (action == "inr") {
        resolver->setIgnoreAlreadyRecommended(false);
        if (!solve_with_prompts(*resolver, [&]() { return resolver->resolvePool(); },
                                problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else if (action == "purge-kernels") {
        zypp::PurgeKernels purge;
        purge.markObsoleteKernels();
        if (!solve_with_prompts(*resolver, [&]() { return resolver->resolvePool(); },
                                problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else if (action == "removeptf") {
        // removeptf is install with the remove modifier: prefer replacing
        // dependants over removing them as well. Deselecting the PTF (rather
        // than forcing a conflict) lets the solver upgrade dependants to an
        // official update; locked packages go through a solver conflict.
        for (const auto& spec : specs) {
            Selection selectable = find_selection(spec, true, kind);
            if (!selectable.exists || !selectable.installed_obj()) {
                if (ignore_unknown) {
                    warnings.push_back("package/capability not installed: " + spec);
                    continue;
                }
                Selection known = find_selection(spec, false, kind);
                if (known.exists) {
                    warnings.push_back("package/capability not installed: " + spec);
                    continue;
                }
                throw SakuException(SakuErrorKind::NotFound,
                                    "package/capability not installed: " + spec);
            }
            mark_requested(requested_names, selectable);
            if (selectable.has_locks()) {
                add_lock_conflict(*resolver, selectable.installed_obj());
                continue;
            }
            selectable.installed_obj().status().setToBeUninstalled(zypp::ResStatus::USER);
        }
        if (!solve_with_prompts(*resolver, [&]() { return resolver->resolvePool(); },
                                problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else if (action == "source-install") {
        if (specs.empty()) {
            throw SakuException(SakuErrorKind::InvalidArgs,
                                "source-install requires a source package name");
        }
        resolver->setSolveSrcPackages(!no_build_deps);
        for (const auto& spec : specs) {
            Selection selectable = find_source_selection(spec);
            if (!selectable.exists) {
                if (ignore_unknown) {
                    warnings.push_back("source package not found: " + spec);
                    continue;
                }
                throw SakuException(SakuErrorKind::NotFound, "source package not found: " + spec);
            }
            zypp::PoolItem candidate = selectable.candidate_obj();
            if (!candidate) {
                if (ignore_unknown) {
                    warnings.push_back(
                        "source package has no installable candidate: " + spec);
                    continue;
                }
                throw SakuException(
                    SakuErrorKind::NotFound,
                    "source package has no installable candidate: " + spec);
            }
            mark_requested(requested_names, selectable);
            if (build_deps_only) {
                const zypp::Capabilities requires =
                    candidate.satSolvable().dep_requires();
                for (const auto& capability : requires) {
                    resolver->addRequire(capability);
                }
            } else if (no_build_deps) {
                // libzypp's solver skips source packages unless they are
                // explicitly solved; install this one standalone after commit.
                const zypp::SrcPackage::constPtr source =
                    zypp::asKind<zypp::SrcPackage>(candidate.satSolvable());
                if (!source) {
                    throw zypp::Exception(
                        "source package has no installable candidate: " + spec);
                }
                const bool duplicate = std::any_of(
                    ctx.pending_source_packages.begin(),
                    ctx.pending_source_packages.end(),
                    [&](const zypp::SrcPackage::constPtr& existing) {
                        return existing->satSolvable().ident() == candidate.satSolvable().ident();
                    });
                if (!duplicate) {
                    ctx.pending_source_packages.push_back(source);
                }
            } else if (!selectable.set_on_system(candidate, zypp::ResStatus::USER)) {
                throw zypp::Exception("cannot select source package: " + spec);
            }
        }
        if (!solve_with_prompts(*resolver, [&]() { return resolver->resolvePool(); },
                                problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else if (action == "remove") {
        // zypper forces resolution for remove by default: if removing a
        // package would break its dependents, remove those as well instead of
        // failing with a dependency problem.
        for (const auto& spec : specs) {
            Selection selectable = find_selection(spec, true, kind);
            if (!selectable.exists || !selectable.installed_obj()) {
                if (ignore_unknown) {
                    warnings.push_back("package/capability not installed: " + spec);
                    continue;
                }
                Selection known = find_selection(spec, false, kind);
                if (known.exists) {
                    warnings.push_back("package/capability not installed: " + spec);
                    continue;
                }
                throw SakuException(SakuErrorKind::NotFound,
                                    "package/capability not installed: " + spec);
            }
            mark_requested(requested_names, selectable);
            if (selectable.has_locks()) {
                add_lock_conflict(*resolver, selectable.installed_obj());
                continue;
            }
            selectable.installed_obj().status().setToBeUninstalled(zypp::ResStatus::USER);
        }

        if (!solve_with_prompts(*resolver, [&]() { return resolver->resolvePool(); },
                                problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else if (action == "update") {
        const auto update_from_repos = [&](const Selection& selectable) -> zypp::PoolItem {
            return selectable.update_from_repos(from_repos);
        };

        if (specs.empty() && from_repos.empty()) {
            resolver->doUpdate();
        } else if (specs.empty()) {
            const std::unordered_set<IdentId> installed_idents =
                idents_from_pool(kind, true);
            std::unordered_map<IdentId, Selection> selections;
            selections.reserve(installed_idents.size());
            for (const auto& solv : zypp::sat::Pool::instance().solvables()) {
                if (!solv || !solv.isKind(kind)) {
                    continue;
                }
                const IdentId ident = solv.ident().id();
                if (installed_idents.find(ident) == installed_idents.end()) {
                    continue;
                }
                auto [it, inserted] = selections.try_emplace(ident);
                Selection& selection = it->second;
                if (inserted) {
                    selection.kind = kind;
                    selection.name = solv.name();
                    selection.exists = true;
                }
                selection.add_item(zypp::PoolItem(solv));
            }
            for (auto& [ident, selectable] : selections) {
                (void)ident;
                selectable.sort_items();
                if (!selectable.installed_obj()) {
                    continue;
                }
                zypp::PoolItem update = update_from_repos(selectable);
                if (!update) {
                    continue;
                }
                if (selectable.has_locks()) {
                    add_lock_require(*resolver, update);
                    continue;
                }
                selectable.set_on_system(update, zypp::ResStatus::USER);
            }
            if (!solve_with_prompts(*resolver,
                                    [&]() { return resolver->resolvePool(); },
                                    problem_callback, problem_userdata)) {
                throw_resolution_failure(*resolver);
            }
        } else {
            for (const auto& spec : specs) {
                Selection selectable = find_selection(spec, true, kind);
                if (!selectable.exists) {
                    if (ignore_unknown) {
                        warnings.push_back("package/capability not found: " + spec);
                        continue;
                    }
                    throw SakuException(SakuErrorKind::NotFound, "package/capability not found: " + spec);
                }
                mark_requested(requested_names, selectable);
                if (selectable.has_locks()) {
                    zypp::PoolItem target =
                        from_repos.empty() ? selectable.update_candidate_obj()
                                           : update_from_repos(selectable);
                    if (!target) {
                        target = selectable.installed_obj();
                    }
                    if (target) {
                        add_lock_require(*resolver, target);
                    }
                    continue;
                }
                zypp::PoolItem update =
                    from_repos.empty() ? selectable.update_candidate_obj()
                                       : update_from_repos(selectable);
                if (update) {
                    selectable.set_on_system(update, zypp::ResStatus::USER);
                }
            }
            if (!solve_with_prompts(*resolver,
                                    [&]() { return resolver->resolvePool(); },
                                    problem_callback, problem_userdata)) {
                throw_resolution_failure(*resolver);
            }
        }
    } else if (action == "dup") {
        if (!from_repos.empty()) {
            for (const auto& alias : from_repos) {
                zypp::Repository repo = zypp::sat::Pool::instance().reposFind(alias);
                if (!repo) {
                    throw SakuException(SakuErrorKind::RepoNotFound,
                                        "repository not loaded: " + alias);
                }
                resolver->addUpgradeRepo(repo);
            }
            resolver->setIgnoreAlreadyRecommended(true);
            if (!solve_with_prompts(*resolver,
                                    [&]() { return resolver->resolvePool(); },
                                    problem_callback, problem_userdata)) {
                throw_resolution_failure(*resolver);
            }
        } else if (!solve_with_prompts(*resolver, [&]() { return resolver->doUpgrade(); },
                                       problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else {
        throw SakuException(SakuErrorKind::Generic, "unknown plan action: " + action);
    }

    ctx.pending_transaction = resolver->getTransaction();
    ctx.pending_plan_id = "zypp-" + std::to_string(ctx.next_plan++);
    timing("resolve.total", start);
    return plan_json(ctx, ctx.pending_transaction, ctx.pending_plan_id, requested_names, warnings);
}

struct ScopedKeyCallback {
    saku_detail::KeyRingBridge& bridge;

    ScopedKeyCallback(saku_detail::KeyRingBridge& bridge_r, saku_key_cb callback,
                      void* userdata)
        : bridge(bridge_r) {
        std::lock_guard<std::mutex> lock(bridge.mutex);
        bridge.callback = callback;
        bridge.userdata = userdata;
        bridge.rejected = false;
    }

    ~ScopedKeyCallback() {
        std::lock_guard<std::mutex> lock(bridge.mutex);
        bridge.callback = nullptr;
        bridge.userdata = nullptr;
    }
};

} // namespace

extern "C" {

const char* saku_bridge_version(void) {
    return "0.5.0";
}

namespace {

std::string option_text(const char* value) {
    return value != nullptr ? value : "";
}

} // namespace

saku_ctx* saku_open(const char* root, const saku_options* options,
                    char** error_out) {
    clear_error(error_out);

    try {
        auto ctx = std::make_unique<saku_ctx>();
        ctx->root = (root != nullptr && *root != '\0') ? root : "/";
        const char* releasever =
            options != nullptr ? options->releasever : nullptr;
        if (releasever != nullptr
            && ::setenv("ZYPP_REPO_RELEASEVER", releasever, 1) != 0) {
            throw saku_detail::SakuException(
                saku_detail::SakuErrorKind::Generic, "cannot set ZYPP_REPO_RELEASEVER");
        }
        const int gpg_auto_import_keys =
            options != nullptr ? options->gpg_auto_import_keys : 0;
        const int no_gpg_checks =
            options != nullptr ? options->no_gpg_checks : 0;
        ctx->key_bridge.auto_import_keys = gpg_auto_import_keys != 0;
        ctx->disable_repositories =
            options != nullptr && options->disable_repositories != 0;
        ctx->no_cd = options != nullptr && options->no_cd != 0;
        ctx->no_remote = options != nullptr && options->no_remote != 0;
        ctx->disable_system_resolvables =
            options != nullptr && options->disable_system_resolvables != 0;
        ctx->ignore_unknown =
            options != nullptr && options->ignore_unknown != 0;
        if (options != nullptr) {
            require_array_not_null(options->plus_content, options->plus_content_count,
                                   "plus_content");
            for (size_t i = 0; i < options->plus_content_count; ++i) {
                if (options->plus_content[i] != nullptr
                    && *options->plus_content[i] != '\0') {
                    ctx->plus_content.emplace_back(options->plus_content[i]);
                }
            }
        }
        const auto start = Clock::now();
        zypp::ZConfig::instance().announceSystemRoot(zypp::Pathname(ctx->root));
        if (no_gpg_checks != 0) {
            zypp::ZConfig::instance().setGpgCheck(false);
        }
        // Resolve repository/cache paths. Custom paths override libzypp's
        // defaults directly, mirroring zypper's RepoManagerOptions handling.
        ctx->repo_options = std::make_unique<zypp::RepoManagerOptions>(
            zypp::Pathname(ctx->root));
        if (options != nullptr) {
            const std::string repos_dir = option_text(options->repos_dir);
            const std::string services_dir = option_text(options->services_dir);
            const std::string cache_dir = option_text(options->cache_dir);
            const std::string raw_cache_dir = option_text(options->raw_cache_dir);
            const std::string solv_cache_dir = option_text(options->solv_cache_dir);
            const std::string pkg_cache_dir = option_text(options->pkg_cache_dir);
            if (!repos_dir.empty()) {
                ctx->repo_options->knownReposPath = zypp::Pathname(repos_dir);
            }
            if (!services_dir.empty()) {
                ctx->repo_options->knownServicesPath = zypp::Pathname(services_dir);
            }
            if (!cache_dir.empty()) {
                const zypp::Pathname base(cache_dir);
                zypp::ZConfig::instance().setRepoCachePath(base);
                ctx->repo_options->repoCachePath = base;
                ctx->repo_options->repoRawCachePath = base / "raw";
                ctx->repo_options->repoSolvCachePath = base / "solv";
                ctx->repo_options->repoPackagesCachePath = base / "packages";
            }
            if (!raw_cache_dir.empty()) {
                zypp::ZConfig::instance().setRepoMetadataPath(
                    zypp::Pathname(raw_cache_dir));
                ctx->repo_options->repoRawCachePath =
                    zypp::Pathname(raw_cache_dir);
            }
            if (!solv_cache_dir.empty()) {
                zypp::ZConfig::instance().setRepoSolvfilesPath(
                    zypp::Pathname(solv_cache_dir));
                ctx->repo_options->repoSolvCachePath =
                    zypp::Pathname(solv_cache_dir);
            }
            if (!pkg_cache_dir.empty()) {
                zypp::ZConfig::instance().setRepoPackagesPath(
                    zypp::Pathname(pkg_cache_dir));
                ctx->repo_options->repoPackagesCachePath =
                    zypp::Pathname(pkg_cache_dir);
            }
        }
        const char* const* plus_repos =
            options != nullptr ? options->plus_repos : nullptr;
        const size_t plus_repo_count =
            options != nullptr ? options->plus_repo_count : 0;
        require_array_not_null(plus_repos, plus_repo_count, "plus_repos");
        for (size_t i = 0; i < plus_repo_count; ++i) {
            const std::string uri =
                plus_repos != nullptr && plus_repos[i] != nullptr ? plus_repos[i] : "";
            ctx->temporary_repos.add(uri, *ctx->repo_options);
        }
        ctx->key_receiver.bridge = &ctx->key_bridge;
        ctx->key_receiver.connect();
        ctx->preload_receiver.bridge = &ctx->progress;
        ctx->install_receiver.bridge = &ctx->progress;
        ctx->remove_receiver.bridge = &ctx->progress;
        ctx->preload_receiver.connect();
        ctx->install_receiver.connect();
        ctx->remove_receiver.connect();
        timing("open", start);
        return ctx.release();
    } catch (const saku_detail::SakuException& e) {
        set_error(error_out, saku_detail::error_prefix(e.kind()) + e.asUserString());
    } catch (const zypp::Exception& e) {
        set_error(error_out, saku_detail::error_prefix(saku_detail::SakuErrorKind::Zypp)
                                 + e.asUserString());
    } catch (const std::exception& e) {
        set_error(error_out, e.what());
    } catch (...) {
        set_error(error_out, "unknown error while opening libzypp");
    }
    return nullptr;
}

void saku_close(saku_ctx* ctx) {
    delete ctx;
}

char* saku_repos(saku_ctx* ctx, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        zypp::RepoManager& manager = repo_manager(*ctx);
        apply_plus_content(*ctx);
        std::vector<std::string> entries;
        for (const auto& repo : all_repositories(*ctx, manager)) {
            if (repo_selected(*ctx, repo.alias())) {
                entries.push_back(repo_json(
                    repo,
                    ctx->plus_content_enabled.count(repo.alias()) != 0));
            }
        }
        std::sort(entries.begin(), entries.end());

        Writer out;
        out.begin_object();
        out.key("repos");
        out.begin_array();
        for (const auto& entry : entries) {
            out.raw(entry);
        }
        out.end_array();
        out.end_object();
        return out.take();
    });
}

char* saku_set_repo_filter(saku_ctx* ctx, const char* const* aliases, size_t alias_count,
                           char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        require_array_not_null(aliases, alias_count, "aliases");
        zypp::RepoManager& manager = repo_manager(*ctx);
        std::set<std::string> active;
        for (size_t i = 0; i < alias_count; ++i) {
            const std::string alias = aliases[i] != nullptr ? aliases[i] : "";
            if (!find_repository(*ctx, manager, alias)) {
                throw SakuException(SakuErrorKind::RepoNotFound,
                                    "repository not found: " + alias);
            }
            active.insert(alias);
        }
        ctx->has_repo_filter = !active.empty();
        ctx->active_repos = std::move(active);
        ctx->pool_loaded = false;
        return std::string("{}");
    });
}

char* saku_skip_repos(saku_ctx* ctx, const char* const* aliases, size_t alias_count,
                      char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        require_array_not_null(aliases, alias_count, "aliases");
        for (size_t i = 0; i < alias_count; ++i) {
            if (aliases[i] != nullptr && *aliases[i] != '\0') {
                ctx->skipped_repos.insert(aliases[i]);
            }
        }
        ctx->pool_loaded = false;
        return std::string("{}");
    });
}

char* saku_add_repo(saku_ctx* ctx, const char* alias, const char* name, const char* url,
                    const char* gpgkey, int enabled, int gpg_check, int priority,
                    int autorefresh, int keeppackages, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        zypp::RepoManager& manager = repo_manager(*ctx);
        const std::string repo_alias = alias != nullptr ? alias : "";
        if (repo_alias.empty()) {
            throw SakuException(SakuErrorKind::InvalidArgs,
                                "repository alias is required");
        }

        zypp::RepoInfo info;
        info.setAlias(repo_alias);
        info.setName((name != nullptr && *name != '\0') ? name : repo_alias);
        info.setBaseUrl(zypp::Url(url != nullptr ? url : ""));
        if (gpgkey != nullptr && *gpgkey != '\0') {
            info.setGpgKeyUrl(zypp::Url(gpgkey));
        }
        info.setEnabled(enabled != 0);
        info.setGpgCheck(gpg_check != 0);
        info.setPriority(priority > 0 ? static_cast<unsigned>(priority)
                                      : zypp::RepoInfo::defaultPriority());
        info.setAutorefresh(autorefresh != 0);
        info.setKeepPackages(keeppackages != 0);

        manager.addRepository(info, false);
        ctx->pool_loaded = false;
        ctx->plus_content_applied = false;
        const zypp::RepoInfo stored = manager.getRepo(repo_alias);
        return json_object_with_raw("repo", repo_json(stored));
    });
}

char* saku_modify_repo(saku_ctx* ctx, const char* alias, const char* name, int enabled,
                       int gpg_check, int priority, int autorefresh, int keeppackages,
                       char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        zypp::RepoManager& manager = repo_manager(*ctx);
        const std::string repo_alias = alias != nullptr ? alias : "";
        if (!manager.hasRepo(repo_alias)) {
            throw SakuException(SakuErrorKind::RepoNotFound,
                                "repository not found: " + repo_alias);
        }

        zypp::RepoInfo info = manager.getRepo(repo_alias);
        if (name != nullptr) {
            info.setName(name);
        }
        if (enabled >= 0) {
            info.setEnabled(enabled != 0);
        }
        if (gpg_check >= 0) {
            info.setGpgCheck(gpg_check != 0);
        }
        if (priority >= 0) {
            info.setPriority(priority > 0 ? static_cast<unsigned>(priority)
                                          : zypp::RepoInfo::defaultPriority());
        }
        if (autorefresh >= 0) {
            info.setAutorefresh(autorefresh != 0);
        }
        if (keeppackages >= 0) {
            info.setKeepPackages(keeppackages != 0);
        }

        manager.modifyRepository(repo_alias, info);
        const zypp::RepoInfo stored = manager.getRepo(repo_alias);
        ctx->pool_loaded = false;
        ctx->plus_content_applied = false;
        return json_object_with_raw("repo", repo_json(stored));
    });
}

char* saku_remove_repo(saku_ctx* ctx, const char* alias, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        zypp::RepoManager& manager = repo_manager(*ctx);
        const std::string repo_alias = alias != nullptr ? alias : "";
        if (!manager.hasRepo(repo_alias)) {
            throw SakuException(SakuErrorKind::RepoNotFound,
                                "repository not found: " + repo_alias);
        }
        manager.removeRepository(manager.getRepo(repo_alias));
        ctx->pool_loaded = false;
        ctx->plus_content_applied = false;
        return json_object_with_string("removed", repo_alias);
    });
}

char* saku_rename_repo(saku_ctx* ctx, const char* old_alias, const char* new_alias,
                       char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        zypp::RepoManager& manager = repo_manager(*ctx);
        const std::string from = old_alias != nullptr ? old_alias : "";
        const std::string to = new_alias != nullptr ? new_alias : "";
        if (to.empty()) {
            throw SakuException(SakuErrorKind::InvalidArgs,
                                "new repository alias must not be empty");
        }
        if (!manager.hasRepo(from)) {
            throw SakuException(SakuErrorKind::RepoNotFound,
                                "repository not found: " + from);
        }
        if (from != to && manager.hasRepo(to)) {
            throw SakuException(SakuErrorKind::AlreadyExists,
                                "repository already exists: " + to);
        }
        zypp::RepoInfo info = manager.getRepo(from);
        info.setAlias(to);
        manager.modifyRepository(from, info);
        const zypp::RepoInfo stored = manager.getRepo(to);
        ctx->pool_loaded = false;
        ctx->plus_content_applied = false;
        return json_object_with_raw("repo", repo_json(stored));
    });
}

char* saku_refresh_sources(saku_ctx* ctx, const char* const* aliases, size_t alias_count,
                           char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const auto targets = refresh_targets(*ctx, aliases, alias_count, false);
        return refresh_sources_json(*ctx, targets);
    });
}

char* saku_auto_refresh_sources(saku_ctx* ctx, const char* const* aliases,
                                size_t alias_count, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const auto targets = refresh_targets(*ctx, aliases, alias_count, true);
        return refresh_sources_json(*ctx, targets);
    });
}

char* saku_refresh_metadata(saku_ctx* ctx, const char* alias, const char* staged, int force,
                            saku_key_cb key_callback, void* key_userdata,
                            char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const auto start = Clock::now();
        // Initialize the target first so trusted keys already in the rpm
        // database are loaded into libzypp's trusted keyring before signature
        // verification asks about a repository key.
        ensure_target(*ctx);
        ScopedKeyCallback key_guard(ctx->key_bridge, key_callback, key_userdata);
        zypp::RepoManager& manager = repo_manager(*ctx);
        const auto targets = refresh_targets(*ctx, &alias, 1, false);
        if (targets.empty()) {
            throw SakuException(SakuErrorKind::RepoNotFound,
                                "repository ignored or unavailable: "
                                    + std::string(alias != nullptr ? alias : ""));
        }
        const zypp::RepoInfo repo = targets.front().repo;
        if (staged == nullptr || !refresh_from_staging(*ctx, manager, repo, staged)) {
            manager.refreshMetadata(repo, force != 0
                                              ? zypp::RepoManager::RefreshForced
                                              : zypp::RepoManager::RefreshIfNeededIgnoreDelay);
        }
        ctx->plus_content_applied = false;
        timing(("metadata." + repo.alias()).c_str(), start);
        return std::string("{}");
    });
}

char* saku_load_repo(saku_ctx* ctx, const char* alias, saku_key_cb key_callback,
                     void* key_userdata, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const auto start = Clock::now();
        ScopedKeyCallback key_guard(ctx->key_bridge, key_callback, key_userdata);
        zypp::RepoManager& manager = repo_manager(*ctx);
        const auto targets = refresh_targets(*ctx, &alias, 1, false);
        if (targets.empty()) {
            throw SakuException(SakuErrorKind::RepoNotFound,
                                "repository ignored or unavailable: "
                                    + std::string(alias != nullptr ? alias : ""));
        }
        const zypp::RepoInfo repo = targets.front().repo;
        // Re-evaluate `--plus-content` from the metadata just imported: a
        // scanned disabled repository whose content keywords did not match
        // stays out of the pool.
        apply_plus_content(*ctx);
        const bool active = ctx->disable_repositories
            ? true
            : repo.enabled()
                || ctx->plus_content_enabled.count(repo.alias()) != 0;
        if (!active) {
            ctx->plus_content_applied = false;
            return json_object_with_number("packages", static_cast<size_t>(0));
        }
        manager.buildCache(repo, zypp::RepoManager::BuildIfNeeded);
        manager.loadFromCache(repo);
        ctx->plus_content_applied = false;
        const size_t packages =
            zypp::sat::Pool::instance().reposFind(repo.alias()).solvablesSize();
        timing(("load." + repo.alias()).c_str(), start);
        return json_object_with_number("packages", packages);
    });
}

char* saku_build_cache(const char* root, const char* alias,
                       const saku_options* options, char** error_out) {
    return guarded(error_out, [&]() {
        // Constructing a RepoManager deletes cache directories it does not know,
        // such as metadata another process is just importing. Read-only mode
        // turns that off; it does not affect building the cache.
        zypp::zypp_readonly_hack::IWantIt();
        const zypp::Pathname root_path((root != nullptr && *root != '\0') ? root : "/");
        zypp::ZConfig::instance().announceSystemRoot(root_path);
        zypp::RepoManagerOptions rm_options(root_path);
        if (options != nullptr) {
            const std::string repos_dir = option_text(options->repos_dir);
            const std::string services_dir = option_text(options->services_dir);
            const std::string cache_dir = option_text(options->cache_dir);
            const std::string raw_cache_dir = option_text(options->raw_cache_dir);
            const std::string solv_cache_dir = option_text(options->solv_cache_dir);
            const std::string pkg_cache_dir = option_text(options->pkg_cache_dir);
            if (!repos_dir.empty()) {
                rm_options.knownReposPath = zypp::Pathname(repos_dir);
            }
            if (!services_dir.empty()) {
                rm_options.knownServicesPath = zypp::Pathname(services_dir);
            }
            if (!cache_dir.empty()) {
                const zypp::Pathname base(cache_dir);
                zypp::ZConfig::instance().setRepoCachePath(base);
                rm_options.repoCachePath = base;
                rm_options.repoRawCachePath = base / "raw";
                rm_options.repoSolvCachePath = base / "solv";
                rm_options.repoPackagesCachePath = base / "packages";
            }
            if (!raw_cache_dir.empty()) {
                zypp::ZConfig::instance().setRepoMetadataPath(
                    zypp::Pathname(raw_cache_dir));
                rm_options.repoRawCachePath = zypp::Pathname(raw_cache_dir);
            }
            if (!solv_cache_dir.empty()) {
                zypp::ZConfig::instance().setRepoSolvfilesPath(
                    zypp::Pathname(solv_cache_dir));
                rm_options.repoSolvCachePath = zypp::Pathname(solv_cache_dir);
            }
            if (!pkg_cache_dir.empty()) {
                zypp::ZConfig::instance().setRepoPackagesPath(
                    zypp::Pathname(pkg_cache_dir));
                rm_options.repoPackagesCachePath =
                    zypp::Pathname(pkg_cache_dir);
            }
        }
        zypp::RepoManager manager{std::move(rm_options)};
        manager.buildCache(manager.getRepo(alias != nullptr ? alias : ""),
                           zypp::RepoManager::BuildIfNeeded);
        return std::string("{}");
    });
}

char* saku_search(saku_ctx* ctx, const char* query, int search_descriptions,
                  int match_exact, int case_sensitive, int file_list,
                  int installed_only, const char* kind, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const bool system_only = installed_only != 0 && !ctx->has_repo_filter;
        if (system_only) {
            load_system_only(*ctx);
        } else {
            load_repository_pool(*ctx, true);
        }

        const zypp::ResKind res_kind = parse_kind(kind != nullptr ? kind : "package");
        const std::string needle = query != nullptr ? query : "";
        const bool glob = !match_exact
            && (needle.find('*') != std::string::npos
                || needle.find('?') != std::string::npos);

        std::unordered_set<IdentId> matched;
        MatchedSolvables matched_solvables;
        const bool direct_catalog = file_list == 0 && search_descriptions == 0;
        const auto collect = [&](const zypp::sat::SolvAttr& attr) {
            zypp::PoolQuery pool_query;
            pool_query.addKind(res_kind);
            if (match_exact != 0) {
                pool_query.setMatchExact();
            } else if (glob) {
                pool_query.setMatchGlob();
            } else {
                pool_query.setMatchSubstring();
            }
            pool_query.setCaseSensitive(case_sensitive != 0);
            if (file_list != 0
                && attr == zypp::sat::SolvAttr::filelist) {
                pool_query.setFilesMatchFullPath(true);
            }
            pool_query.addAttribute(attr, needle);
            for (const auto& solv : pool_query) {
                if (solv && solv.isKind(res_kind)) {
                    if (direct_catalog) {
                        matched_solvables.add(solv);
                    } else {
                        matched.insert(solv.ident().id());
                    }
                }
            }
        };
        if (file_list != 0) {
            collect(zypp::sat::SolvAttr::filelist);
        } else {
            collect(zypp::sat::SolvAttr::name);
        }
        if (search_descriptions != 0) {
            // Separate one-attribute queries let libsolv use its attribute
            // matcher instead of falling back to scanning every attribute.
            collect(zypp::sat::SolvAttr::summary);
            collect(zypp::sat::SolvAttr::description);
        }
        if (direct_catalog ? matched_solvables.empty() : matched.empty()) {
            return packages_json({});
        }

        // A name query returns every solvable sharing the matching ident, so
        // the catalog can be assembled without scanning the whole pool.
        FastCatalog catalog =
            direct_catalog
                ? build_catalog_from_matched(res_kind, matched_solvables, true)
                : build_catalog(res_kind, &matched, true);
        const std::set<std::string>* repos =
            system_only ? nullptr : repo_filter_for(*ctx);
        std::vector<PackageEntry> entries;
        entries.reserve(catalog.size());
        for (auto& [ident, entry] : catalog) {
            (void)ident;
            if (installed_only != 0 && !entry.installed) {
                continue;
            }
            const zypp::sat::Solvable selected =
                system_only
                    ? entry.installed
                    : (entry.candidate ? entry.candidate : entry.installed);
            if (!selected) {
                continue;
            }
            if (repos != nullptr
                && repos->find(safe_repo_alias(selected)) == repos->end()) {
                continue;
            }
            std::string json =
                package_entry_json(entry.name, res_kind, selected, entry.installed);
            entries.emplace_back(std::move(entry.name), std::move(json));
        }
        return packages_json(std::move(entries));
    });
}

char* saku_info(saku_ctx* ctx, const char* const* specs, size_t spec_count,
                int match_substrings, const char* kind, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        require_array_not_null(specs, spec_count, "specs");
        load_repository_pool(*ctx, true);

        const zypp::ResKind res_kind = parse_kind(kind != nullptr ? kind : "package");
        if (match_substrings != 0) {
            std::unordered_set<IdentId> wanted;
            MatchedSolvables matched_solvables;
            for (size_t i = 0; i < spec_count; ++i) {
                const std::string name = specs[i] != nullptr ? specs[i] : "";
                zypp::PoolQuery query;
                query.addKind(res_kind);
                if (name.find('*') != std::string::npos
                    || name.find('?') != std::string::npos) {
                    query.setMatchGlob();
                } else {
                    query.setMatchSubstring();
                }
                query.setCaseSensitive(false);
                query.addAttribute(zypp::sat::SolvAttr::name, name);
                std::vector<IdentId> idents =
                    unique_idents(query, res_kind, &matched_solvables);
                if (idents.empty()) {
                    if (ctx->ignore_unknown) {
                        continue;
                    }
                    throw SakuException(SakuErrorKind::NotFound, "package/capability not found: " + name);
                }
                for (const IdentId ident : idents) {
                    wanted.insert(ident);
                }
            }
            if (wanted.empty()) {
                return packages_json({});
            }
            FastCatalog catalog =
                build_catalog_from_matched(res_kind, matched_solvables, true);
            const std::set<std::string>* repos = repo_filter_for(*ctx);
            std::vector<PackageEntry> entries;
            entries.reserve(catalog.size());
            for (auto& [ident, entry] : catalog) {
                (void)ident;
                const zypp::sat::Solvable selected =
                    entry.candidate ? entry.candidate : entry.installed;
                if (!selected) {
                    continue;
                }
                if (repos != nullptr
                    && repos->find(safe_repo_alias(selected)) == repos->end()) {
                    continue;
                }
                std::string json =
                    package_entry_json(entry.name, res_kind, selected, entry.installed);
                entries.emplace_back(std::move(entry.name), std::move(json));
            }
            if (entries.empty() && !ctx->ignore_unknown) {
                throw SakuException(SakuErrorKind::NotFound, "package/capability not found");
            }
            return packages_json(std::move(entries));
        }
        std::vector<std::string> names;
        names.reserve(spec_count);
        std::vector<std::vector<IdentId>> idents_per_spec;
        idents_per_spec.reserve(spec_count);
        std::unordered_set<IdentId> wanted;
        MatchedSolvables exact_solvables;
        bool all_exact = true;

        for (size_t i = 0; i < spec_count; ++i) {
            const std::string name = specs[i] != nullptr ? specs[i] : "";
            std::vector<IdentId> idents;
            IdentId exact = 0;
            MatchedSolvables spec_solvables;
            if (exact_ident(res_kind, name, exact, &spec_solvables)) {
                idents.push_back(exact);
                if (all_exact) {
                    exact_solvables.append(spec_solvables);
                }
            } else {
                all_exact = false;
                idents = provided_idents(res_kind, name);
            }
            if (idents.empty()) {
                if (ctx->ignore_unknown) {
                    continue;
                }
                throw SakuException(SakuErrorKind::NotFound, "package/capability not found: " + name);
            }
            for (const IdentId ident : idents) {
                wanted.insert(ident);
            }
            names.push_back(name);
            idents_per_spec.push_back(std::move(idents));
        }
        if (names.empty()) {
            return packages_json({});
        }

        // Exact-name queries already yielded every solvable of each matched
        // ident; only provided capabilities need a full pool scan.
        FastCatalog catalog =
            all_exact
                ? build_catalog_from_matched(res_kind, exact_solvables, true)
                : build_catalog(res_kind, &wanted, true);
        const std::set<std::string>* repos = repo_filter_for(*ctx);
        std::vector<std::string> entries;
        entries.reserve(names.size());
        for (size_t i = 0; i < names.size(); ++i) {
            // Like Selectable::get() fallback: prefer the first provider with a
            // candidate, otherwise fall back to the first provider found.
            IdentId chosen = 0;
            for (const IdentId ident : idents_per_spec[i]) {
                const auto it = catalog.find(ident);
                if (it == catalog.end()) {
                    continue;
                }
                if (it->second.candidate) {
                    chosen = ident;
                    break;
                }
                if (chosen == 0) {
                    chosen = ident;
                }
            }
            if (chosen == 0) {
                if (ctx->ignore_unknown) {
                    continue;
                }
                throw SakuException(SakuErrorKind::NotFound, "package/capability not found: " + names[i]);
            }

            FastPackageEntry& entry = catalog.at(chosen);
            const zypp::sat::Solvable selected =
                entry.candidate ? entry.candidate : entry.installed;
            if (!selected) {
                if (ctx->ignore_unknown) {
                    continue;
                }
                throw SakuException(SakuErrorKind::NotFound, "package not found: " + names[i]);
            }
            if (repos != nullptr
                && repos->find(safe_repo_alias(selected)) == repos->end()) {
                if (ctx->ignore_unknown) {
                    continue;
                }
                throw SakuException(SakuErrorKind::NotFound, "package not found: " + names[i]);
            }
            entries.push_back(
                package_entry_json(entry.name, res_kind, selected, entry.installed));
        }
        Writer out;
        out.begin_object();
        out.key("packages");
        out.begin_array();
        for (const auto& entry : entries) {
            out.raw(entry);
        }
        out.end_array();
        out.end_object();
        return out.take();
    });
}

char* saku_what_provides(saku_ctx* ctx, const char* const* specs, size_t spec_count,
                         const char* kind, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        require_array_not_null(specs, spec_count, "specs");
        load_repository_pool(*ctx, true);

        const zypp::ResKind res_kind = parse_kind(kind != nullptr ? kind : "package");
        std::unordered_set<IdentId> idents;
        for (size_t i = 0; i < spec_count; ++i) {
            const std::string capability_text = specs[i] != nullptr ? specs[i] : "";
            if (capability_text.empty()) {
                throw SakuException(SakuErrorKind::InvalidArgs,
                                    "capability must not be empty");
            }
            zypp::Capability capability(capability_text);
            if (!capability) {
                throw SakuException(SakuErrorKind::InvalidArgs,
                                    "invalid capability: " + capability_text);
            }
            for (const IdentId ident : provided_idents(res_kind, capability_text)) {
                idents.insert(ident);
            }
        }
        FastCatalog catalog = build_catalog(res_kind, &idents, true);
        const std::set<std::string>* repos = repo_filter_for(*ctx);
        std::vector<PackageEntry> entries;
        entries.reserve(catalog.size());
        for (auto& [ident, entry] : catalog) {
            (void)ident;
            const zypp::sat::Solvable selected =
                entry.candidate ? entry.candidate : entry.installed;
            if (!selected) {
                continue;
            }
            if (repos != nullptr
                && repos->find(safe_repo_alias(selected)) == repos->end()) {
                continue;
            }
            std::string json =
                package_entry_json(entry.name, res_kind, selected, entry.installed);
            entries.emplace_back(std::move(entry.name), std::move(json));
        }
        return packages_json(std::move(entries));
    });
}

char* saku_packages(saku_ctx* ctx, int installed_only, int available_only, int updates_only,
                    int all_updates, const char* kind, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const zypp::ResKind res_kind = parse_kind(kind != nullptr ? kind : "package");
        const bool allow_vendor_change =
            zypp::ZConfig::instance().solver_allowVendorChange();

        // Installed-only listing only needs the system repository.
        if (installed_only != 0 && available_only == 0 && updates_only == 0
            && !ctx->has_repo_filter) {
            load_system_only(*ctx);
            FastCatalog catalog = build_catalog(res_kind, nullptr, false);
            std::vector<PackageJsonRef> refs;
            refs.reserve(catalog.size());
            for (auto& [ident, entry] : catalog) {
                (void)ident;
                if (!entry.installed) {
                    continue;
                }
                refs.push_back({&entry.name, entry.installed, entry.installed});
            }
            return packages_json_refs(res_kind, refs);
        }

        load_repository_pool(*ctx, true);
        const std::set<std::string>* repos = repo_filter_for(*ctx);

        // Walk the pool directly for updates instead of building a
        // PoolQuery over every package, and only inspect installed items.
        if (updates_only) {
            if (available_only && !installed_only) {
                return packages_json({});
            }
            FastCatalog catalog = build_catalog(res_kind, nullptr, true);
            std::vector<PackageJsonRef> refs;
            refs.reserve(catalog.size());
            for (auto& [ident, entry] : catalog) {
                (void)ident;
                zypp::sat::Solvable update;
                if (all_updates != 0) {
                    if (!entry.installed || !entry.highest_available
                        || zypp::sat::compareByNVRA(entry.installed,
                                                   entry.highest_available)
                               >= 0) {
                        continue;
                    }
                    update = entry.highest_available;
                } else {
                    update = entry.update_candidate(allow_vendor_change);
                    if (!update) {
                        continue;
                    }
                }
                if (repos != nullptr
                    && repos->find(safe_repo_alias(update)) == repos->end()) {
                    continue;
                }
                refs.push_back({&entry.name, update, entry.installed});
            }
            return packages_json_refs(res_kind, refs);
        }

        std::unordered_set<IdentId> idents;
        if (installed_only) {
            idents = idents_from_pool(res_kind, true);
        } else if (available_only) {
            idents = idents_from_pool(res_kind, false);
        }
        const std::unordered_set<IdentId>* filter =
            (installed_only || available_only) ? &idents : nullptr;
        FastCatalog catalog = build_catalog(res_kind, filter, true);
        std::vector<PackageJsonRef> refs;
        refs.reserve(catalog.size());
        for (auto& [ident, entry] : catalog) {
            (void)ident;
            if (installed_only && !entry.installed) {
                continue;
            }
            if (available_only && !entry.available_best) {
                continue;
            }
            const zypp::sat::Solvable selected =
                installed_only != 0 && !ctx->has_repo_filter
                    ? entry.installed
                    : (entry.candidate ? entry.candidate : entry.installed);
            if (!selected) {
                continue;
            }
            if (repos != nullptr
                && repos->find(safe_repo_alias(selected)) == repos->end()) {
                continue;
            }
            refs.push_back({&entry.name, selected, entry.installed});
        }
        return packages_json_refs(res_kind, refs);
    });
}

char* saku_patches(saku_ctx* ctx, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        load_repository_pool(*ctx, false, true);

        std::unordered_map<IdentId, Selection> selections;
        for (const auto& solv : zypp::sat::Pool::instance().solvables()) {
            if (!solv || !solv.isKind(zypp::ResKind::patch)) {
                continue;
            }
            const IdentId ident = solv.ident().id();
            auto [it, inserted] = selections.try_emplace(ident);
            Selection& selection = it->second;
            if (inserted) {
                selection.kind = zypp::ResKind::patch;
                selection.name = solv.name();
                selection.exists = true;
            }
            selection.add_item(zypp::PoolItem(solv));
        }

        std::vector<PackageEntry> entries;
        const std::set<std::string>* repos = repo_filter_for(*ctx);
        for (auto& [ident, selectable] : selections) {
            (void)ident;
            selectable.sort_items();
            zypp::PoolItem selected = selectable.candidate_obj();
            if (!selected) {
                selected = selectable.installed_obj();
            }
            if (!selected) {
                continue;
            }
            const std::string repo = safe_repo_alias(selected.satSolvable());
            if (repos != nullptr && repos->find(repo) == repos->end()) {
                continue;
            }

            std::string category;
            std::string severity;
            std::string summary;
            std::string references_json = "[]";
            bool reboot_required = false;
            try {
                zypp::Patch::constPtr patch =
                    zypp::asKind<zypp::Patch>(selected.satSolvable());
                if (patch) {
                    category = patch->category();
                    severity = patch->severity();
                    reboot_required = patch->rebootSuggested();
                    Writer refs;
                    refs.begin_array();
                    for (auto it = patch->referencesBegin();
                         it != patch->referencesEnd(); ++it) {
                        refs.begin_object();
                        refs.string_field("type", it.type());
                        refs.string_field("id", it.id());
                        refs.string_field("title", it.title());
                        refs.string_field("href", it.href());
                        refs.end_object();
                    }
                    refs.end_array();
                    references_json = refs.take();
                }
            } catch (...) {
            }
            try {
                summary = selected->lookupStrAttribute(zypp::sat::SolvAttr::summary);
            } catch (...) {
            }

            const bool installed = selectable.installed_obj() ? true : false;
            const bool needed = selectable.is_broken() || selectable.is_needed();
            std::string status;
            if (selectable.is_unwanted()) {
                status = "unwanted";
            } else if (selectable.is_broken()) {
                status = "needed";
            } else if (selectable.is_satisfied()) {
                status = "applied";
            } else if (!selectable.is_relevant()) {
                status = "not-needed";
            } else {
                status = "undetermined";
            }

            Writer out;
            out.begin_object();
            out.string_field("name", selectable.name);
            out.string_field("version", selected->edition().asString());
            out.string_field("arch", selected->arch().asString());
            out.string_field("repo", repo);
            out.string_field("category", category);
            out.string_field("severity", severity);
            out.string_field("status", status);
            out.boolean_field("needed", needed);
            out.boolean_field("installed", installed);
            out.boolean_field("reboot_required", reboot_required);
            out.raw_field("references", references_json);
            out.string_field("summary", summary);
            out.end_object();
            entries.emplace_back(selectable.name, out.take());
        }
        return patches_json(std::move(entries));
    });
}

char* saku_resolve(saku_ctx* ctx, const char* action, const char* const* specs,
                   size_t spec_count, const char* const* from_repos, size_t from_repo_count,
                   int force, const char* kind, int no_recommends, int clean_deps,
                   int force_resolution, int plan_only, int build_deps_only,
                   int no_build_deps, int oldpackage, int replace_files,
                   int allow_vendor_change, saku_problem_cb problem_callback,
                   void* problem_userdata, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        require_array_not_null(specs, spec_count, "specs");
        require_array_not_null(from_repos, from_repo_count, "from_repos");
        std::vector<std::string> spec_list;
        spec_list.reserve(spec_count);
        for (size_t i = 0; i < spec_count; ++i) {
            spec_list.emplace_back(specs[i] != nullptr ? specs[i] : "");
        }
        std::set<std::string> from_set;
        for (size_t i = 0; i < from_repo_count; ++i) {
            if (from_repos[i] != nullptr && *from_repos[i] != '\0') {
                from_set.insert(from_repos[i]);
            }
        }
        return resolve_request(*ctx, action != nullptr ? action : "", spec_list, from_set,
                               force != 0, parse_kind(kind != nullptr ? kind : "package"),
                               no_recommends != 0, clean_deps != 0, force_resolution,
                               plan_only != 0, build_deps_only != 0, no_build_deps != 0,
                               oldpackage != 0, replace_files != 0,
                               allow_vendor_change != 0,
                               problem_callback, problem_userdata);
    });
}

char* saku_downloads(saku_ctx* ctx, const char* plan_id, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const std::string requested = plan_id != nullptr ? plan_id : "";
        if (requested.empty() || requested != ctx->pending_plan_id) {
            throw SakuException(SakuErrorKind::Generic,
                                "transaction plan not found: " + requested);
        }

        struct RepoDownloadInfo {
            // Base origins already with repo.path() appended.
            std::vector<zypp::Url> bases;
            // Plain mirrorlist/metalink URL for Rust to resolve, if any.
            std::string mirrorlist;
            // Repository path below each mirror origin.
            std::string path;
        };
        std::map<std::string, RepoDownloadInfo> repo_info;
        std::vector<std::string> files;
        for (const auto& step : ctx->pending_transaction.action()) {
            if (step.stepType() != zypp::sat::Transaction::TRANSACTION_INSTALL
                && step.stepType() != zypp::sat::Transaction::TRANSACTION_MULTIINSTALL) {
                continue;
            }
            const zypp::sat::Solvable solv = step.satSolvable();
            if (!solv || solv.kind() != zypp::ResKind::package) {
                continue;
            }
            const zypp::OnMediaLocation location = solv.lookupLocation();
            using saku_detail::checksum_type;
            using saku_detail::checksum_value;
            const zypp::CheckSum checksum = location.checksum();
            if (checksum_value(checksum).empty() || location.medianr() > 1) {
                continue;
            }

            const zypp::RepoInfo repo = solv.repoInfo();
            auto info = repo_info.find(repo.alias());
            if (info == repo_info.end()) {
                RepoDownloadInfo computed;
                computed.path = repo.path().asString();
                const zypp::Url mirror = repo.mirrorListUrl();
                const bool has_mirror = mirror.isValid() && !mirror.asString().empty();
                std::vector<zypp::Url> usable;
                if (has_mirror && is_plain_http(mirror)) {
                    // Let Rust fetch the mirrorlist once and append its mirrors.
                    computed.mirrorlist = mirror.asString();
                    for (const auto& base : repo.baseUrls()) {
                        if (is_plain_http(base)) {
                            usable.push_back(nearest_url(base));
                            usable.back().appendPathName(repo.path());
                        }
                    }
                } else {
                    // Base URLs and any libzypp-resolved mirrors; looking them
                    // up may query a mirror list libzypp has to handle itself.
                    for (const auto& origin : repo.repoOrigins()) {
                        for (const auto& endpoint : origin) {
                            if (is_plain_http(endpoint.url())) {
                                usable.push_back(nearest_url(endpoint.url()));
                                usable.back().appendPathName(repo.path());
                            }
                        }
                    }
                }
                computed.bases = std::move(usable);
                info = repo_info.emplace(repo.alias(), std::move(computed)).first;
            }
            if (info->second.bases.empty() && info->second.mirrorlist.empty()) {
                continue;
            }

            const zypp::Pathname relative =
                zypp::repo::RepoMediaAccess::mapToCachePath(repo, location);
            Writer entry;
            entry.begin_object();
            entry.string_field("name", location.filename().basename());
            entry.key("urls");
            entry.begin_array();
            for (const auto& base : info->second.bases) {
                zypp::Url url = base;
                url.appendPathName(location.filename());
                entry.string(url.asString());
            }
            entry.end_array();
            entry.string_field("repo", repo.alias());
            entry.string_field("location", location.filename().asString());
            entry.string_field("cached", (repo.packagesPath() / relative).asString());
            entry.string_field("target", (repo.predownloadPath() / relative).asString());
            entry.string_field("checksum_type", checksum_type(checksum));
            entry.string_field("checksum", checksum_value(checksum));
            entry.number_field("size", static_cast<long long>(location.downloadSize()));
            entry.end_object();
            files.push_back(entry.take());
        }
        Writer out;
        out.begin_object();
        out.raw_field("settings", download_settings_json(*ctx));
        out.key("repos");
        out.begin_object();
        for (const auto& [alias, info] : repo_info) {
            out.key(alias);
            out.begin_object();
            out.key("mirrorlist");
            if (info.mirrorlist.empty()) {
                out.null();
            } else {
                out.string(info.mirrorlist);
            }
            out.string_field("path", info.path);
            out.end_object();
        }
        out.end_object();
        out.key("files");
        out.begin_array();
        for (const auto& file : files) {
            out.raw(file);
        }
        out.end_array();
        out.end_object();
        return out.take();
    });
}

char* saku_commit(saku_ctx* ctx, const char* plan_id, int dry_run, int download_only,
                  const char* download_mode, saku_key_cb key_callback, void* key_userdata,
                  saku_progress_cb callback, void* userdata, char** error_out) {
    (void)callback;
    (void)userdata;

    return guarded(error_out, [&]() {
        require_ctx(ctx);
        const std::string requested = plan_id != nullptr ? plan_id : "";
        if (requested.empty() || requested != ctx->pending_plan_id) {
            throw SakuException(SakuErrorKind::Generic,
                                "transaction plan not found: " + requested);
        }
        ScopedKeyCallback key_guard(ctx->key_bridge, key_callback, key_userdata);

        const size_t actions = ctx->pending_transaction.actionSize()
            + ctx->pending_source_packages.size();
        const unsigned long download_bytes = ctx->pending_download_bytes;
        const long long install_bytes = ctx->pending_install_bytes;
        bool reboot_required = false;
        const NeedRebootRules need_reboot = need_reboot_rules(*ctx);
        for (const auto& step : ctx->pending_transaction.action()) {
            const zypp::sat::Solvable solv = step.satSolvable();
            if (!solv) {
                continue;
            }
            if (need_reboot.matches(solv)) {
                reboot_required = true;
            }
            if (solv.kind() == zypp::ResKind::patch) {
                try {
                    zypp::Patch::constPtr patch = zypp::asKind<zypp::Patch>(solv);
                    if (patch && patch->rebootSuggested()) {
                        reboot_required = true;
                    }
                } catch (...) {
                }
            }
        }

        ctx->progress.install_current = 0;
        ctx->progress.install_total = 0;
        ctx->progress.remove_current = 0;
        ctx->progress.remove_total = 0;
        for (const auto& step : ctx->pending_transaction.action()) {
            if (step.stepType() == zypp::sat::Transaction::TRANSACTION_ERASE) {
                ctx->progress.remove_total++;
            } else if (step.stepType() != zypp::sat::Transaction::TRANSACTION_IGNORE) {
                ctx->progress.install_total++;
            }
        }
        ctx->progress.install_total += ctx->pending_source_packages.size();
        struct ProgressGuard {
            saku_detail::ProgressBridge& bridge;
            ProgressGuard(saku_detail::ProgressBridge& bridge_r,
                          saku_progress_cb callback_r, void* userdata_r)
                : bridge(bridge_r) {
                std::lock_guard<std::mutex> lock(bridge.mutex);
                bridge.callback = callback_r;
                bridge.userdata = userdata_r;
            }
            ~ProgressGuard() {
                std::lock_guard<std::mutex> lock(bridge.mutex);
                bridge.callback = nullptr;
                bridge.userdata = nullptr;
            }
        } guard{ctx->progress, callback, userdata};

        zypp::ZYppCommitPolicy policy;
        const std::string mode_str = download_mode != nullptr ? download_mode : "default";
        zypp::DownloadMode mode = zypp::DownloadDefault;
        if (download_only != 0 || mode_str == "only") {
            mode = zypp::DownloadOnly;
        } else if (mode_str == "in-advance") {
            mode = zypp::DownloadInAdvance;
        } else if (mode_str == "in-heaps") {
            mode = zypp::DownloadInHeaps;
        } else if (mode_str == "as-needed") {
            mode = zypp::DownloadAsNeeded;
        }
        const bool dry = dry_run != 0 || download_only != 0
            || mode == zypp::DownloadOnly;
        policy.dryRun(dry);
        policy.downloadMode(mode);
        policy.syncPoolAfterCommit(false);
        zypp::target::rpm::RpmInstFlags inst_flags = policy.rpmInstFlags();
        if (ctx->pending_oldpackage) {
            policy.allowDowngrade(true);
            inst_flags.setFlag(zypp::target::rpm::RPMINST_ALLOWDOWNGRADE);
        }
        if (ctx->pending_replace_files) {
            inst_flags.setFlag(zypp::target::rpm::RPMINST_REPLACEFILES);
        }
        policy.rpmInstFlags(inst_flags);

        ensure_zypp(*ctx);
        ensure_target(*ctx);
        const auto commit_start = Clock::now();
        zypp::ZYppCommitResult result = [&]() {
            try {
                return ctx->zypp->commit(policy);
            } catch (const zypp::Exception& e) {
                throw SakuException(SakuErrorKind::Commit, e.asUserString());
            } catch (const std::exception& e) {
                throw SakuException(SakuErrorKind::Commit, e.what());
            }
        }();
        timing("commit", commit_start);
        if (!result.allDone() && !(dry && result.noError())) {
            std::ostringstream detail;
            detail << "transaction commit failed";
            const zypp::sat::Transaction& trans = result.transaction();
            bool first = true;
            for (auto it = trans.actionBegin(~zypp::sat::Transaction::STEP_DONE);
                 it != trans.actionEnd(); ++it) {
                detail << (first ? ": " : ", ");
                first = false;
                if (it->satSolvable()) {
                    detail << it->satSolvable().asString();
                } else {
                    detail << it->ident() << "-" << it->edition() << "." << it->arch();
                }
                detail << " (" << it->stepStage() << ")";
            }
            throw SakuException(SakuErrorKind::Commit, detail.str());
        }
        // Clear pending plan and staging as soon as the binary RPM commit
        // succeeds so a failure during source package installation does not
        // leave the committed plan marked pending.
        ctx->pending_plan_id.clear();
        ctx->pending_oldpackage = false;
        ctx->pending_replace_files = false;
        ctx->pool_loaded = false;
        // The staged local rpms are now either installed or copied into the
        // packages cache; the temporary repository is no longer needed.
        cleanup_local_rpm_staging(*ctx);

        if (dry_run == 0 && !ctx->pending_source_packages.empty()) {
            // Mirrors zypper's install_src_pkgs(): --download-only retrieves
            // the source rpm, otherwise rpm installs it (source packages are
            // install-only and never part of the target transaction).
            for (const auto& source : ctx->pending_source_packages) {
                if (!source) {
                    continue;
                }
                if (download_only != 0 || mode == zypp::DownloadOnly) {
                    zypp::ManagedFile localfile = ctx->zypp->provideSrcPackage(source);
                    (void)localfile;
                } else {
                    ctx->zypp->installSrcPackage(source);
                }
            }
        }
        ctx->pending_source_packages.clear();

        Writer out;
        out.begin_object();
        out.string_field("plan_id", requested);
        out.number_field("actions", actions);
        out.number_field("download_bytes", download_bytes);
        out.number_field("install_bytes", install_bytes);
        out.boolean_field("reboot_required", reboot_required);
        out.end_object();
        return out.take();
    });
}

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

char* saku_services(saku_ctx* ctx, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        std::vector<std::string> entries;
        zypp::RepoManager& manager = repo_manager(*ctx);
        std::map<std::string, unsigned> service_priorities;
        for (auto it = manager.repoBegin(); it != manager.repoEnd(); ++it) {
            const std::string& svc = it->service();
            if (svc.empty()) {
                continue;
            }
            const unsigned prio = it->priority();
            auto found = service_priorities.find(svc);
            if (found == service_priorities.end() || prio < found->second) {
                service_priorities[svc] = prio;
            }
        }
        for (auto it = manager.serviceBegin(); it != manager.serviceEnd(); ++it) {
            auto found = service_priorities.find(it->alias());
            const unsigned prio = found != service_priorities.end()
                ? found->second
                : zypp::RepoInfo::defaultPriority();
            entries.push_back(service_json(*it, prio));
        }
        std::sort(entries.begin(), entries.end());
        Writer out;
        out.begin_object();
        out.key("services");
        out.begin_array();
        for (const auto& entry : entries) {
            out.raw(entry);
        }
        out.end_array();
        out.end_object();
        return out.take();
    });
}

char* saku_add_service(saku_ctx* ctx, const char* alias, const char* name,
                       const char* url, int enabled, int autorefresh, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        zypp::RepoManager& manager = repo_manager(*ctx);
        const std::string service_alias = alias != nullptr ? alias : "";
        const std::string service_url = url != nullptr ? url : "";
        if (service_alias.empty()) {
            throw SakuException(SakuErrorKind::InvalidArgs,
                                "service alias is required");
        }
        if (service_url.empty()) {
            throw SakuException(SakuErrorKind::InvalidArgs,
                                "service URL is required");
        }
        if (manager.hasService(service_alias)) {
            throw SakuException(SakuErrorKind::AlreadyExists,
                                "service already exists: " + service_alias);
        }
        manager.addService(service_alias, zypp::Url(service_url));
        zypp::ServiceInfo info = manager.getService(service_alias);
        if (name != nullptr && *name != '\0') {
            info.setName(name);
        }
        info.setEnabled(enabled != 0);
        info.setAutorefresh(autorefresh != 0);
        if (info.type() == zypp::repo::ServiceType::NONE) {
            const bool plugin = service_url.rfind("plugin:", 0) == 0;
            info.setType(plugin ? zypp::repo::ServiceType::PLUGIN
                                : zypp::repo::ServiceType::RIS);
        }
        manager.modifyService(service_alias, info);
        return json_object_with_raw("service",
                                    service_json(manager.getService(service_alias)));
    });
}

char* saku_modify_service(saku_ctx* ctx, const char* alias, const char* name,
                          int enabled, int autorefresh,
                          const char* const* ar_to_enable, size_t ar_to_enable_count,
                          const char* const* ar_to_disable, size_t ar_to_disable_count,
                          const char* const* rr_to_enable, size_t rr_to_enable_count,
                          const char* const* rr_to_disable, size_t rr_to_disable_count,
                          int cl_to_enable, int cl_to_disable, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        require_array_not_null(ar_to_enable, ar_to_enable_count, "ar_to_enable");
        require_array_not_null(ar_to_disable, ar_to_disable_count, "ar_to_disable");
        require_array_not_null(rr_to_enable, rr_to_enable_count, "rr_to_enable");
        require_array_not_null(rr_to_disable, rr_to_disable_count, "rr_to_disable");
        zypp::RepoManager& manager = repo_manager(*ctx);
        const std::string service_alias = alias != nullptr ? alias : "";
        if (!manager.hasService(service_alias)) {
            throw SakuException(SakuErrorKind::InvalidArgs,
                                "service not found: " + service_alias);
        }
        zypp::ServiceInfo info = manager.getService(service_alias);
        if (name != nullptr) {
            info.setName(name);
        }
        if (enabled >= 0) {
            info.setEnabled(enabled != 0);
        }
        if (autorefresh >= 0) {
            info.setAutorefresh(autorefresh != 0);
        }
        if (cl_to_enable != 0) {
            info.clearReposToEnable();
        }
        if (cl_to_disable != 0) {
            info.clearReposToDisable();
        }
        for (size_t i = 0; i < ar_to_enable_count; ++i) {
            if (ar_to_enable[i] != nullptr && *ar_to_enable[i] != '\0') {
                info.addRepoToEnable(ar_to_enable[i]);
            }
        }
        for (size_t i = 0; i < ar_to_disable_count; ++i) {
            if (ar_to_disable[i] != nullptr && *ar_to_disable[i] != '\0') {
                info.addRepoToDisable(ar_to_disable[i]);
            }
        }
        for (size_t i = 0; i < rr_to_enable_count; ++i) {
            if (rr_to_enable[i] != nullptr && *rr_to_enable[i] != '\0') {
                info.delRepoToEnable(rr_to_enable[i]);
            }
        }
        for (size_t i = 0; i < rr_to_disable_count; ++i) {
            if (rr_to_disable[i] != nullptr && *rr_to_disable[i] != '\0') {
                info.delRepoToDisable(rr_to_disable[i]);
            }
        }
        manager.modifyService(service_alias, info);
        return json_object_with_raw("service",
                                    service_json(manager.getService(service_alias)));
    });
}

char* saku_remove_service(saku_ctx* ctx, const char* alias, char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        zypp::RepoManager& manager = repo_manager(*ctx);
        const std::string service_alias = alias != nullptr ? alias : "";
        if (!manager.hasService(service_alias)) {
            throw SakuException(SakuErrorKind::InvalidArgs,
                                "service not found: " + service_alias);
        }
        manager.removeService(service_alias);
        return json_object_with_string("removed", service_alias);
    });
}

char* saku_refresh_services(saku_ctx* ctx, int force, int restore_status,
                            char** error_out) {
    return guarded(error_out, [&]() {
        require_ctx(ctx);
        zypp::RepoManager& manager = repo_manager(*ctx);
        zypp::RepoManager::RefreshServiceOptions options;
        if (force != 0) {
            options.setFlag(zypp::RepoManager::RefreshService_forceRefresh);
        }
        if (restore_status != 0) {
            options.setFlag(zypp::RepoManager::RefreshService_restoreStatus);
        }
        manager.refreshServices(options);
        ctx->pool_loaded = false;
        ctx->plus_content_applied = false;
        Writer out;
        out.begin_object();
        out.boolean_field("refreshed", true);
        out.end_object();
        return out.take();
    });
}

void saku_string_free(char* value) {
    std::free(value);
}

} // extern "C"
