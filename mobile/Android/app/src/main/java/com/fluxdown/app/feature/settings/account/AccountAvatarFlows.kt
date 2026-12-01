package com.fluxdown.app.feature.settings.account

import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.key
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.platform.LocalContext
import com.fluxdown.app.R
import com.fluxdown.core.host.HostException
import com.fluxdown.core.protocol.AVATAR_SOURCE_MAX_BYTES
import com.fluxdown.core.protocol.AccountRules
import com.fluxdown.core.protocol.AvatarCrop
import com.fluxdown.fluxui.icons.FluxIcons
import com.fluxdown.fluxui.overlay.FluxMenuItem
import com.fluxdown.fluxui.overlay.FluxToastKind
import com.fluxdown.fluxui.overlay.LocalFluxOverlays
import com.fluxdown.fluxui.theme.FluxTheme
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream

/** 裁剪 Sheet 退场动画的保留时长（略长于 `motion.page` 弹簧收敛），之后释放源图。 */
private const val CROP_EXIT_MS: Long = 600L

/* 账户头像更换 / 移除（同修改昵称：经 `AccountApi`，失败按契约映射文案，成功 / 进行中用 Toast）。 */

/** 头像入口的状态与动作：[openMenu] 在头像旁弹出「更换头像 /（有头像时）移除头像」菜单。 */
internal class AvatarController(
    val busy: Boolean,
    val openMenu: (anchor: Rect, hasAvatar: Boolean) -> Unit,
)

@Composable
internal fun rememberAvatarController(readOnly: Boolean): AvatarController {
    val env = rememberAccountEnv()
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val overlays = LocalFluxOverlays.current
    val haptics = FluxTheme.haptics
    var busy by remember { mutableStateOf(false) }
    var pending by remember { mutableStateOf<AvatarCropSource?>(null) }

    fun reject(text: String) {
        haptics.reject()
        overlays.toast(text, FluxToastKind.Error)
    }

    fun fail(e: HostException) {
        reject(
            when (AccountRules.avatarFailure(e)) {
                AccountRules.AvatarFailure.Invalid -> env.text(R.string.accountAvatarInvalid)
                AccountRules.AvatarFailure.Unavailable -> env.text(R.string.accountAvatarUnavailable)
                AccountRules.AvatarFailure.Other -> env.text(R.string.accountAvatarFailed, "error" to env.error(e))
            },
        )
    }

    /** 选图后：读字节 + 预检 + 解码摆正预览，成功则交给裁剪对话框；此时还什么都不上传。 */
    fun pick(uri: Uri) {
        if (busy) return
        busy = true
        scope.launch {
            try {
                val source = withContext(Dispatchers.IO) {
                    readPickedImage(context.contentResolver, uri)?.let(::decodeAvatarSource)
                }
                if (source == null) {
                    reject(env.text(R.string.accountAvatarInvalid))
                    return@launch
                }
                pending = source
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: IOException) {
                // 所选图片读取失败（文件被移除 / 流中断）：与不可解码同一提示。
                reject(env.text(R.string.accountAvatarInvalid))
            } catch (_: SecurityException) {
                // 选择器授予的读取权限已失效。
                reject(env.text(R.string.accountAvatarInvalid))
            } finally {
                busy = false
            }
        }
    }

    /** 裁剪确认后上传原图字节 + 裁剪框。 */
    fun upload(source: AvatarCropSource, crop: AvatarCrop) {
        if (busy) return
        pending = null
        busy = true
        scope.launch {
            try {
                overlays.toast(env.text(R.string.accountAvatarUploading), FluxToastKind.Info)
                env.api().setAvatar(source.bytes, crop)
                haptics.confirm()
                overlays.toast(env.text(R.string.accountAvatarUpdated), FluxToastKind.Success)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (e: HostException) {
                fail(e)
            } finally {
                busy = false
            }
        }
    }

    fun remove() {
        if (busy) return
        busy = true
        scope.launch {
            try {
                env.api().clearAvatar()
                haptics.confirm()
                overlays.toast(env.text(R.string.accountAvatarRemoved), FluxToastKind.Success)
            } catch (e: HostException) {
                fail(e)
            } finally {
                busy = false
            }
        }
    }

    val latestPick by rememberUpdatedState(::pick)
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri ->
        if (uri != null) latestPick(uri)
    }

    // 裁剪对话框：取消 = 什么都不发。退场动画结束后立即丢掉原图字节与预览位图的引用，不留到页面销毁。
    var cropShown by remember { mutableStateOf<AvatarCropSource?>(null) }
    LaunchedEffect(pending) {
        val current = pending
        if (current != null) {
            cropShown = current
        } else {
            delay(CROP_EXIT_MS)
            cropShown = null
        }
    }
    val shownCrop = cropShown
    if (shownCrop != null) {
        key(shownCrop) {
            AvatarCropSheet(
                visible = pending === shownCrop,
                source = shownCrop,
                readOnly = readOnly,
                onDismiss = { if (pending === shownCrop) pending = null },
                onConfirm = { crop -> upload(shownCrop, crop) },
            )
        }
    }

    val changeLabel = env.text(R.string.accountAvatarChange)
    val removeLabel = env.text(R.string.accountAvatarRemove)
    return AvatarController(busy) { anchor, hasAvatar ->
        if (!busy && !readOnly) {
            val items = buildList<FluxMenuItem> {
                add(
                    FluxMenuItem.Action(
                        changeLabel,
                        { picker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) },
                        FluxIcons.Image,
                    ),
                )
                if (hasAvatar) add(FluxMenuItem.Action(removeLabel, { remove() }, FluxIcons.Trash2, destructive = true))
            }
            overlays.showMenu(anchor, items)
        }
    }
}

/**
 * 读取所选图片字节：先查系统给出的大小，超过 [AVATAR_SOURCE_MAX_BYTES] 直接返回 null（提示 invalid）；
 * 大小未知时按上限边读边截断。读不到流也返回 null。
 */
internal fun readPickedImage(resolver: ContentResolver, uri: Uri): ByteArray? {
    val size = resolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { cursor ->
        if (cursor.moveToFirst() && !cursor.isNull(0)) cursor.getLong(0) else -1L
    } ?: -1L
    if (AccountRules.isAvatarSourceTooLarge(size)) return null
    val input = resolver.openInputStream(uri) ?: return null
    return input.use { readAtMost(it, AVATAR_SOURCE_MAX_BYTES) }
}

/** 最多读 [limit] 字节；流更长（≥ limit + 1）返回 null，空流同样返回 null。 */
internal fun readAtMost(input: InputStream, limit: Int): ByteArray? {
    val out = ByteArrayOutputStream()
    val buffer = ByteArray(64 * 1024)
    var total = 0L
    while (true) {
        val read = input.read(buffer)
        if (read < 0) break
        total += read
        if (total > limit) return null
        out.write(buffer, 0, read)
    }
    return if (total == 0L) null else out.toByteArray()
}
