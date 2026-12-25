package com.fluxdown.app.update

import android.content.Context
import android.content.pm.ApplicationInfo
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.content.pm.Signature
import android.os.Build
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.core.update.PackageSigners
import com.fluxdown.core.update.UpdateManualReason
import java.security.MessageDigest

/**
 * 自更新所需的本机环境：当前版本、ABI、能否自更新（[manualReason]）与签名证书。
 * 判定本身出错时不阻断，只记录：安装前还有一次预检。
 */
internal class InstallEnvironment(private val context: Context) {
    private val pm: PackageManager get() = context.packageManager

    /** `PackageInfo.versionName`（读不到为空串，更新器据此判定只能手动升级）。 */
    val currentVersion: String by lazy {
        try {
            installedInfo().versionName.orEmpty()
        } catch (e: PackageManager.NameNotFoundException) {
            AppDiagnostics.event("update: installed version is not readable")
            ""
        }
    }

    /** `Build.SUPPORTED_ABIS`（设备偏好顺序）。 */
    val supportedAbis: List<String> get() = Build.SUPPORTED_ABIS.toList()

    /** 不可自更新的原因：商店安装 → [UpdateManualReason.ManagedPackage]；可调试 / 非官方签名 → [UpdateManualReason.UnofficialBuild]。 */
    fun manualReason(): UpdateManualReason? {
        if (installedByStore()) return UpdateManualReason.ManagedPackage
        if (isUnofficial()) return UpdateManualReason.UnofficialBuild
        return null
    }

    @Suppress("DEPRECATION") // getInstallerPackageName：Android 11 以下没有 InstallSourceInfo
    private fun installedByStore(): Boolean = try {
        val installer = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            pm.getInstallSourceInfo(context.packageName).installingPackageName
        } else {
            pm.getInstallerPackageName(context.packageName)
        }
        installer in STORE_PACKAGES
    } catch (e: PackageManager.NameNotFoundException) {
        AppDiagnostics.event("update: install source is not readable")
        false
    } catch (e: IllegalArgumentException) {
        AppDiagnostics.event("update: install source is not readable")
        false
    }

    private fun isUnofficial(): Boolean {
        if (context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0) return true
        return try {
            // 多签名 / 轮换：取当前签名集合，任一不等于官方证书即视为非官方。
            val signers = signers(installedInfo()).current
            signers.isEmpty() || signers.any { it != OFFICIAL_CERT_SHA256 }
        } catch (e: PackageManager.NameNotFoundException) {
            AppDiagnostics.event("update: installed signature is not readable")
            false
        }
    }

    /** 已安装包的信息（含签名）。 */
    @Suppress("DEPRECATION") // PackageInfoFlags 重载自 API 33；更低版本需要 Int 版本
    fun installedInfo(): PackageInfo = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        pm.getPackageInfo(context.packageName, PackageManager.PackageInfoFlags.of(SIGNING_FLAGS.toLong()))
    } else {
        pm.getPackageInfo(context.packageName, SIGNING_FLAGS)
    }

    /** 未安装的 APK 文件的包信息（含签名）；无法解析，或系统取不出它的证书时为 null。 */
    fun archiveInfo(path: String): PackageInfo? = archiveInfo(path, SIGNING_FLAGS)

    /** 不读证书时能否解析，用来区分 [archiveInfo] 为 null 的两种原因。 */
    fun isParseable(path: String): Boolean = archiveInfo(path, 0) != null

    @Suppress("DEPRECATION")
    private fun archiveInfo(path: String, flags: Int): PackageInfo? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        pm.getPackageArchiveInfo(path, PackageManager.PackageInfoFlags.of(flags.toLong()))
    } else {
        pm.getPackageArchiveInfo(path, flags)
    }

    companion object {
        /**
         * API 28 起另取含轮换历史的签名信息。`GET_SIGNATURES` 始终要带：Android 9、10 与早期的 13
         * 读安装包文件时，只有带上它才会读取证书。
         */
        @Suppress("DEPRECATION")
        private val SIGNING_FLAGS = PackageManager.GET_SIGNATURES or
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) PackageManager.GET_SIGNING_CERTIFICATES else 0

        /** 官方发布签名证书的 SHA-256（小写十六进制）。 */
        const val OFFICIAL_CERT_SHA256 = "10f775efddc748a03bf690033fe830c4f72631504b8f8c88e132fdf765f83d50"

        /** 视为「商店托管」的安装来源包名：这些安装由商店负责更新。 */
        val STORE_PACKAGES = setOf(
            "com.android.vending",
            "org.fdroid.fdroid",
            "org.fdroid.basic",
            "com.huawei.appmarket",
            "com.xiaomi.market",
            "com.heytap.market",
            "com.oppo.market",
            "com.bbk.appstore",
            "com.sec.android.app.samsungapps",
            "com.amazon.venezia",
        )

        /** 需要以 [SIGNING_FLAGS] 读出的信息。 */
        @Suppress("DEPRECATION")
        fun signers(info: PackageInfo): PackageSigners {
            val signatures = digests(info.signatures)
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) return PackageSigners(emptySet(), signatures)
            val signing = info.signingInfo ?: return PackageSigners(emptySet(), signatures)
            val history = if (signing.hasMultipleSigners()) emptySet() else digests(signing.signingCertificateHistory)
            return PackageSigners(digests(signing.apkContentsSigners), signatures, history)
        }

        private fun digests(signatures: Array<Signature>?): Set<String> = signatures.orEmpty().map(::sha256).toSet()

        private fun sha256(signature: Signature): String =
            MessageDigest.getInstance("SHA-256").digest(signature.toByteArray()).joinToString("") { "%02x".format(it) }
    }
}
