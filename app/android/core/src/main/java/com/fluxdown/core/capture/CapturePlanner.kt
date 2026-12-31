package com.fluxdown.core.capture

import com.fluxdown.core.browser.BrowserDownload
import com.fluxdown.core.host.CreateTaskRequest
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.json.bool
import com.fluxdown.core.json.jsonObject
import com.fluxdown.core.json.jsonObjectOmitNulls
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState

/** 一次带链接的唤起接下来怎么做。 */
sealed interface CapturePlan {
    /** 免打扰：直接在当前主机建任务；[onThisPhone] 时改在本机主机建。 */
    data class Create(val request: CreateTaskRequest, val onThisPhone: Boolean = false) : CapturePlan {
        val method: String get() = "daemon.task.create"

        /** `DaemonCreateTaskParams`；`_offeredSaveDir` 让 Rust 按分类规则改写保存目录，不会发给主机。 */
        fun paramsJson(): String = jsonObjectOmitNulls(
            "request" to jsonObjectOmitNulls(
                "url" to request.url,
                "fileName" to request.fileName,
                "saveDir" to request.saveDir,
                "segments" to request.segments,
                "queueId" to request.queueId,
                "startPaused" to request.startPaused,
                "cookies" to request.cookies,
                "referrer" to request.referrer,
                "headers" to request.headers,
                "method" to request.form?.let { "POST" },
                "body" to request.form?.let { jsonObject("kind" to "urlencoded", "raw" to it) },
                "audioUrl" to request.audioUrl,
            ),
            "unattended" to request.unattended,
            "hlsHint" to request.hlsHint,
            "nameIsHint" to request.nameIsHint,
            "_offeredSaveDir" to request.offeredSaveDir,
        ).toJson()
    }

    /** 免打扰：下发到规则命中的设备。 */
    data class Dispatch(val download: ExternalDownload, val target: DispatchTarget) : CapturePlan {
        val method: String get() = if (target.isCloud) "agent.remote.dispatch" else "agent.link.dispatch"

        /** 目标设备只接收链接与建议文件名，保存到它自己的默认目录。 */
        fun paramsJson(): String {
            val fileName = download.fileName.takeIf(String::isNotBlank)
            return jsonObjectOmitNulls(
                (if (target.isCloud) "toDevice" else "fingerprint") to target.key,
                "url" to download.url,
                "fileName" to fileName,
                "nameIsHint" to true.takeIf { fileName != null },
            ).toJson()
        }
    }

    /** 交给用户确认；命中不同设备的链接各成一组。 */
    data class Confirm(val groups: List<CaptureGroup>) : CapturePlan
}

data class CaptureGroup(val downloads: List<ExternalDownload>, val route: CaptureRoute)

object CapturePlanner {
    /**
     * [saveDirState] 是来源应用指定目录的校验结果。多条或含糊的链接总是先确认，避免误建任务；
     * 磁贴读到的是用户自己复制的链接，不匹配设备规则。[needsFolderGuide] 见 [PublicDownloadGuide]，
     * 来源指定了目录或下发到其他设备时用不到默认目录，不受它影响。
     *
     * 规则命中 [thisPhone] 时在本机建任务：要不要免打扰看当前主机的设置，保存目录、分类等看本机的。
     */
    fun plan(
        source: CaptureSource,
        downloads: List<ExternalDownload>,
        saveDirState: SaveDirState,
        state: HostState,
        needsFolderGuide: Boolean,
        thisPhone: ThisPhone? = null,
    ): CapturePlan {
        val confirm = confirm(source, downloads, state, thisPhone)
        val group = confirm.groups.singleOrNull() ?: return confirm
        val download = group.downloads.singleOrNull() ?: return confirm
        if (state.connection != Connection.Live || download.needsReview) return confirm
        val route = group.route
        if (route.error != null) return confirm
        if (route.suggestedTarget != null) {
            if (!state.preferences.bool(SilentCapture.SILENT_PREF, false) || download.autoStart == false) return confirm
            if (thisPhone != null && thisPhone.owns(route.suggestedTarget)) {
                if (thisPhone.needsFolderGuide) return confirm
                return SilentCapture.plan(download, thisPhone.state, silent = true)
                    ?.let { CapturePlan.Create(it.request, onThisPhone = true) } ?: confirm
            }
            val target = CaptureDeviceRules.target(route.suggestedTarget, state) ?: return confirm
            return CapturePlan.Dispatch(download, target)
        }
        when (saveDirState) {
            SaveDirState.None -> if (needsFolderGuide) return confirm
            SaveDirState.Ready -> Unit
            SaveDirState.Confirm, SaveDirState.Unwritable -> return confirm
        }
        return SilentCapture.plan(download, state)?.let { CapturePlan.Create(it.request) } ?: confirm
    }

    /** 内置浏览器里的登录状态要发给另一台主机：先让用户确认（DESIGN §16.3）。 */
    fun sharesLogin(source: CaptureSource, downloads: List<ExternalDownload>, localHost: Boolean): Boolean =
        source == CaptureSource.Browser && !localHost && downloads.any(BrowserDownload::hasLogin)

    /**
     * 只有原文、没有完整链接的请求一定要用户修改，不需要主机状态，也不匹配设备规则；
     * 有可用的链接时返回 null。
     */
    fun editOnly(downloads: List<ExternalDownload>): CapturePlan.Confirm? =
        if (downloads.isNotEmpty() && downloads.all { it.editText != null }) {
            CapturePlan.Confirm(listOf(CaptureGroup(downloads, CaptureRoute())))
        } else null

    fun confirm(
        source: CaptureSource,
        downloads: List<ExternalDownload>,
        state: HostState,
        thisPhone: ThisPhone? = null,
    ): CapturePlan.Confirm {
        val rules = rules(source, state)
        val groups = downloads.groupBy { CaptureDeviceRules.route(rules, it, state, thisPhone) }
            .map { (route, links) -> CaptureGroup(links, route) }
        // 界面要按原文重新识别：分成几张的话，每张都会把全文里的链接加一遍。
        if (groups.size > 1 && downloads.any { it.incomplete }) {
            return CapturePlan.Confirm(listOf(CaptureGroup(downloads, CaptureRoute())))
        }
        return CapturePlan.Confirm(groups)
    }

    /** 每条链接按规则命中的设备；没有命中的为 null。 */
    fun ruleTargets(source: CaptureSource, downloads: List<ExternalDownload>, state: HostState): List<String?> {
        val rules = rules(source, state)
        return downloads.map { CaptureDeviceRules.targetId(rules, it) }
    }

    private fun rules(source: CaptureSource, state: HostState): String =
        if (source == CaptureSource.Tile) "" else state.preferences.string(CaptureDeviceRules.PREFERENCE_KEY, "")
}

/**
 * 用户还没有选过下载目录时，先在确认窗里引导：默认的应用专属目录在系统文件管理器里看不到，卸载时一并删除。
 * 只看设置，不看有没有任务：已有任务不代表用户选过目录。
 */
object PublicDownloadGuide {
    /** 用户选过目录、跳过了引导，或在确认窗里看着默认位置开始过下载；键名沿用旧版本。 */
    const val DONE_PREF = "mobile.android.downloadFolderGuideDone"

    /** [appDir] 是本机的应用专属默认目录；当前是其他主机时为 null。 */
    fun isNeeded(appDir: String?, done: Boolean, state: HostState): Boolean =
        appDir != null && !done && state.config["default_save_dir"]?.trim()?.trimEnd('/') == appDir.trim().trimEnd('/')
}

/**
 * 免打扰请求失败后，能否断定主机没有收到它。不能断定时不得让用户重发。
 * 核心标明没有送达（`dispatchNotDelivered`）的一律算断定；只有 `HostSession.invoke` 的失败带这个标记。
 */
object CaptureDelivery {
    private const val DISPATCH_UNCERTAIN = "dispatchDeliveryUncertain"
    private const val REPLY_LOST = "rpcReplyLost"

    /** 核心已经把说不准的下发归为 [DISPATCH_UNCERTAIN]；没有原因的 `cancelled` 是主机处理到一半放弃，同样说不准。 */
    fun isDispatchUncertain(error: HostException): Boolean = !isUndelivered(error) && when (error.reason) {
        DISPATCH_UNCERTAIN, REPLY_LOST -> true
        null -> error.code == HostErrorCode.Cancelled
        else -> false
    }

    /** 建任务的回执丢失时，远端主机只报告连接断开，没有别的原因。 */
    fun isCreateUncertain(error: HostException, remote: Boolean): Boolean = !isUndelivered(error) && when (error.reason) {
        REPLY_LOST -> true
        null -> when (error.code) {
            HostErrorCode.Cancelled, HostErrorCode.Timeout -> true
            HostErrorCode.Unavailable -> remote
            else -> false
        }
        else -> false
    }

    private fun isUndelivered(error: HostException): Boolean = error.data.bool("dispatchNotDelivered")
}
