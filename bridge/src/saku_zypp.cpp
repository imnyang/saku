#include "saku_zypp.h"

#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <list>
#include <map>
#include <memory>
#include <mutex>
#include <new>
#include <set>
#include <sstream>
#include <string>
#include <utility>
#include <vector>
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
#include <zypp/RepoInfo.h>
#include <zypp/RepoManager.h>
#include <zypp/RepoManagerOptions.h>
#include <zypp/Repository.h>
#include <zypp/ResPool.h>
#include <zypp/ResStatus.h>
#include <zypp/Resolver.h>
#include <zypp/Target.h>
#include <zypp/Url.h>
#include <zypp/ZConfig.h>
#include <zypp/ZYpp.h>
#include <zypp/ZYppCallbacks.h>
#include <zypp/ZYppCommitPolicy.h>
#include <zypp/ZYppCommitResult.h>
#include <zypp/ZYppFactory.h>
#include <zypp/repo/RepoProvideFile.h>
#include <zypp/repo/RepoType.h>
#include <zypp/sat/Pool.h>
#include <zypp/sat/SolvAttr.h>
#include <zypp/sat/Transaction.h>
#include <zypp/target/rpm/RpmCallbacks.h>
#include <zypp/target/rpm/RpmHeader.h>
#include <zypp/ui/Selectable.h>

/*
 * Rust <-> libzypp bridge.
 *
 * All libzypp C++ types stay inside this file. Requests arrive as typed C
 * arguments; responses are JSON documents. Responses are assembled by hand
 * because they are small and the bridge should not grow a JSON dependency.
 */

// Exported by libzypp, but its header is not installed.
namespace zypp::zypp_readonly_hack {
void IWantIt();
}

namespace {
std::string json_escape(const std::string& value);
std::string key_request_json(const zypp::PublicKey& key,
                             const zypp::KeyContext& context,
                             bool allow_temporary);
}

namespace saku_detail {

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

    bool progress(int value, const UserData& data) override {
        if (bridge == nullptr) {
            return true;
        }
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

        std::ostringstream out;
        out << "{\"percent\":" << value
            << ",\"received\":" << static_cast<unsigned long long>(received)
            << ",\"total\":" << static_cast<unsigned long long>(total)
            << ",\"speed\":" << speed << "}";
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
        std::ostringstream out;
        out << "{\"file\":" << json_escape(downloadName(localfile, data)) << "}";
        bridge->emit(5, out.str());
    }

    void fileDone(const zypp::Pathname& localfile, Error,
                  const UserData& data = UserData()) override {
        if (bridge == nullptr) {
            return;
        }
        std::ostringstream out;
        out << "{\"file\":" << json_escape(downloadName(localfile, data)) << "}";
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
        emit(3, 0);
    }

    bool progress(int value, zypp::Resolvable::constPtr resolvable) override {
        if (!resolvableName(resolvable).empty()) {
            current_name = resolvableName(resolvable);
        }
        emit(3, value < 0 ? 0 : static_cast<unsigned>(value));
        return true;
    }

    void finish(zypp::Resolvable::constPtr resolvable, Error,
                const std::string&, RpmLevel) override {
        if (!resolvableName(resolvable).empty()) {
            current_name = resolvableName(resolvable);
        }
        emit(3, 100);
    }

private:
    void emit(int kind, unsigned percent) {
        if (bridge == nullptr) {
            return;
        }
        std::ostringstream out;
        out << "{\"percent\":" << percent
            << ",\"current\":" << bridge->install_current
            << ",\"total\":" << bridge->install_total
            << ",\"name\":" << json_escape(current_name) << "}";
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
        emit(4, 0);
    }

    bool progress(int value, zypp::Resolvable::constPtr resolvable) override {
        if (!resolvableName(resolvable).empty()) {
            current_name = resolvableName(resolvable);
        }
        emit(4, value < 0 ? 0 : static_cast<unsigned>(value));
        return true;
    }

    void finish(zypp::Resolvable::constPtr resolvable, Error,
                const std::string&) override {
        if (!resolvableName(resolvable).empty()) {
            current_name = resolvableName(resolvable);
        }
        emit(4, 100);
    }

private:
    void emit(int kind, unsigned percent) {
        if (bridge == nullptr) {
            return;
        }
        std::ostringstream out;
        out << "{\"percent\":" << percent
            << ",\"current\":" << bridge->remove_current
            << ",\"total\":" << bridge->remove_total
            << ",\"name\":" << json_escape(current_name) << "}";
        bridge->emit(kind, out.str());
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
    std::set<std::string> active_repos;
    std::set<std::string> skipped_repos;

    /// Locks file inside the announced system root. `ZConfig::locksFile()`
    /// stays at the absolute default, so `--root` must be threaded through
    /// explicitly.
    zypp::Pathname locks_file() const {
        return zypp::Pathname(root) / "etc/zypp/locks";
    }

    std::string pending_plan_id;
    zypp::sat::Transaction pending_transaction;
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
                zypp::filesystem::recursive_rmdir(dir);
            }
        }
    } local_rpm;
};

namespace {

using Clock = std::chrono::steady_clock;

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

char* dup_string(const std::string& value) {
    char* buffer = static_cast<char*>(std::malloc(value.size() + 1));
    if (buffer == nullptr) {
        return nullptr;
    }
    std::memcpy(buffer, value.c_str(), value.size() + 1);
    return buffer;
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
    } catch (const zypp::Exception& e) {
        set_error(error_out, e.asUserString());
        return nullptr;
    } catch (const std::exception& e) {
        set_error(error_out, e.what());
        return nullptr;
    } catch (...) {
        set_error(error_out, "unknown libzypp bridge error");
        return nullptr;
    }
}

std::string json_escape(const std::string& value) {
    std::ostringstream out;
    out << '"';
    for (unsigned char c : value) {
        switch (c) {
        case '"':
            out << "\\\"";
            break;
        case '\\':
            out << "\\\\";
            break;
        case '\b':
            out << "\\b";
            break;
        case '\f':
            out << "\\f";
            break;
        case '\n':
            out << "\\n";
            break;
        case '\r':
            out << "\\r";
            break;
        case '\t':
            out << "\\t";
            break;
        default:
            if (c < 0x20) {
                const char* hex = "0123456789abcdef";
                out << "\\u00" << hex[(c >> 4) & 0x0f] << hex[c & 0x0f];
            } else {
                out << static_cast<char>(c);
            }
        }
    }
    out << '"';
    return out.str();
}

std::string json_bool(bool value) {
    return value ? "true" : "false";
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
    std::ostringstream out;
    out << "{\"id\":" << json_escape(key.id())
        << ",\"name\":" << json_escape(key.name())
        << ",\"fingerprint\":" << json_escape(key.fingerprint())
        << ",\"algorithm\":" << json_escape(key.algoName())
        << ",\"created\":" << json_escape(key.created().asString())
        << ",\"expires\":" << json_escape(key.expiresAsString())
        << ",\"expired\":" << json_bool(key.expired())
        << ",\"rpm_name\":" << json_escape(key.rpmName())
        << ",\"repo\":";
    if (context.empty()) {
        out << "null";
    } else {
        const zypp::RepoInfo info = context.repoInfo();
        out << "{\"alias\":" << json_escape(info.alias())
            << ",\"name\":" << json_escape(info.name())
            << ",\"url\":" << json_escape(safe_repo_url(info)) << "}";
    }
    out << ",\"allow_temporary\":" << json_bool(allow_temporary) << "}";
    return out.str();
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
        return solv.repoInfo().alias();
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

std::string repo_json(const zypp::RepoInfo& info) {
    const std::string gpgkey = safe_repo_gpgkey(info);
    std::ostringstream out;
    out << "{\"alias\":" << json_escape(info.alias())
        << ",\"name\":" << json_escape(info.name())
        << ",\"url\":" << json_escape(safe_repo_url(info))
        << ",\"enabled\":" << json_bool(info.enabled())
        << ",\"gpg_check\":" << json_bool(info.gpgCheck())
        << ",\"gpgkey\":";
    if (gpgkey.empty()) {
        out << "null";
    } else {
        out << json_escape(gpgkey);
    }
    out << ",\"priority\":" << info.priority()
        << ",\"autorefresh\":" << json_bool(info.autorefresh())
        << ",\"keeppackages\":" << json_bool(info.keepPackages())
        << "}";
    return out.str();
}

std::string package_json(const zypp::ui::Selectable& selectable,
                         zypp::PoolItem selected = zypp::PoolItem(),
                         const std::set<std::string>* repos = nullptr) {
    zypp::PoolItem installed = selectable.installedObj();
    if (!selected) {
        zypp::PoolItem candidate = selectable.candidateObj();
        selected = candidate ? candidate : installed;
    }
    if (!selected) {
        return std::string();
    }
    if (repos != nullptr
        && repos->find(safe_repo_alias(selected.satSolvable())) == repos->end()) {
        return std::string();
    }

    std::string summary;
    try {
        summary = selected->lookupStrAttribute(zypp::sat::SolvAttr::summary);
    } catch (...) {
    }

    std::ostringstream out;
    out << "{\"name\":" << json_escape(selectable.name())
        << ",\"version\":" << json_escape(selected->edition().asString())
        << ",\"installed_version\":";
    if (installed) {
        out << json_escape(installed->edition().asString());
    } else {
        out << "null";
    }
    out << ",\"arch\":" << json_escape(selected->arch().asString())
        << ",\"repo\":" << json_escape(safe_repo_alias(selected.satSolvable()))
        << ",\"summary\":" << json_escape(summary)
        << ",\"kind\":" << json_escape(selectable.kind().asString()) << "}";
    return out.str();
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

/// Resolve a command-line spec as either a name or a capability of `kind`.
/// `installed_only` is used by remove/update, which must target an installed
/// provider (e.g. "vi" -> installed vim).
zypp::ui::Selectable::Ptr find_selectable(const std::string& spec, bool installed_only,
                                          const zypp::ResKind& kind) {    zypp::ui::Selectable::Ptr exact = zypp::ui::Selectable::get(kind, spec);
    if (exact && (!installed_only || exact->installedObj())) {
        return exact;
    }

    try {
        zypp::Capability capability(spec);
        if (!capability) {
            return installed_only ? zypp::ui::Selectable::Ptr() : exact;
        }

        zypp::PoolQuery query;
        query.addKind(kind);
        query.setMatchExact();
        query.addDependency(zypp::sat::SolvAttr::dep_provides, capability);

        zypp::ui::Selectable::Ptr fallback;
        for (const auto& candidate : query.selectable()) {
            if (!candidate) {
                continue;
            }
            if (installed_only) {
                if (candidate->installedObj()) {
                    return candidate;
                }
                continue;
            }
            if (candidate->candidateObj()) {
                return candidate;
            }
            if (!fallback) {
                fallback = candidate;
            }
        }
        if (installed_only) {
            return zypp::ui::Selectable::Ptr();
        }
        return fallback ? fallback : exact;
    } catch (...) {
        return installed_only ? zypp::ui::Selectable::Ptr() : exact;
    }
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

void mark_requested(std::set<std::string>& names,
                    const zypp::ui::Selectable::Ptr& selectable) {    if (!selectable) {
        return;
    }
    names.insert(selectable->name());
    zypp::PoolItem item = selectable->candidateObj();
    if (!item) {
        item = selectable->installedObj();
    }
    if (!item) {
        item = selectable->theObj();
    }
    if (item) {
        names.insert(item->name());
    }
}

bool is_requested(const std::string& name, const zypp::sat::Solvable& solv,
                  const std::set<std::string>& requested_names) {
    if (requested_names.find(name) != requested_names.end()) {
        return true;
    }
    if (solv) {
        zypp::ui::Selectable::Ptr selectable = zypp::ui::Selectable::get(solv);
        if (selectable
            && requested_names.find(selectable->name()) != requested_names.end()) {
            return true;
        }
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

std::string entries_json(const char* key, std::vector<PackageEntry> entries) {
    std::sort(entries.begin(), entries.end(), [](const PackageEntry& lhs, const PackageEntry& rhs) {
        return lhs.first < rhs.first;
    });

    std::ostringstream out;
    out << "{\"" << key << "\":[";
    bool first = true;
    for (const auto& entry : entries) {
        if (!first) {
            out << ',';
        }
        first = false;
        out << entry.second;
    }
    out << "]}";
    return out.str();
}

std::string packages_json(std::vector<PackageEntry> entries) {
    return entries_json("packages", std::move(entries));
}

std::string patches_json(std::vector<PackageEntry> entries) {
    return entries_json("patches", std::move(entries));
}

void ensure_target(saku_ctx& ctx) {
    if (ctx.target_initialized) {
        return;
    }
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

void load_target_resolvables(saku_ctx& ctx) {
    if (ctx.target_loaded) {
        return;
    }

    const auto target_start = Clock::now();
    ensure_target(ctx);
    ensure_target_loaded(ctx);
    zypp::Locks::instance().readAndApply();
    ctx.target_loaded = true;
    timing("load_target", target_start);
}

void load_repository_pool(saku_ctx& ctx) {
    if (ctx.pool_loaded && ctx.target_loaded) {
        return;
    }

    if (!ctx.pool_loaded) {
        const auto start = Clock::now();
        ensure_target(ctx);
        timing("ensure_target", start);

        const auto repos_start = Clock::now();
        zypp::RepoManager& manager = *ctx.repo_manager;
        for (auto it = manager.repoBegin(); it != manager.repoEnd(); ++it) {
            if (!it->enabled() || !repo_selected(ctx, it->alias())) {
                continue;
            }

            try {
                manager.buildCache(*it, zypp::RepoManager::BuildIfNeeded);
                manager.loadFromCache(*it);
            } catch (const zypp::Exception& e) {
                throw zypp::Exception("repository '" + it->alias() + "': " + e.asUserString() +
                                      " (run 'saku refresh' first)");
            }
        }
        timing("load_repo_caches", repos_start);
        ctx.pool_loaded = true;
    }

    load_target_resolvables(ctx);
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
    zypp::filesystem::recursive_rmdir(ctx.local_rpm.dir);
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
        throw zypp::Exception("rpm file not found: " + spec);
    }
    if (ctx.local_rpm.dir.empty()) {
        std::string tmpl = "/var/tmp/saku-rpm-XXXXXX";
        std::vector<char> buffer(tmpl.begin(), tmpl.end());
        buffer.push_back('\0');
        char* created = ::mkdtemp(buffer.data());
        if (created == nullptr) {
            throw zypp::Exception(
                "cannot create staging directory for local rpm install");
        }
        ctx.local_rpm.dir = zypp::Pathname(created);
        ctx.local_rpm.alias = "_tmpRPMcache_";
    }
    const zypp::Pathname staged = ctx.local_rpm.dir / source.basename();
    if (zypp::filesystem::hardlinkCopy(source, staged) != 0) {
        throw zypp::Exception("cannot read local rpm file: " + spec);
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
        ctx.repo_manager->buildCache(repo, zypp::RepoManager::BuildIfNeeded);
        ctx.repo_manager->loadFromCache(repo);
    } catch (const zypp::Exception& e) {
        throw zypp::Exception("local rpm staging: " + e.asUserString());
    }
}

/// Reads the rpm header of the given spec and returns its package's pool item
/// from the temporary repository.
zypp::PoolItem find_local_rpm_item(saku_ctx& ctx, const std::string& spec) {
    const zypp::target::rpm::RpmHeader::constPtr header =
        zypp::target::rpm::RpmHeader::readPackage(
            zypp::Pathname(spec), zypp::target::rpm::RpmHeader::NOSIGNATURE);
    if (!header || header->tag_name().empty()) {
        throw zypp::Exception("cannot read rpm header, is it an rpm file?: " + spec);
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
        throw zypp::Exception("rpm package not found after staging: " + spec);
    }
    return item;
}

/// Refresh targets: the named repositories, or all enabled ones.
std::vector<zypp::RepoInfo> refresh_targets(saku_ctx& ctx, const char* const* aliases,
                                            size_t alias_count) {
    zypp::RepoManager& manager = *ctx.repo_manager;
    std::vector<zypp::RepoInfo> targets;
    if (alias_count == 0) {
        for (auto it = manager.repoBegin(); it != manager.repoEnd(); ++it) {
            if (it->enabled() && repo_selected(ctx, it->alias())) {
                targets.push_back(*it);
            }
        }
        return targets;
    }
    for (size_t i = 0; i < alias_count; ++i) {
        const std::string alias = aliases[i] != nullptr ? aliases[i] : "";
        if (!manager.hasRepo(alias)) {
            throw zypp::Exception("repository not found: " + alias);
        }
        if (!repo_selected(ctx, alias)) {
            throw zypp::Exception("repository excluded by --repo: " + alias);
        }
        targets.push_back(manager.getRepo(alias));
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
    std::ostringstream out;
    out << "{\"max_connections\":" << std::max(1L, config.download_max_concurrent_connections())
        << ",\"throttled\":" << json_bool(config.download_max_download_speed() > 0)
        << ",\"opensuse_headers\":{\"X-ZYpp-AnonymousId\":"
        << json_escape(zypp::Target::anonymousUniqueId(root))
        << ",\"X-ZYpp-DistributionFlavor\":"
        << json_escape(zypp::Target::distributionFlavor(root)) << "}}";
    return out.str();
}

/// Refresh from a local directory that mirrors the repository. Only the
/// location differs, so libzypp applies the repository's own gpg settings.
bool refresh_from_staging(saku_ctx& ctx, zypp::RepoManager& manager,
                          const zypp::RepoInfo& repo, const std::string& directory) {
    try {
        zypp::RepoInfo staged(repo);
        staged.setBaseUrl(zypp::Pathname(directory).asDirUrl());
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

    std::ostringstream out;
    out << "{\"id\":" << json_escape(plan_id) << ",\"actions\":[";
    bool first = true;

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

            zypp::ui::Selectable::Ptr selectable =
                solv ? zypp::ui::Selectable::get(solv) : zypp::ui::Selectable::Ptr();
            if (selectable) {
                zypp::PoolItem installed = selectable->installedObj();
                if (installed) {
                    before = installed->edition().asString();
                    has_before = true;
                    kind = (before == after) ? "reinstall" : "upgrade";
                } else {
                    kind = "install";
                }
            } else {
                kind = "install";
            }

            if (solv) {
                try {
                    const std::string license = solv.licenseToConfirm();
                    if (!license.empty()) {
                        bool differs = true;
                        if (selectable && selectable->hasInstalledObj()) {
                            differs = false;
                            for (const auto& installed : selectable->installed()) {
                                std::string old_license;
                                try {
                                    old_license =
                                        installed.satSolvable().licenseToConfirm();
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
                            std::ostringstream subject;
                            subject << "{\"name\":" << json_escape(solv.name())
                                    << ",\"kind\":" << json_escape(kind_name)
                                    << ",\"product\":" << json_bool(product)
                                    << ",\"requires_acceptance\":"
                                    << json_bool(requires_acceptance)
                                    << ",\"display_name\":"
                                    << json_escape(display_name) << "}";
                            auto entry = std::find_if(
                                licenses.begin(), licenses.end(),
                                [&](const std::pair<std::string,
                                                    std::vector<std::string>>& item) {
                                    return item.first == license;
                                });
                            if (entry == licenses.end()) {
                                licenses.emplace_back(
                                    license,
                                    std::vector<std::string>{subject.str()});
                            } else {
                                entry->second.push_back(subject.str());
                            }
                        }
                    }
                } catch (...) {
                }
            }
        }

        if (!first) {
            out << ',';
        }
        first = false;

        out << "{\"kind\":" << json_escape(kind)
            << ",\"name\":" << json_escape(name)
            << ",\"arch\":" << json_escape(arch)
            << ",\"repo\":" << json_escape(repo)
            << ",\"version_before\":";
        if (has_before) {
            out << json_escape(before);
        } else {
            out << "null";
        }
        out << ",\"version_after\":";
        if (has_after) {
            out << json_escape(after);
        } else {
            out << "null";
        }
        out << ",\"requested\":"
            << json_bool(is_requested(name, solv, requested_names))
            << '}';
    }

    out << "],\"download_bytes\":" << download_bytes
        << ",\"install_bytes\":" << install_bytes
        << ",\"warnings\":[";
    for (size_t i = 0; i < warnings.size(); ++i) {
        if (i > 0) {
            out << ',';
        }
        out << json_escape(warnings[i]);
    }
    out << "],\"licenses\":[";
    for (size_t i = 0; i < licenses.size(); ++i) {
        if (i > 0) {
            out << ',';
        }
        out << "{\"text\":" << json_escape(licenses[i].first)
            << ",\"packages\":[";
        for (size_t j = 0; j < licenses[i].second.size(); ++j) {
            if (j > 0) {
                out << ',';
            }
            out << licenses[i].second[j];
        }
        out << "]}";
    }
    out << "]}";

    ctx.pending_download_bytes = download_bytes;
    ctx.pending_install_bytes = install_bytes;
    return out.str();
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
    std::ostringstream out;
    out << "{\"description\":" << json_escape(problem.description())
        << ",\"details\":" << json_escape(problem.details())
        << ",\"solutions\":[";
    bool first = true;
    for (const auto& solution : problem.solutions()) {
        if (!first) {
            out << ',';
        }
        first = false;
        out << "{\"description\":" << json_escape(solution->description())
            << ",\"details\":" << json_escape(solution->details()) << "}";
    }
    out << "]}";
    return out.str();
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
                            bool clean_deps, int force_resolution,
                            saku_problem_cb problem_callback,
                            void* problem_userdata) {
    const auto start = Clock::now();
    cleanup_local_rpm_staging(ctx);
    // Removal only needs the installed packages, like zypper: loading every
    // repository cache adds no solvables the solver could use for a removal.
    if (action == "remove") {
        const auto target_start = Clock::now();
        ensure_target(ctx);
        timing("ensure_target", target_start);
        load_target_resolvables(ctx);
    } else {
        load_repository_pool(ctx);
    }
    timing("resolve.load_pool", start);

    zypp::Resolver_Ptr resolver = ctx.zypp->resolver();
    resolver->reset();
    resolver->setDefaultSolverFlags(true);
    if (no_recommends) {
        resolver->setOnlyRequires(true);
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
            zypp::ui::Selectable::Ptr selectable;
            const auto staged = local_items.find(spec);
            if (staged != local_items.end()) {
                local_item = staged->second;
                // Force the staged rpm as the candidate so a same-named
                // repository package with higher priority cannot shadow it.
                selectable = zypp::ui::Selectable::get(zypp::ResKind::package,
                                                       local_item->name());
                if (!selectable) {
                    throw zypp::Exception("rpm package not found after staging: " + spec);
                }
                selectable->setCandidate(local_item, zypp::ResStatus::USER);
            } else if (!from_repos.empty()) {
                from_item = find_from_repo_item(spec, kind, from_repos);
                if (!from_item) {
                    throw zypp::Exception(
                        "package/capability not found in specified repository: " + spec);
                }
                selectable = zypp::ui::Selectable::get(from_item);
                if (!selectable) {
                    throw zypp::Exception("package/capability not found: " + spec);
                }
            } else {
                selectable = find_selectable(spec, false, kind);
            }
            if (!selectable) {
                throw zypp::Exception("package/capability not found: " + spec);
            }
            mark_requested(requested_names, selectable);

            zypp::PoolItem installed = selectable->installedObj();
            if (selectable->hasLocks()) {
                zypp::PoolItem target = from_item ? from_item : selectable->candidateObj();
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
                    zypp::PoolItem candidate = from_item ? from_item : selectable->candidateObj();
                    if (candidate && !candidate->isSystem()
                        && candidate->edition() > installed->edition()) {
                        selectable->setOnSystem(candidate, zypp::ResStatus::USER);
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
                    for (const auto& available : selectable->available()) {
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
                        selectable->setCandidate(local_item, zypp::ResStatus::USER);
                        local_item.status().setToBeInstalled(zypp::ResStatus::USER);
                        continue;
                    }
                    if (!repo_item) {
                        throw zypp::Exception(
                            "no repository package available to reinstall: " + spec);
                    }

                    selectable->setCandidate(repo_item, zypp::ResStatus::USER);
                    repo_item.status().setToBeInstalled(zypp::ResStatus::USER);
                    continue;
                }

                if (from_item) {
                    if (from_item->edition() <= installed->edition()) {
                        warnings.push_back("'" + spec
                                           + "' is already installed (use --force to reinstall)");
                        continue;
                    }
                    selectable->setOnSystem(from_item, zypp::ResStatus::USER);
                    continue;
                }

                zypp::PoolItem candidate = selectable->candidateObj();
                if (!candidate || candidate->edition() <= installed->edition()) {
                    warnings.push_back("'" + spec
                                       + "' is already installed (use --force to reinstall)");
                    continue;
                }
                selectable->setOnSystem(candidate, zypp::ResStatus::USER);
                continue;
            }

            zypp::PoolItem candidate = from_item ? from_item : selectable->candidateObj();
            if (!candidate) {
                throw zypp::Exception("package/capability has no installable candidate: "
                                      + spec);
            }
            selectable->setOnSystem(candidate, zypp::ResStatus::USER);
        }

        if (!solve_with_prompts(*resolver, [&]() { return resolver->resolvePool(); },
                                problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else if (action == "patch") {
        if (specs.empty()) {
            // Apply every needed patch, like `zypper patch`. Optional patches
            // are skipped unless requested explicitly.
            const zypp::ResPoolProxy& proxy = zypp::ResPool::instance().proxy();
            for (auto it = proxy.byKindBegin(zypp::ResKind::patch);
                 it != proxy.byKindEnd(zypp::ResKind::patch); ++it) {
                const zypp::ui::Selectable::constPtr selectable = *it;
                if (!selectable || !selectable->isNeeded()) {
                    continue;
                }
                zypp::PoolItem candidate = selectable->candidateObj();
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
                zypp::ui::Selectable::Ptr mutable_selectable =
                    zypp::ui::Selectable::get(candidate);
                if (!mutable_selectable) {
                    continue;
                }
                mark_requested(requested_names, mutable_selectable);
                if (mutable_selectable->hasLocks()) {
                    add_lock_require(*resolver, candidate);
                    continue;
                }
                mutable_selectable->setOnSystem(candidate, zypp::ResStatus::USER);
            }
        } else {
            for (const auto& spec : specs) {
                zypp::ui::Selectable::Ptr selectable =
                    find_selectable(spec, false, zypp::ResKind::patch);
                if (!selectable) {
                    throw zypp::Exception("patch not found: " + spec);
                }
                mark_requested(requested_names, selectable);
                if (selectable->isSatisfied()) {
                    warnings.push_back("patch '" + spec + "' is already applied");
                    continue;
                }
                zypp::PoolItem candidate = selectable->candidateObj();
                if (!candidate) {
                    throw zypp::Exception("patch has no installable candidate: " + spec);
                }
                if (selectable->hasLocks()) {
                    add_lock_require(*resolver, candidate);
                    continue;
                }
                selectable->setOnSystem(candidate, zypp::ResStatus::USER);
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
            zypp::ui::Selectable::Ptr selectable = find_selectable(spec, true, kind);
            if (!selectable || !selectable->installedObj()) {
                throw zypp::Exception("package/capability not installed: " + spec);
            }
            mark_requested(requested_names, selectable);
            if (selectable->hasLocks()) {
                add_lock_conflict(*resolver, selectable->installedObj());
                continue;
            }
            selectable->installedObj().status().setToBeUninstalled(zypp::ResStatus::USER);
        }

        if (!solve_with_prompts(*resolver, [&]() { return resolver->resolvePool(); },
                                problem_callback, problem_userdata)) {
            throw_resolution_failure(*resolver);
        }
    } else if (action == "update") {
        // The newest available item of a package that comes from one of the
        // explicitly selected repositories. Other repositories stay in the
        // pool and can still satisfy dependencies.
        const auto update_from_repos =
            [&](const zypp::ui::Selectable::Ptr& selectable) -> zypp::PoolItem {
            const zypp::PoolItem installed = selectable->installedObj();
            if (!installed) {
                return zypp::PoolItem();
            }
            zypp::PoolItem best;
            for (const auto& available : selectable->available()) {
                if (!available || available->isSystem()) {
                    continue;
                }
                if (from_repos.find(safe_repo_alias(available.satSolvable()))
                    == from_repos.end()) {
                    continue;
                }
                if (!best || available->edition() > best->edition()) {
                    best = available;
                }
            }
            if (best && best->edition() > installed->edition()) {
                return best;
            }
            return zypp::PoolItem();
        };

        if (specs.empty() && from_repos.empty()) {
            resolver->doUpdate();
        } else if (specs.empty()) {
            zypp::PoolQuery query;
            query.addKind(kind);
            query.setInstalledOnly();
            for (const auto& selectable : query.selectable()) {
                if (!selectable || !selectable->installedObj()) {
                    continue;
                }
                zypp::PoolItem update = update_from_repos(selectable);
                if (!update) {
                    continue;
                }
                if (selectable->hasLocks()) {
                    add_lock_require(*resolver, update);
                    continue;
                }
                selectable->setOnSystem(update, zypp::ResStatus::USER);
            }
            if (!solve_with_prompts(*resolver,
                                    [&]() { return resolver->resolvePool(); },
                                    problem_callback, problem_userdata)) {
                throw_resolution_failure(*resolver);
            }
        } else {
            for (const auto& spec : specs) {
                zypp::ui::Selectable::Ptr selectable = find_selectable(spec, true, kind);
                if (!selectable) {
                    throw zypp::Exception("package/capability not found: " + spec);
                }
                mark_requested(requested_names, selectable);
                if (selectable->hasLocks()) {
                    zypp::PoolItem target =
                        from_repos.empty() ? selectable->updateCandidateObj()
                                           : update_from_repos(selectable);
                    if (!target) {
                        target = selectable->installedObj();
                    }
                    if (target) {
                        add_lock_require(*resolver, target);
                    }
                    continue;
                }
                zypp::PoolItem update =
                    from_repos.empty() ? selectable->updateCandidateObj()
                                       : update_from_repos(selectable);
                if (update) {
                    selectable->setOnSystem(update, zypp::ResStatus::USER);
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
                    throw zypp::Exception("repository not loaded: " + alias);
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
        throw zypp::Exception("unknown plan action: " + action);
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
    return "0.2.0";
}

saku_ctx* saku_open(const char* root, int gpg_auto_import_keys, char** error_out) {
    clear_error(error_out);

    try {
        auto ctx = std::make_unique<saku_ctx>();
        ctx->root = (root != nullptr && *root != '\0') ? root : "/";
        ctx->key_bridge.auto_import_keys = gpg_auto_import_keys != 0;
        const auto start = Clock::now();
        zypp::ZConfig::instance().announceSystemRoot(zypp::Pathname(ctx->root));

        // Warm the target metadata used by libzypp's HTTP User-Agent and the
        // anonymous-id/distribution-flavor headers. libzypp caches these in
        // function-local statics, so they must be populated before the first
        // media request or they stay empty for the whole process.
        static_cast<void>(zypp::Target::targetDistribution(zypp::Pathname(ctx->root)));
        static_cast<void>(zypp::Target::distributionFlavor(zypp::Pathname(ctx->root)));
        static_cast<void>(zypp::Target::anonymousUniqueId(zypp::Pathname(ctx->root)));

        ctx->zypp = zypp::ZYppFactory::instance().getZYpp();
        ctx->repo_manager = std::make_unique<zypp::RepoManager>(
            zypp::RepoManagerOptions(zypp::Pathname(ctx->root)));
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
    } catch (const zypp::Exception& e) {
        set_error(error_out, e.asUserString());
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
        zypp::RepoManager& manager = *ctx->repo_manager;
        std::vector<std::string> entries;
        for (auto it = manager.repoBegin(); it != manager.repoEnd(); ++it) {
            if (repo_selected(*ctx, it->alias())) {
                entries.push_back(repo_json(*it));
            }
        }
        std::sort(entries.begin(), entries.end());

        std::ostringstream out;
        out << "{\"repos\":[";
        bool first = true;
        for (const auto& entry : entries) {
            if (!first) {
                out << ',';
            }
            first = false;
            out << entry;
        }
        out << "]}";
        return out.str();
    });
}

char* saku_set_repo_filter(saku_ctx* ctx, const char* const* aliases, size_t alias_count,
                           char** error_out) {
    return guarded(error_out, [&]() {
        zypp::RepoManager& manager = *ctx->repo_manager;
        std::set<std::string> active;
        for (size_t i = 0; i < alias_count; ++i) {
            const std::string alias = aliases[i] != nullptr ? aliases[i] : "";
            if (!manager.hasRepo(alias)) {
                throw zypp::Exception("repository not found: " + alias);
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
        zypp::RepoManager& manager = *ctx->repo_manager;
        const std::string repo_alias = alias != nullptr ? alias : "";
        if (repo_alias.empty()) {
            throw zypp::Exception("repository alias is required");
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
        const zypp::RepoInfo stored = manager.getRepo(repo_alias);
        return std::string("{\"repo\":") + repo_json(stored) + "}";
    });
}

char* saku_modify_repo(saku_ctx* ctx, const char* alias, const char* name, int enabled,
                       int gpg_check, int priority, int autorefresh, int keeppackages,
                       char** error_out) {
    return guarded(error_out, [&]() {
        zypp::RepoManager& manager = *ctx->repo_manager;
        const std::string repo_alias = alias != nullptr ? alias : "";
        if (!manager.hasRepo(repo_alias)) {
            throw zypp::Exception("repository not found: " + repo_alias);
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
        return std::string("{\"repo\":") + repo_json(stored) + "}";
    });
}

char* saku_remove_repo(saku_ctx* ctx, const char* alias, char** error_out) {
    return guarded(error_out, [&]() {
        zypp::RepoManager& manager = *ctx->repo_manager;
        const std::string repo_alias = alias != nullptr ? alias : "";
        if (!manager.hasRepo(repo_alias)) {
            throw zypp::Exception("repository not found: " + repo_alias);
        }
        manager.removeRepository(manager.getRepo(repo_alias));
        ctx->pool_loaded = false;
        return std::string("{\"removed\":") + json_escape(repo_alias) + "}";
    });
}

char* saku_refresh_sources(saku_ctx* ctx, const char* const* aliases, size_t alias_count,
                           char** error_out) {
    return guarded(error_out, [&]() {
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

        std::ostringstream out;
        out << "{\"settings\":" << download_settings_json(*ctx) << ",\"locales\":[";
        bool first = true;
        for (const auto& locale : locales) {
            out << (first ? "" : ",") << json_escape(locale);
            first = false;
        }
        out << "],\"repos\":[";
        first = true;
        for (const auto& repo : refresh_targets(*ctx, aliases, alias_count)) {
            // Mirror lists and signature plugins are libzypp's business.
            const bool plain = repo.baseUrlsSize() == 1 && !repo.mirrorListUrl().isValid()
                && repo.path().emptyOrRoot() && !repo.hasExtraValue("repo_sigcheck_plugin")
                && is_plain_http(repo.url());
            out << (first ? "" : ",") << "{\"alias\":" << json_escape(repo.alias())
                << ",\"url\":" << (plain ? json_escape(nearest_url(repo.url()).asString()) : "null")
                << ",\"metadata_dir\":" << json_escape(repo.metadataPath().asString())
                << ",\"gpg_keys\":[";
            first = false;
            bool first_key = true;
            for (const auto& key : repo.gpgKeyUrls()) {
                // Keep the position, see refresh_from_staging().
                out << (first_key ? "" : ",")
                    << (is_plain_http(key) ? json_escape(key.asString()) : "null");
                first_key = false;
            }
            out << "]}";
        }
        out << "]}";
        return out.str();
    });
}

char* saku_refresh_metadata(saku_ctx* ctx, const char* alias, const char* staged, int force,
                            saku_key_cb key_callback, void* key_userdata,
                            char** error_out) {
    return guarded(error_out, [&]() {
        const auto start = Clock::now();
        // Initialize the target first so trusted keys already in the rpm
        // database are loaded into libzypp's trusted keyring before signature
        // verification asks about a repository key.
        ensure_target(*ctx);
        ScopedKeyCallback key_guard(ctx->key_bridge, key_callback, key_userdata);
        zypp::RepoManager& manager = *ctx->repo_manager;
        const zypp::RepoInfo repo = refresh_targets(*ctx, &alias, 1).front();
        if (staged == nullptr || !refresh_from_staging(*ctx, manager, repo, staged)) {
            manager.refreshMetadata(repo, force != 0
                                              ? zypp::RepoManager::RefreshForced
                                              : zypp::RepoManager::RefreshIfNeededIgnoreDelay);
        }
        timing(("metadata." + repo.alias()).c_str(), start);
        return std::string("{}");
    });
}

char* saku_load_repo(saku_ctx* ctx, const char* alias, saku_key_cb key_callback,
                     void* key_userdata, char** error_out) {
    return guarded(error_out, [&]() {
        const auto start = Clock::now();
        ScopedKeyCallback key_guard(ctx->key_bridge, key_callback, key_userdata);
        zypp::RepoManager& manager = *ctx->repo_manager;
        const zypp::RepoInfo repo = refresh_targets(*ctx, &alias, 1).front();
        manager.buildCache(repo, zypp::RepoManager::BuildIfNeeded);
        manager.loadFromCache(repo);
        const size_t packages =
            zypp::sat::Pool::instance().reposFind(repo.alias()).solvablesSize();
        timing(("load." + repo.alias()).c_str(), start);
        return "{\"packages\":" + std::to_string(packages) + "}";
    });
}

char* saku_build_cache(const char* root, const char* alias, char** error_out) {
    return guarded(error_out, [&]() {
        // Constructing a RepoManager deletes cache directories it does not know,
        // such as metadata another process is just importing. Read-only mode
        // turns that off; it does not affect building the cache.
        zypp::zypp_readonly_hack::IWantIt();
        const zypp::Pathname root_path((root != nullptr && *root != '\0') ? root : "/");
        zypp::ZConfig::instance().announceSystemRoot(root_path);
        zypp::RepoManager manager{zypp::RepoManagerOptions(root_path)};
        manager.buildCache(manager.getRepo(alias != nullptr ? alias : ""),
                           zypp::RepoManager::BuildIfNeeded);
        return std::string("{}");
    });
}

char* saku_search(saku_ctx* ctx, const char* query, int search_descriptions,
                  const char* kind, char** error_out) {
    return guarded(error_out, [&]() {
        load_repository_pool(*ctx);

        zypp::PoolQuery pool_query;
        pool_query.addKind(parse_kind(kind != nullptr ? kind : "package"));
        pool_query.setMatchSubstring();
        const std::string needle = query != nullptr ? query : "";
        pool_query.addAttribute(zypp::sat::SolvAttr::name, needle);
        if (search_descriptions) {
            pool_query.addAttribute(zypp::sat::SolvAttr::summary, needle);
            pool_query.addAttribute(zypp::sat::SolvAttr::description, needle);
        }

        std::vector<PackageEntry> entries;
        for (const auto& selectable : pool_query.selectable()) {
            if (!selectable) {
                continue;
            }
            std::string json = package_json(*selectable, zypp::PoolItem(),
                                             repo_filter_for(*ctx));
            if (!json.empty()) {
                entries.emplace_back(selectable->name(), std::move(json));
            }
        }
        return packages_json(std::move(entries));
    });
}

char* saku_info(saku_ctx* ctx, const char* spec, const char* kind, char** error_out) {
    return guarded(error_out, [&]() {
        load_repository_pool(*ctx);

        const std::string name = spec != nullptr ? spec : "";
        const zypp::ResKind res_kind = parse_kind(kind != nullptr ? kind : "package");
        zypp::ui::Selectable::Ptr selectable = find_selectable(name, false, res_kind);
        if (!selectable) {
            throw zypp::Exception("package/capability not found: " + name);
        }

        std::string json = package_json(*selectable, zypp::PoolItem(),
                                         repo_filter_for(*ctx));
        if (json.empty()) {
            throw zypp::Exception("package not found: " + name);
        }
        return packages_json({{selectable->name(), std::move(json)}});
    });
}

char* saku_what_provides(saku_ctx* ctx, const char* spec, const char* kind,
                         char** error_out) {
    return guarded(error_out, [&]() {
        load_repository_pool(*ctx);

        const std::string capability_text = spec != nullptr ? spec : "";
        if (capability_text.empty()) {
            throw zypp::Exception("capability must not be empty");
        }
        zypp::Capability capability(capability_text);
        if (!capability) {
            throw zypp::Exception("invalid capability: " + capability_text);
        }

        zypp::PoolQuery query;
        query.addKind(parse_kind(kind != nullptr ? kind : "package"));
        query.setMatchExact();
        query.addDependency(zypp::sat::SolvAttr::dep_provides, capability);

        std::vector<PackageEntry> entries;
        for (const auto& selectable : query.selectable()) {
            if (!selectable) {
                continue;
            }
            std::string json = package_json(*selectable, zypp::PoolItem(),
                                            repo_filter_for(*ctx));
            if (!json.empty()) {
                entries.emplace_back(selectable->name(), std::move(json));
            }
        }
        return packages_json(std::move(entries));
    });
}

char* saku_packages(saku_ctx* ctx, int installed_only, int available_only, int updates_only,
                    const char* kind, char** error_out) {
    return guarded(error_out, [&]() {
        load_repository_pool(*ctx);

        const zypp::ResKind res_kind = parse_kind(kind != nullptr ? kind : "package");
        // Walk the pool proxy directly for updates instead of building a
        // PoolQuery over every package, and only inspect installed items.
        if (updates_only) {
            if (available_only && !installed_only) {
                return std::string("{\"packages\":[]}");
            }
            std::vector<PackageEntry> entries;
            const zypp::ResPoolProxy& proxy = zypp::ResPool::instance().proxy();
            for (auto it = proxy.byKindBegin(res_kind); it != proxy.byKindEnd(res_kind);
                 ++it) {
                const zypp::ui::Selectable::constPtr selectable = *it;
                if (!selectable) {
                    continue;
                }
                zypp::PoolItem installed = selectable->installedObj();
                if (!installed) {
                    continue;
                }
                zypp::PoolItem update = selectable->highestAvailableVersionObj();
                if (!update
                    || zypp::sat::compareByNVRA(installed.satSolvable(),
                                                update.satSolvable())
                        >= 0) {
                    continue;
                }
                std::string json = package_json(*selectable, update,
                                                 repo_filter_for(*ctx));
                if (!json.empty()) {
                    entries.emplace_back(selectable->name(), std::move(json));
                }
            }
            return packages_json(std::move(entries));
        }

        zypp::PoolQuery pool_query;
        pool_query.addKind(res_kind);
        if (installed_only) {
            pool_query.setInstalledOnly();
        } else if (available_only) {
            pool_query.setUninstalledOnly();
        }

        std::vector<PackageEntry> entries;
        for (const auto& selectable : pool_query.selectable()) {
            if (!selectable) {
                continue;
            }
            std::string json = package_json(*selectable, zypp::PoolItem(),
                                             repo_filter_for(*ctx));
            if (!json.empty()) {
                entries.emplace_back(selectable->name(), std::move(json));
            }
        }
        return packages_json(std::move(entries));
    });
}

char* saku_patches(saku_ctx* ctx, char** error_out) {
    return guarded(error_out, [&]() {
        load_repository_pool(*ctx);

        std::vector<PackageEntry> entries;
        const zypp::ResPoolProxy& proxy = zypp::ResPool::instance().proxy();
        const std::set<std::string>* repos = repo_filter_for(*ctx);
        for (auto it = proxy.byKindBegin(zypp::ResKind::patch);
             it != proxy.byKindEnd(zypp::ResKind::patch); ++it) {
            const zypp::ui::Selectable::constPtr selectable = *it;
            if (!selectable) {
                continue;
            }
            zypp::PoolItem selected = selectable->candidateObj();
            if (!selected) {
                selected = selectable->installedObj();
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
            bool reboot_required = false;
            try {
                zypp::Patch::constPtr patch =
                    zypp::asKind<zypp::Patch>(selected.satSolvable());
                if (patch) {
                    category = patch->category();
                    severity = patch->severity();
                    reboot_required = patch->rebootSuggested();
                }
            } catch (...) {
            }
            try {
                summary = selected->lookupStrAttribute(zypp::sat::SolvAttr::summary);
            } catch (...) {
            }

            const bool installed = selectable->installedObj() ? true : false;
            const bool needed = selectable->isBroken() || selectable->isNeeded();
            std::string status;
            if (selectable->isUnwanted()) {
                status = "unwanted";
            } else if (selectable->isBroken()) {
                status = "needed";
            } else if (selectable->isSatisfied()) {
                status = "applied";
            } else if (!selectable->isRelevant()) {
                status = "not-needed";
            } else {
                status = "undetermined";
            }

            std::ostringstream out;
            out << "{\"name\":" << json_escape(selectable->name())
                << ",\"version\":" << json_escape(selected->edition().asString())
                << ",\"arch\":" << json_escape(selected->arch().asString())
                << ",\"repo\":" << json_escape(repo)
                << ",\"category\":" << json_escape(category)
                << ",\"severity\":" << json_escape(severity)
                << ",\"status\":" << json_escape(status)
                << ",\"needed\":" << json_bool(needed)
                << ",\"installed\":" << json_bool(installed)
                << ",\"reboot_required\":" << json_bool(reboot_required)
                << ",\"summary\":" << json_escape(summary) << "}";
            entries.emplace_back(selectable->name(), out.str());
        }
        return patches_json(std::move(entries));
    });
}

char* saku_resolve(saku_ctx* ctx, const char* action, const char* const* specs,
                   size_t spec_count, const char* const* from_repos, size_t from_repo_count,
                   int force, const char* kind, int no_recommends, int clean_deps,
                   int force_resolution, saku_problem_cb problem_callback,
                   void* problem_userdata, char** error_out) {
    return guarded(error_out, [&]() {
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
                               problem_callback, problem_userdata);
    });
}

char* saku_downloads(saku_ctx* ctx, const char* plan_id, char** error_out) {
    return guarded(error_out, [&]() {
        const std::string requested = plan_id != nullptr ? plan_id : "";
        if (requested.empty() || requested != ctx->pending_plan_id) {
            throw zypp::Exception("transaction plan not found: " + requested);
        }

        // Base URLs per repository; looking them up may query a mirror list.
        std::map<std::string, std::vector<zypp::Url>> repo_urls;
        std::ostringstream out;
        out << "{\"settings\":" << download_settings_json(*ctx) << ",\"files\":[";
        bool first = true;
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
            auto urls = repo_urls.find(repo.alias());
            if (urls == repo_urls.end()) {
                std::vector<zypp::Url> usable;
                for (const auto& origin : repo.repoOrigins()) {
                    for (const auto& endpoint : origin) {
                        if (is_plain_http(endpoint.url())) {
                            usable.push_back(nearest_url(endpoint.url()));
                            usable.back().appendPathName(repo.path());
                        }
                    }
                }
                urls = repo_urls.emplace(repo.alias(), std::move(usable)).first;
            }
            if (urls->second.empty()) {
                continue;
            }

            const zypp::Pathname relative =
                zypp::repo::RepoMediaAccess::mapToCachePath(repo, location);
            out << (first ? "" : ",")
                << "{\"name\":" << json_escape(location.filename().basename())
                << ",\"urls\":[";
            first = false;
            for (size_t i = 0; i < urls->second.size(); ++i) {
                zypp::Url url = urls->second[i];
                url.appendPathName(location.filename());
                out << (i > 0 ? "," : "") << json_escape(url.asString());
            }
            out << "],\"cached\":" << json_escape((repo.packagesPath() / relative).asString())
                << ",\"target\":" << json_escape((repo.predownloadPath() / relative).asString())
                << ",\"checksum_type\":" << json_escape(checksum_type(checksum))
                << ",\"checksum\":" << json_escape(checksum_value(checksum))
                << ",\"size\":" << static_cast<long long>(location.downloadSize()) << "}";
        }
        out << "]}";
        return out.str();
    });
}

char* saku_commit(saku_ctx* ctx, const char* plan_id, int dry_run, int download_only,
                  const char* download_mode, saku_key_cb key_callback, void* key_userdata,
                  saku_progress_cb callback, void* userdata, char** error_out) {
    (void)callback;
    (void)userdata;

    return guarded(error_out, [&]() {
        const std::string requested = plan_id != nullptr ? plan_id : "";
        if (requested.empty() || requested != ctx->pending_plan_id) {
            throw zypp::Exception("transaction plan not found: " + requested);
        }
        ScopedKeyCallback key_guard(ctx->key_bridge, key_callback, key_userdata);

        const size_t actions = ctx->pending_transaction.actionSize();
        const unsigned long download_bytes = ctx->pending_download_bytes;
        const long long install_bytes = ctx->pending_install_bytes;
        bool reboot_required = false;
        for (const auto& step : ctx->pending_transaction.action()) {
            const zypp::sat::Solvable solv = step.satSolvable();
            if (!solv) {
                continue;
            }
            if (solv.isNeedreboot()) {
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

        ctx->progress.callback = callback;
        ctx->progress.userdata = userdata;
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
        struct ProgressGuard {
            saku_detail::ProgressBridge& bridge;
            ~ProgressGuard() {
                bridge.callback = nullptr;
                bridge.userdata = nullptr;
            }
        } guard{ctx->progress};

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

        const auto commit_start = Clock::now();
        zypp::ZYppCommitResult result = ctx->zypp->commit(policy);
        timing("commit", commit_start);
        if (!result.allDone() && !(dry && result.noError())) {
            throw zypp::Exception("transaction commit failed");
        }

        ctx->pending_plan_id.clear();
        ctx->pool_loaded = false;
        // The staged local rpms are now either installed or copied into the
        // packages cache; the temporary repository is no longer needed.
        cleanup_local_rpm_staging(*ctx);

        std::ostringstream out;
        out << "{\"plan_id\":" << json_escape(requested)
            << ",\"actions\":" << actions
            << ",\"download_bytes\":" << download_bytes
            << ",\"install_bytes\":" << install_bytes
            << ",\"reboot_required\":" << json_bool(reboot_required) << "}";
        return out.str();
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
        return fs::file_size(path.asString(), ec);
    }
    if (!fs::is_directory(status)) {
        return 0;
    }
    unsigned long long total = 0;
    fs::recursive_directory_iterator it(path.asString(),
                                        fs::directory_options::skip_permission_denied, ec);
    for (; !ec && it != fs::recursive_directory_iterator(); it.increment(ec)) {
        std::error_code entry_ec;
        if (it->symlink_status(entry_ec).type() == fs::file_type::regular) {
            total += it->file_size(entry_ec);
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
        zypp::RepoManager& manager = *ctx->repo_manager;
        const zypp::RepoManagerOptions options{zypp::Pathname(ctx->root)};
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
                    throw zypp::Exception("repository not found: " + alias);
                }
                if (!repo_selected(*ctx, alias)) {
                    throw zypp::Exception("repository excluded by --repo: " + alias);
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
        targets.insert(targets.end(), alternate_packages.begin(), alternate_packages.end());
        if (raw_metadata != 0 && system_root) {
            targets.push_back(geoip);
        }
        // Everything that may shrink, without overlaps: the freed size is the
        // difference over the whole call.
        std::vector<zypp::Pathname> measured;
        if (all_repos) {
            // Includes cache directories of repositories that no longer exist.
            measured = {options.repoPackagesCachePath, options.repoSolvCachePath,
                        options.repoRawCachePath};
            measured.insert(measured.end(), alternate_packages.begin(),
                            alternate_packages.end());
            if (raw_metadata != 0 && system_root) {
                measured.push_back(geoip);
            }
            if (metadata != 0) {
                // zypper drops the installed packages' cache with the others.
                targets.push_back(options.repoSolvCachePath / "@System");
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

        // libzypp ignores errors while removing; do not report success for a
        // cache that is still there, e.g. for lack of permission.
        for (const auto& path : targets) {
            if (path_exists(path)) {
                throw zypp::Exception("cannot remove " + path.asString()
                                      + (geteuid() != 0 ? " (permission denied? try as root)"
                                                        : ""));
            }
        }

        unsigned long long after = 0;
        for (const auto& path : measured) {
            after += tree_size(path);
        }
        return "{\"freed_bytes\":" + std::to_string(before > after ? before - after : 0) + "}";
    });
}

char* saku_locks(saku_ctx* ctx, char** error_out) {
    (void)ctx;
    return guarded(error_out, [&]() {
        zypp::Locks& locks = zypp::Locks::instance();
        locks.read(ctx->locks_file());
        std::ostringstream out;
        out << "{\"locks\":[";
        bool first = true;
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
            if (!first) {
                out << ',';
            }
            first = false;
            out << json_escape(desc.str());
        }
        out << "]}";
        return out.str();
    });
}

char* saku_add_lock(saku_ctx* ctx, const char* spec, const char* kind, char** error_out) {
    (void)ctx;
    return guarded(error_out, [&]() {
        const std::string name = spec != nullptr ? spec : "";
        zypp::PoolQuery query;
        query.setMatchGlob();
        query.addKind(parse_kind(kind != nullptr ? kind : "package"));
        query.addAttribute(zypp::sat::SolvAttr::name, name);

        zypp::Locks& locks = zypp::Locks::instance();
        locks.read(ctx->locks_file());
        locks.addLock(query);
        locks.save(ctx->locks_file());
        return std::string("{\"added\":") + json_escape(name) + "}";
    });
}

char* saku_remove_lock(saku_ctx* ctx, const char* spec, const char* kind, char** error_out) {
    (void)ctx;
    return guarded(error_out, [&]() {
        const std::string name = spec != nullptr ? spec : "";
        zypp::PoolQuery query;
        query.setMatchGlob();
        query.addKind(parse_kind(kind != nullptr ? kind : "package"));
        query.addAttribute(zypp::sat::SolvAttr::name, name);

        zypp::Locks& locks = zypp::Locks::instance();
        locks.read(ctx->locks_file());
        locks.removeLock(query);
        locks.save(ctx->locks_file());
        return std::string("{\"removed\":") + json_escape(name) + "}";
    });
}

void saku_string_free(char* value) {
    std::free(value);
}

} // extern "C"
