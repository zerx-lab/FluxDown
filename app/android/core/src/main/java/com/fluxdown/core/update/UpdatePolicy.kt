package com.fluxdown.core.update

/** 更新的调度 / 提示判定（纯函数，无平台依赖）。 */
object UpdatePolicy {
    /** 前台自动检查的最短间隔：6 小时。 */
    const val CHECK_INTERVAL_MS = 6L * 60 * 60 * 1000

    /** [ApkInstaller][com.fluxdown.app.update.ApkInstaller] 预检发现签名证书不符时的详情前缀，界面据此选文案。 */
    const val SIGNATURE_MISMATCH = "signature mismatch"

    const val CHANNEL_STABLE = "stable"
    const val CHANNEL_FRONTIER = "frontier"

    /** 默认更新渠道：当前版本带 `-rc` 预发布后缀（预览构建）→ frontier，否则 stable。 */
    fun defaultChannel(versionName: String): String =
        if (versionName.contains("-rc")) CHANNEL_FRONTIER else CHANNEL_STABLE

    /**
     * 自动检查的节流：开关关闭不检查；从未检查（[lastCheckMs] ≤ 0）立即检查；否则距上次满 [CHECK_INTERVAL_MS]。
     * [interrupted]：上个进程留下了没装完的更新包。更新器重启后不记得它，要重新检查才能接着下载与核对，因此不受间隔限制。
     */
    fun shouldCheck(nowMs: Long, lastCheckMs: Long, autoCheck: Boolean, interrupted: Boolean = false): Boolean {
        if (!autoCheck) return false
        if (interrupted || lastCheckMs <= 0) return true
        return nowMs - lastCheckMs >= CHECK_INTERVAL_MS
    }

    /** 自动下载：有可一键更新的新版本、用户没在下载中取消过该版本，且网络允许（非计量，或未限制仅 Wi-Fi）。 */
    fun shouldAutoDownload(status: AppUpdateStatus, unmetered: Boolean, wifiOnly: Boolean, declinedVersion: String): Boolean =
        status.phase == UpdatePhase.Available &&
            status.hasUpdate &&
            status.manualReason == null &&
            status.latestVersion != declinedVersion &&
            (unmetered || !wifiOnly)

    /**
     * 是否提示用户有新版本（通知 / 应用内 toast）：确有新版本、未被跳过、同一版本只提示一次。
     * 阶段为 Available / Downloading / Ready 之一（用户还有事可做）；手动升级原因也提示（可前往官网）。
     */
    fun shouldNotify(status: AppUpdateStatus, notifiedVersion: String, skippedVersion: String): Boolean {
        if (!status.hasUpdate || status.latestVersion.isEmpty()) return false
        if (status.phase !in NOTIFY_PHASES) return false
        return status.latestVersion != notifiedVersion && status.latestVersion != skippedVersion
    }

    private val NOTIFY_PHASES = setOf(UpdatePhase.Available, UpdatePhase.Downloading, UpdatePhase.Ready)
}
