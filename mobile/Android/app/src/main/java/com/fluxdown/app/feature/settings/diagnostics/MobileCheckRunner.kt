package com.fluxdown.app.feature.settings.diagnostics

import android.app.ActivityManager
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.os.StatFs
import com.fluxdown.core.format.Format
import android.util.Log
import com.fluxdown.app.AppContainer
import com.fluxdown.app.ui.defaultLocalSaveDir
import com.fluxdown.core.host.HostException
import com.fluxdown.core.model.HostRef
import com.fluxdown.app.R
import com.fluxdown.app.i18n.str
import com.fluxdown.core.protocol.DiagnosticLevel
import com.fluxdown.core.protocol.MobileCheckId
import com.fluxdown.core.protocol.MobileCode
import com.fluxdown.core.protocol.MobileText
import com.fluxdown.core.protocol.EngineState
import com.fluxdown.core.protocol.LinkHandler
import com.fluxdown.core.protocol.LinkProbe
import com.fluxdown.core.protocol.MobileCheck
import com.fluxdown.core.protocol.MobileChecks
import com.fluxdown.core.protocol.MobileNetworkSnapshot
import com.fluxdown.core.protocol.NotificationState
import com.fluxdown.core.store.Connection
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File
import java.io.IOException
import java.net.Inet4Address
import java.net.Inet6Address

private const val TAG = "FluxDiagnostics"

/** 收集全部「此设备」检查（探测在 IO 线程，系统服务读取都是同步快速调用）。 */
internal object MobileCheckRunner {
    suspend fun run(context: Context, container: AppContainer, errorText: (HostException) -> String): List<MobileCheck> {
        val app = context.applicationContext
        val state = container.store.state.value
        val isLocal = container.host.value is HostRef.Local
        return withContext(Dispatchers.IO) {
            val connection = state.connection
            listOfNotNull(
                MobileChecks.notifications(notificationState(app)),
                background(app),
                if (isLocal && connection == Connection.Live) {
                    val configured = state.config["default_save_dir"].orEmpty().trim()
                    val dir = File(configured).takeIf { it.isAbsolute } ?: defaultLocalSaveDir(app)
                    storage(app, dir, state.stats.diskFreeBytes)
                } else null,
                links(app),
                MobileChecks.network(networkSnapshot(app)),
                MobileChecks.engine(
                    state = when (connection) {
                        Connection.Live -> EngineState.Live
                        Connection.Connecting -> EngineState.Connecting
                        Connection.Stale -> EngineState.Stale
                        is Connection.Failed -> EngineState.Failed
                    },
                    version = state.info?.serviceVersion?.takeIf { it.isNotEmpty() },
                    protocol = state.info?.protocolVersion,
                    failureText = (connection as? Connection.Failed)?.let { errorText(it.error) },
                ),
            )
        }
    }

    // ───────────────────────────── 通知 / 后台 ─────────────────────────────

    private fun notificationState(context: Context): NotificationState {
        val nm = context.getSystemService(NotificationManager::class.java)
        return when {
            !nm.areNotificationsEnabled() -> NotificationState.Disabled
            nm.notificationChannels.any { it.importance == NotificationManager.IMPORTANCE_NONE } -> NotificationState.ChannelsBlocked
            else -> NotificationState.Enabled
        }
    }

    private fun background(context: Context): MobileCheck {
        val power = context.getSystemService(PowerManager::class.java)
        val activity = context.getSystemService(ActivityManager::class.java)
        return MobileChecks.background(
            // Android 9 以下没有「后台限制」开关，视为未限制
            backgroundRestricted = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && activity.isBackgroundRestricted,
            batteryUnrestricted = power.isIgnoringBatteryOptimizations(context.packageName),
            powerSave = power.isPowerSaveMode,
        )
    }

    // ───────────────────────────── 存储 ─────────────────────────────

    /** Only reached after explicit consent. Never create a missing target directory or overwrite an existing file. */
    private fun storage(context: Context, dir: File, cachedFree: Long?): MobileCheck {
        val probe = try {
            File.createTempFile(".fluxdown-probe-", null, dir)
        } catch (_: IOException) {
            return MobileChecks.storage(false, null) { Format.bytes(it).toString() }
        } catch (_: SecurityException) {
            return MobileChecks.storage(false, null) { Format.bytes(it).toString() }
        }
        val removed = try {
            probe.delete()
        } catch (_: SecurityException) {
            false
        }
        if (!removed) {
            val message = context.str(R.string.androidDiagCleanup) + "\n" + probe.name
            return MobileCheck(MobileCheckId.Storage, DiagnosticLevel.Error, listOf(MobileText(MobileCode.RAW, mapOf("text" to message))))
        }
        return MobileChecks.storage(true, cachedFree ?: freeBytes(dir)) { Format.bytes(it).toString() }
    }

    /** 目录（或其最近的已存在祖先）所在卷的可用字节；取不到 → null。 */
    private fun freeBytes(dir: File): Long? {
        var probe: File? = dir
        while (probe != null && !probe.exists()) probe = probe.parentFile
        val target = probe ?: return null
        return try {
            StatFs(target.path).availableBytes
        } catch (e: IllegalArgumentException) {
            Log.i(TAG, "free space query failed: ${e.message}")
            null
        }
    }

    // ───────────────────────────── 链接 ─────────────────────────────

    private fun links(context: Context): MobileCheck {
        val pm = context.packageManager
        val own = context.packageName
        val magnet = Intent(Intent.ACTION_VIEW, Uri.parse("magnet:?xt=urn:btih:0000000000000000000000000000000000000000"))
        val ed2k = Intent(Intent.ACTION_VIEW, Uri.parse("ed2k://|file|probe|0|00000000000000000000000000000000|/"))
        val torrent = Intent(Intent.ACTION_VIEW).setDataAndType(Uri.parse("content://fluxdown.probe/probe.torrent"), "application/x-bittorrent")
        return MobileChecks.links(probeLink(pm, own, magnet), probeLink(pm, own, ed2k), probeLink(pm, own, torrent))
    }

    /**
     * 谁处理这个 Intent：先看本应用有没有声明；再看系统默认处理者（`resolveActivity`）：
     * 是本应用 → [LinkHandler.This]；是系统选择器（多个候选且未设默认）→ [LinkHandler.Ask]；是别的应用 → [LinkHandler.Other]。
     * 其它应用的可见性依赖 manifest 的 `<queries>`（magnet / ed2k / torrent）。
     */
    private fun probeLink(pm: PackageManager, own: String, intent: Intent): LinkProbe {
        val candidates = queryActivities(pm, intent)
        if (candidates.none { it.activityInfo.packageName == own }) return LinkProbe(LinkHandler.Missing)
        val resolved = resolveActivity(pm, intent)?.activityInfo ?: return LinkProbe(LinkHandler.Ask)
        return when {
            resolved.packageName == own -> LinkProbe(LinkHandler.This)
            isSystemResolver(resolved.packageName, resolved.name) -> LinkProbe(LinkHandler.Ask)
            else -> LinkProbe(LinkHandler.Other, resolved.packageName)
        }
    }

    private fun isSystemResolver(pkg: String, cls: String): Boolean =
        pkg == "android" || pkg == "com.android.intentresolver" || cls.endsWith("ResolverActivity") || cls.endsWith("ChooserActivity")

    private fun queryActivities(pm: PackageManager, intent: Intent) =
        if (android.os.Build.VERSION.SDK_INT >= 33) {
            pm.queryIntentActivities(intent, PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong()))
        } else {
            @Suppress("DEPRECATION")
            pm.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY)
        }

    private fun resolveActivity(pm: PackageManager, intent: Intent) =
        if (android.os.Build.VERSION.SDK_INT >= 33) {
            pm.resolveActivity(intent, PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong()))
        } else {
            @Suppress("DEPRECATION")
            pm.resolveActivity(intent, PackageManager.MATCH_DEFAULT_ONLY)
        }

    // ───────────────────────────── 网络 ─────────────────────────────

    private fun networkSnapshot(context: Context): MobileNetworkSnapshot? {
        val cm = context.getSystemService(ConnectivityManager::class.java) ?: return null
        val dataSaver = cm.restrictBackgroundStatus == ConnectivityManager.RESTRICT_BACKGROUND_STATUS_ENABLED
        val network = cm.activeNetwork
        val caps = network?.let { cm.getNetworkCapabilities(it) }
        if (network == null || caps == null || !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) {
            return MobileNetworkSnapshot(
                MobileNetworkSnapshot.Reachability.Unsatisfied, MobileNetworkSnapshot.Transport.None, dataSaver = dataSaver,
            )
        }
        val reachability = if (caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)) {
            MobileNetworkSnapshot.Reachability.Satisfied
        } else {
            MobileNetworkSnapshot.Reachability.Unvalidated
        }
        val transport = when {
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> MobileNetworkSnapshot.Transport.Wifi
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> MobileNetworkSnapshot.Transport.Cellular
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> MobileNetworkSnapshot.Transport.Wired
            else -> MobileNetworkSnapshot.Transport.Other
        }
        val addresses = cm.getLinkProperties(network)?.linkAddresses.orEmpty().map { it.address }
        return MobileNetworkSnapshot(
            reachability = reachability,
            transport = transport,
            isMetered = !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED),
            dataSaver = dataSaver,
            supportsIPv4 = addresses.any { it is Inet4Address },
            supportsIPv6 = addresses.any { it is Inet6Address && !it.isLinkLocalAddress && !it.isLoopbackAddress },
        )
    }
}
