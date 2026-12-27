package com.fluxdown.bridge

import com.fluxdown.core.update.AppUpdateConfig as CoreUpdateConfig
import com.fluxdown.core.update.AppUpdatePort
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import com.fluxdown.core.host.HostSession as HostPort
import com.fluxdown.core.host.HostUpdateLink as HostUpdatePort
import com.fluxdown.core.host.PageFileHost

/** 内嵌引擎的启动参数；引擎已在运行时忽略。 */
data class LocalEngine(
    /** 引擎数据目录。 */
    val dataDir: String,
    /** 默认下载目录，只在引擎还没有保存过时写入。 */
    val saveDir: String,
    /** 云端设备列表里的默认名；null 时由核心探测。 */
    val deviceName: String?,
    /** 应用专属外部目录里的诊断日志根；不可用时为 null。 */
    val externalLogDir: String?,
)

/**
 * 进程内唯一的 Rust 入口：一个 [FluxCore]，至多一个内嵌引擎。
 *
 * 生成的 UniFFI 类型不出本模块：对外只有 `:core` 的端口，失败统一为
 * [com.fluxdown.core.host.HostException]。
 */
object FluxBridge {
    // 首次访问才加载原生库并建 tokio 运行时，下面的入口都切到 IO，不占主线程。
    private val coreState = lazy(LazyThreadSafetyMode.SYNCHRONIZED) { FluxCore() }
    private val core by coreState

    /** 引擎或 agent 正在写入的日志目录；还没有启动时为 null。不启动核心，也不等待主机。 */
    fun androidLogDirectory(engine: Boolean): String? =
        if (coreState.isInitialized()) core.androidLogDirectory(engine) else null

    /** 启动内嵌引擎（只启动一次）并打开一个会话。 */
    suspend fun openLocal(engine: LocalEngine): HostPort = io {
        RustHostSession(
            core.openLocal(
                LocalHostConfig(
                    dataDir = engine.dataDir,
                    externalLogDir = engine.externalLogDir,
                    saveDir = engine.saveDir,
                    platform = "android",
                    deviceName = engine.deviceName,
                ),
            ),
        )
    }

    /** 连接、鉴权、握手并收到首个快照之后才返回；[endpoint] 接受 `http(s)://` 与 `ws(s)://`。 */
    suspend fun openRemote(endpoint: String, accessKey: String): HostPort = io {
        RustHostSession(core.openRemote(endpoint, accessKey))
    }

    /** 协议版本不同、打不开会话的主机：只能查看版本与更新它。 */
    suspend fun openHostUpdate(endpoint: String, accessKey: String): HostUpdatePort = io {
        RustHostUpdateLink(core.openHostUpdate(endpoint, accessKey))
    }

    /** 应用进入前台或退到后台：后台期间本机主机暂停探测已配对的设备。 */
    suspend fun setForeground(foreground: Boolean) {
        if (coreState.isInitialized()) io { core.setForeground(foreground) }
    }

    /** 本机主机里由内置浏览器写盘的下载；本机主机没有运行时各方法都失败。 */
    val pageFiles: PageFileHost = object : PageFileHost {
        override suspend fun start(url: String, fileName: String, referrer: String, totalBytes: Long): String =
            io { core.pageFileStart(url, fileName, referrer, totalBytes) }

        override suspend fun progress(taskId: String, downloadedBytes: Long, totalBytes: Long): Boolean =
            io { core.pageFileProgress(taskId, downloadedBytes, totalBytes) }

        override suspend fun complete(taskId: String, sourcePath: String, fileName: String) =
            io { core.pageFileComplete(taskId, sourcePath, fileName) }

        override suspend fun fail(taskId: String, error: String) = io { core.pageFileFail(taskId, error) }
    }

    /** 应用更新器，进程内唯一；首次调用的 [config] 生效。 */
    suspend fun appUpdater(config: CoreUpdateConfig): AppUpdatePort = io {
        RustAppUpdater(core.appUpdater(config.toDto()))
    }

    private suspend fun <T> io(block: suspend () -> T): T = withContext(Dispatchers.IO) { guarded { block() } }
}
