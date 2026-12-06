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

    private fun suffix(value: String): String? = value.takeIf {
        it.isNotEmpty() && it.all { ch -> ch in 'a'..'z' || ch in 'A'..'Z' || ch in '0'..'9' }
    }?.lowercase()

    fun targetId(wire: String, download: ExternalDownload): String? {
        if (!download.isCanonicalRoutingEnvelope || !download.saveDir.isNullOrBlank() ||
            authority(download.url) == null || wire.isBlank()
        ) return null
        val name = download.fileName.trim().ifEmpty {
            UrlText.percentDecode(UrlText.lastPathSegment(download.url) ?: return null)
        }
        val dot = name.lastIndexOf('.')
        if (dot <= 0 || '/' in name || '\\' in name) return null
        val extension = suffix(name.substring(dot + 1)) ?: return null
        return wire.lineSequence().firstNotNullOfOrNull { line ->
            if (suffix(line.substringBefore('=', "").trim().removePrefix(".")) != extension) return@firstNotNullOfOrNull null
            val target = line.substringAfter('=', "").trim()
            val id = target.substringAfter(':', "")
            target.takeIf {
                (it.startsWith("link:") || it.startsWith("cloud:")) && id.isNotEmpty() &&
                    id.none { ch -> ch == ':' || ch == '=' || ch.isWhitespace() || ch.isISOControl() }
            }
        }
    }

    fun canDispatch(download: ExternalDownload): Boolean =
        download.isCanonicalRoutingEnvelope && !download.hasUnrecognizedRoutingMetadata &&
        authority(download.url)?.none { it == '@' || it == '\\' || it.isWhitespace() || it.isISOControl() } == true &&
            download.cookies.isBlank() && download.referrer.isBlank() &&
            (download.headers.isEmpty() || (download.browserUserAgentFallback &&
                download.headers.keys.singleOrNull()?.equals("User-Agent", ignoreCase = true) == true)) &&
            !download.hasUnusableRoutingContext && download.saveDir.isNullOrBlank()

    fun target(id: String, state: HostState, inferred: Boolean): DispatchTarget? {
        val live = state.connection == Connection.Live
        if (!live) return null
        val cloud = CloudConnectionDto.fromJson(Json.parseOrNull(state.sections[HostSection.agentCloudConnection]))
        val targets = DeviceRules.dispatchTargets(state.cloudDevices, state.linkDevices, CloudPresence.isKnown(cloud, live), live)
        return if (inferred) DeviceRules.resolveCaptureTarget(id, targets) else DeviceRules.resolveTarget(id, targets)
    }

    /** Unknown presence requires confirmation; known-offline cloud devices can receive queued work. */
    fun readyForSilentDispatch(target: DispatchTarget): Boolean =
        target.online == true || (target.online == false && target.isCloud)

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
