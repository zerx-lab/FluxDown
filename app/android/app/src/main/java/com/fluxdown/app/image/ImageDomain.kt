package com.fluxdown.app.image

import android.content.ActivityNotFoundException
import android.util.Base64
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import com.fluxdown.app.R
import com.fluxdown.app.files.readDocument
import com.fluxdown.app.files.sendFileIntent
import com.fluxdown.app.files.shareAndAwait
import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.host.failure
import com.fluxdown.app.i18n.str
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.BridgeException.Code
import com.fluxdown.core.files.ImportText
import com.fluxdown.core.files.SharedFileName
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

/** 契约 §3.10 的 `image.*` 与 `qr.*`。 */
class ImageDomain(private val host: HostContext) : HostDomain {
    private class Picked(val token: String, val owner: HostSurface, val bytes: ByteArray)

    private val app = host.app

    /** 最近选的一张，留到下次选择或界面销毁：上传失败后可以重试。 */
    private var picked: Picked? = null

    override fun register(calls: CallRegistry) {
        calls.on("image.pickAvatar") { pickAvatar(this) }
        calls.on("image.avatarData") { args ->
            val bytes = picked?.takeIf { it.token == args.string("token") }?.bytes ?: throw BridgeException.notFound("image")
            mapOf("data" to withContext(Dispatchers.Default) { Base64.encodeToString(bytes, Base64.NO_WRAP) })
        }
        calls.on("qr.encode") { args ->
            val png = encodeQr(args.string("text"), DISPLAY_MIN_EDGE)
            mapOf("dataUrl" to "data:image/png;base64,${Base64.encodeToString(png, Base64.NO_WRAP)}")
        }
        calls.on("qr.share") { args ->
            mapOf("completed" to shareQr(args.string("text"), SharedFileName.of(args.string("name"), "png", "qr")))
        }
    }

    override fun onSurfaceDestroyed(surface: HostSurface) {
        if (picked?.owner === surface) picked = null
    }

    private suspend fun pickAvatar(surface: HostSurface): Map<String, Any> {
        val uri = try {
            host.ui.launch(
                ActivityResultContracts.PickVisualMedia(),
                PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly),
            )
        } catch (e: ActivityNotFoundException) {
            throw app.failure(Code.UNSUPPORTED, "no system image picker", R.string.mobileNoFilePicker, cause = e)
        } ?: throw BridgeException.cancelled()
        val avatar = withContext(Dispatchers.IO) {
            val bytes = readDocument(app, uri, app.str(R.string.categoryImage)) { ImportText.readAtMost(it, AVATAR_MAX_BYTES) }
            if (bytes.size > AVATAR_MAX_BYTES) null else decodeAvatar(bytes, AVATAR_MAX_BYTES)
        } ?: throw app.failure(Code.INVALID_ARGUMENT, "not a usable avatar image", R.string.accountAvatarInvalid)
        val token = UUID.randomUUID().toString()
        picked = Picked(token, surface, avatar.upload)
        return mapOf("token" to token, "dataUrl" to avatar.dataUrl, "width" to avatar.width, "height" to avatar.height)
    }

    private suspend fun encodeQr(text: String, minEdge: Int): ByteArray =
        withContext(Dispatchers.Default) { qrPng(text, minEdge) }
            ?: throw app.failure(Code.INVALID_ARGUMENT, "the text does not fit in a QR code", R.string.appQrTooLong)

    /** @return 用户选了分享目标为 true。 */
    private suspend fun shareQr(text: String, fileName: String): Boolean {
        val png = encodeQr(text, SHARE_MIN_EDGE)
        val root = File(app.cacheDir, "qr-share")
        // 每次用新目录：上次的接收方不会读到这次的内容。
        val directory = File(root, UUID.randomUUID().toString())
        var shared = false
        try {
            val send = withContext(Dispatchers.IO) {
                root.deleteRecursively()
                val file = File(directory, fileName)
                try {
                    Files.createDirectories(directory.toPath())
                    file.writeBytes(png)
                } catch (e: IOException) {
                    throw app.failure(Code.IO_ERROR, "cannot write the QR image", R.string.appFileSaveFailed, "name" to fileName, cause = e)
                }
                sendFileIntent(app, file)
                    ?: throw app.failure(Code.IO_ERROR, "the QR image cannot be shared", R.string.appFileSaveFailed, "name" to fileName)
            }
            shared = host.shareAndAwait(send)
            return shared
        } finally {
            // 接收方可能在面板关闭之后才读取，分享出去的留到下次；没有分享的立即删除，里面可能是配对码。
            if (!shared) withContext(NonCancellable + Dispatchers.IO) { directory.deleteRecursively() }
        }
    }

    private companion object {
        /** 界面放大显示时不发虚。 */
        const val DISPLAY_MIN_EDGE = 512

        /** 契约规定的下限。 */
        const val SHARE_MIN_EDGE = 720

        /** 与协议的 `AVATAR_SOURCE_MAX_BYTES` 相同。 */
        const val AVATAR_MAX_BYTES = 10 * 1024 * 1024
    }
}
