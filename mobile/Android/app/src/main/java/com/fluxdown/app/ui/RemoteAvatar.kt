package com.fluxdown.app.ui

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.LruCache
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import com.fluxdown.core.protocol.AccountRules
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URL

/**
 * 账户头像网络图：无第三方图片库，`HttpURLConnection` + `BitmapFactory`（先读尺寸再 `inSampleSize` 到长边 ≤ 256px），
 * 在 IO 调度器加载，进程内按 URL 做 LRU 缓存（地址按内容寻址，内容变 → 地址变，缓存永不过期）。
 * 加载中 / 失败 / 无地址一律显示 [fallback]（首字母或图标），不出现裂图。
 */
@Composable
internal fun RemoteAvatar(url: String?, modifier: Modifier = Modifier, fallback: @Composable () -> Unit) {
    val bitmap: Bitmap? by produceState<Bitmap?>(initialValue = url?.let(AvatarBitmapCache::peek), url) {
        value = if (url == null) null else AvatarBitmapCache.load(url)
    }
    Box(modifier.clip(CircleShape), contentAlignment = Alignment.Center) {
        val shown = bitmap
        if (shown != null) {
            val image = remember(shown) { shown.asImageBitmap() }
            Image(image, contentDescription = null, modifier = Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
        } else {
            fallback()
        }
    }
}

/** 头像位图的进程内缓存与加载；容量按位图字节数计（4 MiB ≈ 16 张 256×256）。 */
internal object AvatarBitmapCache {
    private const val MAX_CACHE_BYTES = 4 * 1024 * 1024
    private const val MAX_DOWNLOAD_BYTES = 2 * 1024 * 1024
    private const val TIMEOUT_MS = 15_000

    private val cache = object : LruCache<String, Bitmap>(MAX_CACHE_BYTES) {
        override fun sizeOf(key: String, value: Bitmap): Int = value.byteCount
    }

    fun peek(url: String): Bitmap? = cache.get(url)

    /** 命中缓存直接返回；否则在 IO 线程下载 + 解码，失败返回 null（不缓存失败，下次进入页面再试）。 */
    suspend fun load(url: String): Bitmap? {
        cache.get(url)?.let { return it }
        val bitmap = withContext(Dispatchers.IO) {
            try {
                decode(download(url))
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                null
            }
        } ?: return null
        cache.put(url, bitmap)
        return bitmap
    }

    /** 仅 http(s)；非 200、超出体积上限一律视为失败。 */
    private fun download(url: String): ByteArray? {
        val parsed = URL(url)
        if (parsed.protocol != "https" && parsed.protocol != "http") return null
        val connection = parsed.openConnection() as HttpURLConnection
        try {
            connection.connectTimeout = TIMEOUT_MS
            connection.readTimeout = TIMEOUT_MS
            connection.instanceFollowRedirects = true
            if (connection.responseCode != HttpURLConnection.HTTP_OK) return null
            if (connection.contentLengthLong > MAX_DOWNLOAD_BYTES) return null
            return connection.inputStream.use(::readCapped)
        } finally {
            connection.disconnect()
        }
    }

    private fun readCapped(input: InputStream): ByteArray? {
        val out = ByteArrayOutputStream()
        val buffer = ByteArray(16 * 1024)
        while (true) {
            val read = input.read(buffer)
            if (read < 0) break
            if (out.size() + read > MAX_DOWNLOAD_BYTES) return null
            out.write(buffer, 0, read)
        }
        return out.toByteArray()
    }

    private fun decode(bytes: ByteArray?): Bitmap? {
        if (bytes == null || bytes.isEmpty()) return null
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
        val options = BitmapFactory.Options().apply {
            inSampleSize = AccountRules.avatarSampleSize(bounds.outWidth, bounds.outHeight)
        }
        return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)
    }
}
