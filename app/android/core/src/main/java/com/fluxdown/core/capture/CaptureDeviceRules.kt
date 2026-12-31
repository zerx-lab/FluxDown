package com.fluxdown.core.capture

import com.fluxdown.core.format.UrlText
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState

/** 能把下载直接下发过去的另一台设备；[id] 与规则、界面共用：`cloud:<deviceId>` 或 `link:<指纹>`。 */
data class DispatchTarget(val id: String, val name: String, val online: Boolean?) {
    val isCloud: Boolean get() = id.startsWith(CLOUD_PREFIX)

    /** 云设备 id 或互联指纹。 */
    val key: String get() = id.substringAfter(':')

    companion object {
        const val CLOUD_PREFIX = "cloud:"
        const val LINK_PREFIX = "link:"
    }
}

/** 按扩展名为外部唤起选择下载设备（偏好 `download.capture_device_rules`，每行 `扩展名=设备`）。 */
object CaptureDeviceRules {
    const val PREFERENCE_KEY = "download.capture_device_rules"

    private class Rule(val extension: String, val targetId: String)

    private fun normalizeExtension(value: String): String? {
        return value.split(',').map { suffix(it.trim().removePrefix(".")) ?: return null }.joinToString(",")
    }

    private fun parseRule(line: String): Rule? {
        val extensions = normalizeExtension(line.substringBefore('=', "")) ?: return null
        val target = line.substringAfter('=', "").trim()
        val id = target.substringAfter(':', "")
        if ((!target.startsWith(DispatchTarget.LINK_PREFIX) && !target.startsWith(DispatchTarget.CLOUD_PREFIX)) || id.isEmpty() ||
            id.any { it == ':' || it == '=' || it.isWhitespace() || it.isISOControl() }) return null
        return Rule(extensions, target)
    }

    private fun suffix(value: String): String? = value.takeIf {
        it.isNotEmpty() && it.all { ch -> ch in 'a'..'z' || ch in 'A'..'Z' || ch in '0'..'9' }
    }?.lowercase()

    fun targetId(wire: String, download: ExternalDownload): String? {
        if (!download.saveDir.isNullOrBlank() || authority(download.url) == null || wire.isBlank()) return null
        val name = download.fileName.trim().ifEmpty {
            UrlText.percentDecode(UrlText.lastPathSegment(download.url) ?: return null)
        }
        val dot = name.lastIndexOf('.')
        if (dot <= 0 || '/' in name || '\\' in name) return null
        val extension = suffix(name.substring(dot + 1)) ?: return null
        return wire.lineSequence().firstNotNullOfOrNull { line ->
            val rule = parseRule(line) ?: return@firstNotNullOfOrNull null
            rule.targetId.takeIf { extension in rule.extension.split(',') }
        }
    }

    fun canDispatch(download: ExternalDownload): Boolean =
        authority(download.url)?.contains('@') == false &&
            download.url.none { it == '\\' || it.isWhitespace() || it.isISOControl() } &&
            !hasLocalOptions(download)

    /** Context that a URL-and-filename dispatch cannot reproduce on another device. */
    private fun hasLocalOptions(download: ExternalDownload): Boolean =
        download.cookies.isNotBlank() || (download.referrer.isNotBlank() && !download.pageReferrerHint) ||
            (download.headers.isNotEmpty() &&
                !(download.fallbackUserAgentHint && download.headers.size == 1 && "User-Agent" in download.headers)) ||
            download.contextUnknown || download.hasUnusableRoutingContext || !download.saveDir.isNullOrBlank() ||
            download.form != null || download.audioUrl != null ||
            needsHlsHint(download)

    /** Dispatch omits the media hint. Another device can only infer HLS from the URL suffix. */
    private fun needsHlsHint(download: ExternalDownload): Boolean {
        if (!download.hlsHint) return false
        val path = download.url.substringBefore('?').substringBefore('#')
        return !path.endsWith(".m3u8", ignoreCase = true) && !path.endsWith(".m3u", ignoreCase = true)
    }

    /**
     * 规则 [wire] 对 [download] 的结论；没有命中规则时两个字段都为 null。命中这部手机时不用发给其他设备，
     * 请求带什么都可以，只要本机主机连得上。
     */
    fun route(wire: String, download: ExternalDownload, state: HostState, thisPhone: ThisPhone? = null): CaptureRoute {
        val id = targetId(wire, download) ?: return CaptureRoute()
        if (thisPhone != null && thisPhone.owns(id)) {
            return CaptureRoute(id, RoutingError.TargetUnavailable.takeIf { thisPhone.state.connection != Connection.Live })
        }
        if (!canDispatch(download)) return CaptureRoute(error = RoutingError.ContextRequired)
        return CaptureRoute(id, RoutingError.TargetUnavailable.takeIf { target(id, state) == null })
    }

    /** 规则选中的设备；已解除配对、已从名册移除或主机未连上时为 null。云连接断开时在线状态未知。 */
    fun target(id: String, state: HostState): DispatchTarget? {
        if (state.connection != Connection.Live) return null
        return if (id.startsWith(DispatchTarget.CLOUD_PREFIX)) {
            val deviceId = id.removePrefix(DispatchTarget.CLOUD_PREFIX)
            state.cloudDevices.firstOrNull { it.deviceId == deviceId && !it.isCurrent }
                ?.let { DispatchTarget(id, it.name.trim().ifEmpty { deviceId }, it.isOnline.takeIf { state.cloudConnected }) }
        } else {
            val fingerprint = id.removePrefix(DispatchTarget.LINK_PREFIX)
            state.linkDevices.firstOrNull { it.fingerprint == fingerprint && !it.revoked }
                ?.let { DispatchTarget(id, it.name.trim().ifEmpty { fingerprint.take(8) }, it.online) }
        }
    }

    private fun authority(url: String): String? {
        val start = when {
            url.startsWith("https://", ignoreCase = true) -> 8
            url.startsWith("http://", ignoreCase = true) -> 7
            else -> return null
        }
        val end = url.indexOfAny(charArrayOf('/', '?', '#'), start).takeIf { it >= 0 } ?: url.length
        return url.substring(start, end).takeIf(String::isNotEmpty)
    }
}
