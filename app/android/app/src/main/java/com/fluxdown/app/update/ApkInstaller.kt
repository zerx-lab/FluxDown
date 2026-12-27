package com.fluxdown.app.update

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import androidx.core.content.pm.PackageInfoCompat
import com.fluxdown.app.R
import com.fluxdown.app.files.contentUri
import com.fluxdown.app.i18n.str
import com.fluxdown.core.update.SignerMatch
import com.fluxdown.core.update.UpdateFailure
import com.fluxdown.core.update.UpdatePolicy
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

internal sealed interface InstallOutcome {
    /** 预检通过，[intent] 只能在应用可见时拉起。 */
    class Ready(val intent: Intent) : InstallOutcome

    /** 没有交接。[UpdateFailure.Verify] 会让更新器删除这个包。 */
    class Rejected(val failure: UpdateFailure, val detail: String) : InstallOutcome
}

/**
 * 把已校验的更新包交给安装程序：`ACTION_VIEW` 加只读地址，与文件管理器打开 APK 是同一入口，
 * 走用户设定的默认安装程序，由它向用户确认。
 *
 * 不用 `PackageInstaller` 会话：它的确认界面固定交给系统安装器，部分国行 MIUI / HyperOS 对第三方会话直接回
 * `INSTALL_FAILED_ABORTED`。「安装未知应用」的授权由安装程序自己引导，这里不预检。
 */
internal class ApkInstaller(private val context: Context, private val env: InstallEnvironment) {
    /** [chooser]：不用默认安装程序，让用户重新选择。 */
    suspend fun prepare(packagePath: String, chooser: Boolean): InstallOutcome = withContext(Dispatchers.IO) {
        val file = File(packagePath)
        precheck(file)?.let { return@withContext it }
        val uri = contentUri(context, file)
            ?: return@withContext InstallOutcome.Rejected(UpdateFailure.Install, "package is outside the shared directories")
        val view = viewIntent(uri)
        InstallOutcome.Ready(
            if (chooser) Intent.createChooser(view, context.str(R.string.mobileUpdateChooserTitle)) else view,
        )
    }

    /**
     * 包名必须是自身、签名证书与已安装的一致（允许轮换）、版本不低于已安装。
     * 读不到信息时同样不安装，但保留安装包：重新下载也不会改变结果。
     */
    private fun precheck(file: File): InstallOutcome.Rejected? {
        val archive = env.archiveInfo(file.path)
            ?: return if (env.isParseable(file.path)) unverifiable("cannot read the package certificate") else rejected("unreadable package")
        if (archive.packageName != context.packageName) return rejected("package name mismatch: ${archive.packageName}")
        val installed = try {
            env.installedInfo()
        } catch (_: PackageManager.NameNotFoundException) {
            return unverifiable("cannot read the installed package")
        }
        val installedSigners = InstallEnvironment.signers(installed)
        val archiveSigners = InstallEnvironment.signers(archive)
        when (SignerMatch.of(installedSigners, archiveSigners)) {
            SignerMatch.Same -> Unit
            SignerMatch.Different -> return rejected(
                "${UpdatePolicy.SIGNATURE_MISMATCH}: installed=${installedSigners.current} package=${archiveSigners.current}",
            )
            SignerMatch.Unreadable -> {
                val side = if (installedSigners.current.isEmpty()) "installed" else "package"
                return unverifiable("cannot read the $side certificate")
            }
        }
        val archiveCode = PackageInfoCompat.getLongVersionCode(archive)
        val installedCode = PackageInfoCompat.getLongVersionCode(installed)
        return if (archiveCode < installedCode) rejected("version downgrade: $archiveCode < $installedCode") else null
    }

    /** 包不可用，由更新器删除。 */
    private fun rejected(detail: String) = InstallOutcome.Rejected(UpdateFailure.Verify, detail)

    /** 无法核对，不说明包有问题。 */
    private fun unverifiable(detail: String) = InstallOutcome.Rejected(UpdateFailure.Install, detail)

    companion object {
        private fun viewIntent(uri: Uri): Intent = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, "application/vnd.android.package-archive")
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)

        /** 打开 APK 的默认处理者，供诊断报告区分系统安装器、第三方安装程序与未设默认。 */
        fun defaultHandler(context: Context): String =
            viewIntent(Uri.parse("content://${context.packageName}.files/probe.apk"))
                .resolveActivity(context.packageManager)?.flattenToShortString() ?: "none"
    }
}
