package com.fluxdown.app.host

import com.fluxdown.core.bridge.CallArgs

/**
 * 一个领域的原生能力：契约 `app/CONTRACT.md` §3 的一组调用与事件。
 *
 * 每个进程一个实例，在 [hostDomains] 里构造，与进程同寿命。界面随时可能重建或消失，
 * 领域不要长期持有 [HostSurface] 或 Activity。以下方法都在主线程调用。
 */
interface HostDomain {
    /** 登记本领域的调用；构造后调用一次。 */
    fun register(calls: CallRegistry)

    /**
     * 进程启动时调用一次，早于打开任何主机：在这里用 [HostContext.scope] 订阅主机状态与
     * [Hosts.notices]，这样不会漏掉首个快照之后的事件。
     */
    fun start() {}

    /** 一个界面调用了 `app.ready`：此时才能给它发需要立即处理的事件。 */
    fun onSurfaceReady(surface: HostSurface) {}

    /** 一个界面被销毁，或它的引擎停机后要重新载入：释放为它保留的东西（会话、保持亮屏、组播锁等）。 */
    fun onSurfaceDestroyed(surface: HostSurface) {}
}

/**
 * 处理一次 `host.call`。接收者是发起调用的界面；在主线程开始，随界面销毁取消，
 * 界面没了也要做完的工作放进 [HostContext.scope]。
 *
 * 返回 `Unit` / null（界面得到 `null`）、Boolean、数字、String、Map、List 或
 * [com.fluxdown.core.json.JsonValue]。失败直接抛出，由 [com.fluxdown.core.bridge.BridgeErrors] 编码。
 */
typealias HostCall = suspend HostSurface.(args: CallArgs) -> Any?

/** 调用名 → 处理者。没有领域登记的契约调用，界面得到 `unsupported`。 */
class CallRegistry {
    private val calls = HashMap<String, HostCall>()

    fun on(name: String, call: HostCall) {
        require(name in CONTRACT_CALLS) { "call is not in app/CONTRACT.md: $name" }
        check(calls.put(name, call) == null) { "call is registered twice: $name" }
    }

    operator fun get(name: String): HostCall? = calls[name]
}

/** 契约 §3 的全部调用。 */
internal val CONTRACT_CALLS: Set<String> = setOf(
    // 3.2 会话
    "session.open", "session.close", "session.retry", "core.invoke",
    "hostUpdate.open", "hostUpdate.check", "hostUpdate.install", "hostUpdate.cancel", "hostUpdate.close",
    // 3.3 主机名册
    "hosts.list", "hosts.add", "hosts.update", "hosts.remove", "hosts.setCurrent",
    // 3.4 本设备偏好
    "prefs.set", "secure.authenticate", "locale.set",
    // 3.5 文件与目录
    "files.open", "files.openFolder", "files.share", "files.canOpen", "files.pickDirectory", "files.listDirectories",
    "files.createDirectory", "files.checkDirectory", "files.storage", "files.pickTorrents", "files.submitTorrents",
    "files.readText", "files.exportText", "export.pickTree", "export.clearTree", "export.retry",
    // 3.6 权限与系统设置
    "permission.status", "permission.request", "system.openSettings", "system.openUrl", "system.leave", "system.keepAwake",
    "system.background", "tile.request", "clipboard.read", "clipboard.write",
    // 3.7 唤起
    "app.ready", "capture.done",
    // 3.8 通知
    "notify.test",
    // 3.9 应用更新
    "update.status", "update.check", "update.download", "update.cancel", "update.install", "update.setChannel", "update.skip",
    // 3.10 局域网、图片、诊断
    "lan.browse.start", "lan.browse.stop", "image.pickAvatar", "image.avatarData", "qr.encode", "qr.share",
    "diagnostics.collect", "diagnostics.exportLogs", "diagnostics.sharedLogs", "diagnostics.pickSharedLogs", "log.write",
    // 3.11 内置浏览器
    "browser.available", "browser.features", "browser.download", "browser.links", "browser.configure", "browser.setScripts",
    "browser.closeTab", "browser.clearData",
    "browser.saveFile", "browser.discardFile", "browser.entry", "browser.requestDefault", "browser.setIcon",
    // 3.13 插件界面
    "plugins.stage", "plugins.staged", "plugins.forget",
)
