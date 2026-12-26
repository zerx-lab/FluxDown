package com.fluxdown.app.diag

import com.fluxdown.app.R
import com.fluxdown.app.files.sendFileIntent
import com.fluxdown.app.files.shareAndAwait
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostLink
import com.fluxdown.app.host.LOCAL_HOST_ID
import com.fluxdown.app.host.failure
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.diag.LogArchive
import com.fluxdown.core.diag.LogExportHttp
import com.fluxdown.core.diag.LogText
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.json.jsonObject
import java.io.File
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.nio.file.Files
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * 把主机的日志与外壳自己的日志打成一个 zip，交给系统分享面板。
 * 主机给出的内容已经脱敏；外壳附加的部分由 [LogArchive] 逐行脱敏。
 */
internal class LogExporter(private val host: HostContext, private val report: DeviceReport) {
    private val app = host.app

    /** @return 用户选了分享目标为 true。 */
    suspend fun export(link: HostLink): Boolean {
        val directory = withContext(Dispatchers.IO) { createDirectory() }
        var shared = false
        try {
            val archive = File(directory, ARCHIVE_NAME)
            val base = File(directory, "host.zip")
            val texts = if (link.hostId == LOCAL_HOST_ID) fetchLocal(link, base) else {
                download(link.hostId, base)
                emptyList()
            }
            val send = withContext(Dispatchers.IO) {
                try {
                    LogArchive.write(archive, base.takeIf { it.isFile }, texts + shellLogs())
                } catch (e: IOException) {
                    throw exportFailed("cannot write the log archive", e)
                }
                base.delete()
                sendFileIntent(app, archive) ?: throw exportFailed("the log archive cannot be shared")
            }
            // 打包可能要几分钟，用户也许已经离开；回来后再打开面板。
            host.ui.foreground.first { it }
            shared = host.shareAndAwait(send)
            return shared
        } finally {
            // 分享出去的文件可能在面板关闭之后才被读取，留给下次导出时清理。
            if (!shared) withContext(NonCancellable + Dispatchers.IO) { directory.deleteRecursively() }
        }
    }

    private fun createDirectory(): File {
        val root = File(app.cacheDir, "log-export")
        val expired = System.currentTimeMillis() - KEEP_SHARED_MS
        root.listFiles().orEmpty().filter { it.lastModified() < expired }.forEach { it.deleteRecursively() }
        val directory = File(root, UUID.randomUUID().toString())
        try {
            Files.createDirectories(directory.toPath())
        } catch (e: IOException) {
            throw exportFailed("cannot create the export directory", e)
        }
        return directory
    }

    private fun exportFailed(message: String, cause: Throwable? = null) =
        app.failure(BridgeException.Code.IO_ERROR, message, R.string.logExportFailed, cause = cause)

    // ── 主机日志 ──

    /** 由引擎打包到 [target]。引擎打不开时正需要它的日志：改为直接读取磁盘上的文件，作为返回值。 */
    private suspend fun fetchLocal(link: HostLink, target: File): List<LogText> {
        val failure = try {
            val session = withTimeoutOrNull(SESSION_TIMEOUT_MS) { link.session() }
            if (session != null) {
                session.invoke("agent.diagnostics.exportLogs", jsonObject("targetPath" to target.path).toJson())
                return emptyList()
            }
            HostErrorCode.Timeout
        } catch (e: HostException) {
            e.code
        }
        AppDiagnostics.event("log export: engine unavailable (${failure.wire}), reading log files")
        return withContext(Dispatchers.IO) { engineLogs() }
    }

    private fun engineLogs(): List<LogText> {
        return AppDiagnostics.nativeLogRoots.flatMapIndexed { index, root ->
            listOf("agent", "engine").flatMap { source ->
                File(root, source).listFiles { file -> file.isFile && ".log" in file.name }.orEmpty()
                    .sortedByDescending { it.lastModified() }
                    .take(MAX_ENGINE_FILES)
                    .map { LogText("$source/logs$index/${it.name}", it) }
            }
        }
    }

    /** `agent.diagnostics.exportLogs` 会写主机上的任意路径，服务器模式拒绝它，远端只能走 HTTP。 */
    private suspend fun download(hostId: String, target: File) {
        val endpoint = host.hosts.saved(hostId)?.endpoint
            ?: throw BridgeException.notFound("host")
        val url = LogExportHttp.exportUrl(endpoint) ?: throw invalidAddress(null)
        val key = host.hosts.accessKey(hostId)
            ?: throw app.failure(HostErrorCode.Unauthorized.wire, "the access key is not readable", R.string.appHostKeyUnreadable)
        val connection = try {
            URL(url).openConnection() as HttpURLConnection
        } catch (e: IOException) {
            throw invalidAddress(e)
        }
        coroutineScope {
            val transfer = async(Dispatchers.IO) { transfer(connection, key, target) }
            try {
                transfer.await()
            } finally {
                // 取消时让阻塞的读取立即返回。
                connection.disconnect()
            }
        }
    }

    private fun transfer(connection: HttpURLConnection, key: String, target: File) {
        try {
            connection.setRequestProperty("Authorization", "Bearer $key")
            connection.connectTimeout = CONNECT_TIMEOUT_MS
            connection.readTimeout = READ_TIMEOUT_MS
            when (val status = connection.responseCode) {
                in 200..299 -> connection.inputStream.use { input -> target.outputStream().use { input.copyTo(it) } }
                HttpURLConnection.HTTP_UNAUTHORIZED, HttpURLConnection.HTTP_FORBIDDEN -> throw unauthorized()
                else -> throw downloadFailed("HTTP $status")
            }
        } catch (e: IOException) {
            throw downloadFailed("cannot download the host logs", e)
        }
    }

    private fun downloadFailed(message: String, cause: Throwable? = null) =
        app.failure(HostErrorCode.Unavailable.wire, message, R.string.logExportFailed, cause = cause)

    private fun unauthorized() =
        app.failure(HostErrorCode.Unauthorized.wire, "the host refused the access key", R.string.webLoginInvalidKey)

    private fun invalidAddress(cause: IOException?) =
        HostException(HostErrorCode.InvalidArgument, message = "invalid host address", cause = cause)

    // ── 外壳日志 ──

    private suspend fun shellLogs(): List<LogText> = buildList {
        add(LogText("android/diagnostics.txt", report.text(report.facts())))
        val events = AppDiagnostics.eventDir ?: return@buildList
        for (name in listOf("${AppDiagnostics.EVENTS}.1", AppDiagnostics.EVENTS)) {
            val file = File(events, name)
            if (file.isFile) add(LogText("android/$name", file))
        }
    }

    private companion object {
        const val ARCHIVE_NAME = "fluxdown-logs.zip"
        const val KEEP_SHARED_MS = 60L * 60 * 1000
        const val MAX_ENGINE_FILES = 5
        const val SESSION_TIMEOUT_MS = 15_000L
        const val CONNECT_TIMEOUT_MS = 15_000

        /** 主机现场打包，目录大时需要时间。 */
        const val READ_TIMEOUT_MS = 180_000
    }
}
