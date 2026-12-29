package com.fluxdown.app.diag

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.app.NotificationManager
import android.app.usage.UsageStatsManager
import android.content.Intent
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import androidx.annotation.RequiresApi
import com.fluxdown.app.files.defaultLocalSaveDir
import com.fluxdown.app.files.storageSpace
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.update.ApkInstaller
import com.fluxdown.core.files.isLocalDirectoryWritable
import com.fluxdown.core.files.nearestExistingDirectory
import java.io.File
import java.net.Inet4Address
import java.net.Inet6Address
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.withTimeoutOrNull

/**
 * 这台手机的状态：设备、后台限制、存储、链接、网络。值是供界面判断与翻译的固定标识，不是文案；
 * 不含链接、文件名、主机地址与凭据。在后台线程调用。
 */
internal class DeviceReport(private val host: HostContext) {
    private val app = host.app
    private val packages: PackageManager = app.packageManager

    suspend fun facts(): Map<String, String> = buildMap {
        put("app", app.packageName)
        put("appVersion", packages.getPackageInfo(app.packageName, 0).versionName.orEmpty())
        put("model", "${Build.MANUFACTURER} ${Build.MODEL}")
        put("os", Build.VERSION.RELEASE)
        put("sdk", Build.VERSION.SDK_INT.toString())
        put("abi", Build.SUPPORTED_ABIS.joinToString(","))
        put("rom", Build.DISPLAY)
        put("notifications", notifications())
        background()
        storage()
        put("linkMagnet", handler(view("magnet:?xt=urn:btih:0000000000000000000000000000000000000000")))
        put("linkEd2k", handler(view("ed2k://|file|probe|0|00000000000000000000000000000000|/")))
        put(
            "linkTorrent",
            handler(
                Intent(Intent.ACTION_VIEW)
                    .setDataAndType(Uri.parse("content://fluxdown.probe/probe.torrent"), "application/x-bittorrent"),
            ),
        )
        network()
        put("apkInstaller", ApkInstaller.defaultHandler(app))
        put("engine", host.hosts.local.state.value.connection.label)
    }

    /** 可直接附在反馈里的纯文本：[facts] 加上系统记录的历史退出原因。 */
    fun text(facts: Map<String, String>): String = buildString {
        for ((key, value) in facts) append(key).append(": ").appendLine(value)
        appendLine()
        appendLine("== process exit reasons (newest first) ==")
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            appendLine("unavailable below Android 11")
            return@buildString
        }
        val exits = app.getSystemService(ActivityManager::class.java)
            .getHistoricalProcessExitReasons(app.packageName, 0, MAX_EXITS)
        if (exits.isEmpty()) appendLine("(none recorded)")
        for (exit in exits) appendLine(describe(exit))
    }

    private fun notifications(): String {
        val manager = app.getSystemService(NotificationManager::class.java)
        return when {
            !manager.areNotificationsEnabled() -> "disabled"
            manager.notificationChannels.any { it.importance == NotificationManager.IMPORTANCE_NONE } -> "channelsBlocked"
            else -> "enabled"
        }
    }

    private fun MutableMap<String, String>.background() {
        val power = app.getSystemService(PowerManager::class.java)
        val activities = app.getSystemService(ActivityManager::class.java)
        put("batteryUnrestricted", power.isIgnoringBatteryOptimizations(app.packageName).toString())
        put("powerSave", power.isPowerSaveMode.toString())
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            put("backgroundRestricted", activities.isBackgroundRestricted.toString())
            put("standbyBucket", app.getSystemService(UsageStatsManager::class.java).appStandbyBucket.toString())
        }
        put("lowRam", activities.isLowRamDevice.toString())
        put("memoryClassMb", activities.memoryClass.toString())
    }

    /** 本机任务的保存目录。没有响应的存储卡不能让诊断一直等待。 */
    private suspend fun MutableMap<String, String>.storage() {
        val configured = host.hosts.local.state.value.config["default_save_dir"].orEmpty().trim()
        val directory = if (File(configured).isAbsolute) File(configured) else defaultLocalSaveDir(app)
        put("storageDir", directory.path)
        val probe = host.scope.async(Dispatchers.IO) {
            isLocalDirectoryWritable(directory.path) to nearestExistingDirectory(directory.path)?.let(::storageSpace)?.free
        }
        val result = withTimeoutOrNull(STORAGE_TIMEOUT_MS) { probe.await() }
        probe.cancel()
        put("storageWritable", result?.first?.toString() ?: "timeout")
        result?.second?.let { put("storageFreeBytes", it.toString()) }
    }

    private fun view(uri: String) = Intent(Intent.ACTION_VIEW, Uri.parse(uri))

    /**
     * 谁打开这类链接：`this`、`ask`（有多个候选、没设默认）、`missing`（本应用没有声明），否则是默认应用的包名。
     * 其他应用是否可见取决于清单的 `<queries>`。
     */
    private fun handler(intent: Intent): String {
        if (packages.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY).none { it.activityInfo.packageName == app.packageName }) {
            return "missing"
        }
        val target = packages.resolveActivity(intent, PackageManager.MATCH_DEFAULT_ONLY)?.activityInfo ?: return "ask"
        return when {
            target.packageName == app.packageName -> "this"
            target.packageName in RESOLVERS || target.name.endsWith("ResolverActivity") || target.name.endsWith("ChooserActivity") -> "ask"
            else -> target.packageName
        }
    }

    private fun MutableMap<String, String>.network() {
        val connectivity = app.getSystemService(ConnectivityManager::class.java)
        put("dataSaver", (connectivity.restrictBackgroundStatus == ConnectivityManager.RESTRICT_BACKGROUND_STATUS_ENABLED).toString())
        val network = connectivity.activeNetwork
        val capabilities = connectivity.getNetworkCapabilities(network)
        if (capabilities == null || !capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) {
            put("network", "none")
            return
        }
        put(
            "network",
            when {
                capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
                capabilities.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
                capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "wired"
                else -> "other"
            },
        )
        put("networkValidated", capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED).toString())
        put("metered", (!capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)).toString())
        put("vpn", capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN).toString())
        val addresses = connectivity.getLinkProperties(network)?.linkAddresses.orEmpty().map { it.address }
        put("ipv4", addresses.any { it is Inet4Address }.toString())
        put("ipv6", addresses.any { it is Inet6Address && !it.isLinkLocalAddress && !it.isLoopbackAddress }.toString())
    }

    @RequiresApi(Build.VERSION_CODES.R)
    private fun describe(exit: ApplicationExitInfo): String {
        val reason = when (exit.reason) {
            ApplicationExitInfo.REASON_ANR -> "ANR"
            ApplicationExitInfo.REASON_CRASH -> "CRASH"
            ApplicationExitInfo.REASON_CRASH_NATIVE -> "CRASH_NATIVE"
            ApplicationExitInfo.REASON_DEPENDENCY_DIED -> "DEPENDENCY_DIED"
            ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE -> "EXCESSIVE_RESOURCE_USAGE"
            ApplicationExitInfo.REASON_EXIT_SELF -> "EXIT_SELF"
            ApplicationExitInfo.REASON_FREEZER -> "FREEZER"
            ApplicationExitInfo.REASON_INITIALIZATION_FAILURE -> "INITIALIZATION_FAILURE"
            ApplicationExitInfo.REASON_LOW_MEMORY -> "LOW_MEMORY"
            ApplicationExitInfo.REASON_OTHER -> "OTHER"
            ApplicationExitInfo.REASON_PACKAGE_STATE_CHANGE -> "PACKAGE_STATE_CHANGE"
            ApplicationExitInfo.REASON_PACKAGE_UPDATED -> "PACKAGE_UPDATED"
            ApplicationExitInfo.REASON_PERMISSION_CHANGE -> "PERMISSION_CHANGE"
            ApplicationExitInfo.REASON_SIGNALED -> "SIGNALED"
            ApplicationExitInfo.REASON_USER_REQUESTED -> "USER_REQUESTED"
            ApplicationExitInfo.REASON_USER_STOPPED -> "USER_STOPPED"
            else -> "UNKNOWN(${exit.reason})"
        }
        return "${AppDiagnostics.timestamp(exit.timestamp)} pid=${exit.pid} $reason status=${exit.status} " +
            "importance=${exit.importance} pss=${exit.pss}KB rss=${exit.rss}KB desc=${exit.description.orEmpty()}"
    }

    private companion object {
        const val MAX_EXITS = 16
        const val STORAGE_TIMEOUT_MS = 5_000L
        val RESOLVERS = setOf("android", "com.android.intentresolver")
    }
}
