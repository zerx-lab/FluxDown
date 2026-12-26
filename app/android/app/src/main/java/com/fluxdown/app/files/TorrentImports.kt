package com.fluxdown.app.files

import android.net.Uri
import com.fluxdown.app.R
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostLink
import com.fluxdown.app.host.failure
import com.fluxdown.app.host.failureOf
import com.fluxdown.app.i18n.str
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.BridgeException.Code
import com.fluxdown.core.capture.TorrentFile
import com.fluxdown.core.capture.TorrentToken
import com.fluxdown.core.files.ImportText
import com.fluxdown.core.files.TorrentSubmissions
import com.fluxdown.core.files.TorrentSubmissions.Outcome
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.str
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.withContext

/** 种子文件：选中时读取并校验一次，之后只用内存里的内容。除读取外都在主线程。 */
internal class TorrentImports(private val host: HostContext) {
    private sealed interface Picked
    private class Accepted(val token: TorrentToken) : Picked
    private class Rejected(val name: String, val size: Long, val error: BridgeException) : Picked

    private val submissions = TorrentSubmissions(host.scope)

    /** 选中但不可用的文件：仍给界面一个 token，提交时逐个报告原因。 */
    private val rejected = HashMap<String, Rejected>()

    suspend fun read(uris: List<Uri>): List<TorrentToken> {
        val results = withContext(Dispatchers.IO) { uris.map(::readOne) }
        // 没有一个可用时直接说明，不必等到提交。
        if (results.none { it is Accepted }) results.filterIsInstance<Rejected>().firstOrNull()?.let { throw it.error }
        return results.map { result ->
            when (result) {
                is Accepted -> result.token
                is Rejected -> UUID.randomUUID().toString().let { token ->
                    rejected[token] = result
                    TorrentToken(token, result.name, result.size)
                }
            }
        }
    }

    private fun readOne(uri: Uri): Picked {
        val name = displayName(host.app, uri)
        val data = try {
            readDocument(host.app, uri, name) { ImportText.readAtMost(it, TorrentFile.MAX_BYTES) }
        } catch (e: BridgeException) {
            return Rejected(name, 0, e)
        }
        // 读一个存一个：总量由 TorrentStore 限制，不会等全部读完才一起放进去。
        val issue = TorrentFile.validate(data) ?: return Accepted(host.torrents.add(name, data))
        val text = when (issue) {
            TorrentFile.Issue.Empty -> R.string.torrentImportEmpty
            TorrentFile.Issue.TooLarge -> R.string.torrentImportTooLarge
            TorrentFile.Issue.NotTorrent -> R.string.torrentImportNotTorrent
        }
        val error = host.app.failure(Code.INVALID_ARGUMENT, "not a usable torrent: $issue", text, "name" to name)
        return Rejected(name, data.size.toLong(), error)
    }

    /** 逐个提交；界面中途关闭也会做完。 */
    suspend fun submit(
        link: HostLink,
        tokens: List<String>,
        saveDir: String,
        queueId: String,
        startPaused: Boolean,
    ): Map<String, Any?> = host.scope.async {
        val created = ArrayList<String>()
        val failed = ArrayList<Map<String, JsonValue>>()
        fun fail(name: String, error: Exception, text: String? = null) {
            val failure = host.app.failureOf(error).let { if (text == null) it else it.copy(text = text) }
            AppDiagnostics.rejected("torrent not added", failure)
            failed += failure.toWire().fields + ("name" to JsonValue.of(name))
        }
        for (token in tokens.distinct()) {
            val bad = rejected.remove(token)
            if (bad != null) {
                fail(bad.name, bad.error)
                continue
            }
            val name = host.torrents.get(token)?.name.orEmpty()
            when (val outcome = submissions.submit(token) { create(link, token, saveDir, queueId, startPaused) }) {
                is Outcome.Created -> {
                    host.torrents.remove(token)
                    created += outcome.taskId
                }
                is Outcome.Unconfirmed -> fail(name, outcome.error, host.app.str(R.string.torrentImportUnconfirmed))
                is Outcome.Failed -> fail(name, outcome.error)
            }
        }
        mapOf("created" to created, "failed" to failed)
    }.await()

    private suspend fun create(link: HostLink, token: String, saveDir: String, queueId: String, startPaused: Boolean): String {
        val entry = host.torrents.get(token)
            ?: throw host.app.failure(Code.NOT_FOUND, "the torrent is no longer in memory", R.string.appTorrentExpired)
        val params = withContext(Dispatchers.Default) {
            TorrentFile.createParams(entry.data, saveDir, queueId, startPaused).toJson()
        }
        return Json.parse(link.session().invoke("daemon.task.create", params)).str("taskId")
    }
}
