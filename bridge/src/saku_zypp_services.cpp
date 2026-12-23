#include "bridge_internal.h"

namespace {

using saku_detail::SakuErrorKind;
using saku_detail::SakuException;
using saku_detail::Writer;
using saku_detail::guarded;
using saku_detail::json_object_with_raw;
using saku_detail::json_object_with_string;
using saku_detail::repo_manager;
using saku_detail::require_array_not_null;
using saku_detail::require_ctx;
using saku_detail::service_json;

} // namespace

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

