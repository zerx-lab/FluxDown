package com.fluxdown.core.capture

import com.fluxdown.core.format.UrlText
import com.fluxdown.core.protocol.CloudConnectionDto
import com.fluxdown.core.protocol.CloudPresence
import com.fluxdown.core.protocol.DeviceRules
import com.fluxdown.core.protocol.DispatchTarget
import com.fluxdown.core.protocol.HostSection
import com.fluxdown.core.protocol.Json
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState

object CaptureDeviceRules {
    const val PREFERENCE_KEY = "download.capture_device_rules"

    data class Rule(val extension: String, val targetId: String)

    fun normalizeExtension(value: String): String? {
        return value.split(',').map { suffix(it.trim().removePrefix(".")) ?: return null }.joinToString(",")
    }

    private fun parseRule(line: String): Rule? {
        val extensions = normalizeExtension(line.substringBefore('=', "")) ?: return null
        val target = line.substringAfter('=', "").trim()
        val id = target.substringAfter(':', "")
        if ((!target.startsWith("link:") && !target.startsWith("cloud:")) || id.isEmpty() ||
            id.any { it == ':' || it == '=' || it.isWhitespace() || it.isISOControl() }) return null
        return Rule(extensions, target)
    }

    fun parse(wire: String): List<Rule> = wire.lineSequence().mapNotNull(::parseRule).toList()

    fun encode(rules: List<Rule>): String = rules.joinToString("\n") { "${it.extension}=${it.targetId}" }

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
    fun requiresOrigin(download: ExternalDownload): Boolean =
        hasLocalOptions(download) || authority(download.url)?.contains('@') == true

    private fun hasLocalOptions(download: ExternalDownload): Boolean =
        download.cookies.isNotBlank() || (download.referrer.isNotBlank() && !download.pageReferrerHint) ||
            (download.headers.isNotEmpty() &&
                !(download.fallbackUserAgentHint && download.headers.size == 1 && "User-Agent" in download.headers)) ||
            download.contextUnknown || download.hasUnusableRoutingContext || !download.saveDir.isNullOrBlank() ||
            needsHlsHint(download)

    /** Dispatch omits the media hint. Another device can only infer HLS from the URL suffix. */
    private fun needsHlsHint(download: ExternalDownload): Boolean {
        if (!download.hlsHint) return false
        val path = download.url.substringBefore('?').substringBefore('#')
        return !path.endsWith(".m3u8", ignoreCase = true) && !path.endsWith(".m3u", ignoreCase = true)
    }

    fun targets(state: HostState): List<DispatchTarget> {
        val live = state.connection == Connection.Live
        val cloud = CloudConnectionDto.fromJson(Json.parseOrNull(state.sections[HostSection.agentCloudConnection]))
        return DeviceRules.dispatchTargets(state.cloudDevices, state.linkDevices, CloudPresence.isKnown(cloud, live), live, mergePaired = false)
    }

    fun target(id: String, state: HostState): DispatchTarget? =
        if (state.connection == Connection.Live) targets(state).firstOrNull { it.id == id } else null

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
