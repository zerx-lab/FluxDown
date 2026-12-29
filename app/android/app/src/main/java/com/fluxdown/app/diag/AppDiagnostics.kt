package com.fluxdown.app.diag

import android.content.Context
import android.os.Build
import android.os.Process
import android.os.SystemClock
import android.util.Log
import com.fluxdown.core.bridge.Failure
import com.fluxdown.core.diag.LogRedactor
import com.fluxdown.core.diag.PowerTrace
import com.fluxdown.core.json.strOrNull
import java.io.File
import java.io.IOException
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * 外壳自己的事件日志：Rust 引擎日志之外，记录前台服务启停、会话开合、更新安装、未捕获异常等进程层面的事实，
 * 用来区分「后台消失」是内存回收、崩溃、前台服务超时还是厂商系统清理。
 *
 * 优先写应用专属外部目录的 `logs/diagnostics/android/`，不可写时退回内部目录。只留在本机，不上传；
 * 用户授权后由 [sharedLogs] 复制到共享目录。
 */
object AppDiagnostics {
    const val EVENTS = "app-events.log"

    private const val TAG = "FluxDiag"
    private const val DIR = "diagnostics"

    private const val MAX_REASON = 500

    /** 超过即轮转为 `.1`，两份合计不超过它的两倍。 */
    private const val MAX_BYTES = 256L * 1024

    /** 外部诊断日志根，引擎日志也写在这里；外部存储不可用时为 null。 */
    var externalLogRoot: File? = null
        private set

    /** 引擎与 agent 可能写入的日志根目录，外部存储优先。 */
    lateinit var nativeLogRoots: List<File>
        private set

    internal lateinit var sharedLogs: SharedDiagnosticLogs
        private set

    /** 发热与耗电的状态变化。只在主线程使用。 */
    internal val power = PowerTrace(SystemClock::elapsedRealtime, ::event)

    private lateinit var privateDir: File

    /** 当前写入事件日志的目录；[install] 之前为 null。 */
    @Volatile
    var eventDir: File? = null
        private set

    /** 进程启动时调用一次。未捕获异常记录之后交回原处理器，崩溃行为不变。 */
    fun install(context: Context) {
        // 与更早的内部日志分开：那里可能含有异常消息。
        privateDir = File(context.noBackupFilesDir, "$DIR/redacted")
        externalLogRoot = try {
            context.getExternalFilesDir(null)?.let { File(it, "logs/$DIR") }
        } catch (e: SecurityException) {
            Log.w(TAG, "external diagnostics storage unavailable", e)
            null
        }
        nativeLogRoots = listOfNotNull(externalLogRoot, File(context.filesDir, "fluxdown/diagnostic-logs"))
        sharedLogs = SharedDiagnosticLogs(context.applicationContext, nativeLogRoots, ::eventDir)
        eventDir = externalLogRoot?.let { File(it, "android") } ?: privateDir
        val previous = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, error ->
            try {
                failure("uncaught exception", error)
                sharedLogs.publishCrash()
            } finally {
                previous?.uncaughtException(thread, error)
            }
        }
        event("process start pid=${Process.myPid()} sdk=${Build.VERSION.SDK_INT}")
        sharedLogs.start()
    }

    /** 记录一条事件，任意线程可用。只传受控的状态、错误码和计量，不传链接、文件名、凭据或异常消息。 */
    fun event(message: String) {
        Log.i(TAG, message)
        synchronized(this) {
            val dir = eventDir ?: return
            try {
                append(dir, message)
                sharedLogs.eventsChanged()
            } catch (e: IOException) {
                Log.w(TAG, "event log write failed", e)
                if (dir == privateDir) return
                eventDir = privateDir
                try {
                    append(privateDir, message)
                    sharedLogs.eventsChanged()
                } catch (fallback: IOException) {
                    Log.w(TAG, "private event log write failed", fallback)
                }
            }
        }
    }

    /** 记录一次失败：[what] 之后是异常类型与代码栈，不含异常消息。 */
    fun failure(what: String, error: Throwable) = event(stackSummary(what, error))

    /**
     * 记录外壳给出的失败原因：界面只显示 `text`，英文说明与系统原文只在这里留下。
     * 写入前过一遍脱敏规则；文件名与路径可能保留，与日志设置里的说明一致。
     */
    fun rejected(what: String, failure: Failure) {
        val message = LogRedactor.redact(failure.message).replace(Regex("\\s+"), " ").take(MAX_REASON)
        event("$what (${listOfNotNull(failure.code, failure.data.strOrNull("reason")).joinToString()}): $message")
    }

    private fun append(dir: File, message: String) = try {
        if (!dir.mkdirs() && !dir.isDirectory) throw IOException("cannot create diagnostics directory")
        val file = File(dir, EVENTS)
        if (file.length() > MAX_BYTES) {
            val rotated = File(dir, "$EVENTS.1")
            if (rotated.exists() && !rotated.delete()) throw IOException("cannot remove previous event log")
            if (!file.renameTo(rotated)) throw IOException("cannot rotate event log")
        }
        file.appendText("${timestamp(System.currentTimeMillis())} $message\n")
    } catch (e: SecurityException) {
        throw IOException("diagnostics storage access denied", e)
    }

    fun timestamp(millis: Long): String =
        SimpleDateFormat("yyyy-MM-dd HH:mm:ss.SSS Z", Locale.ROOT).format(Date(millis))

    private fun stackSummary(what: String, error: Throwable): String = buildString {
        append(what)
        var cause: Throwable? = error
        repeat(8) {
            val current = cause ?: return@buildString
            append("\n  ").append(current.javaClass.name)
            for (frame in current.stackTrace.take(32)) {
                append("\n    at ").append(frame.className).append('.').append(frame.methodName)
                    .append(':').append(frame.lineNumber)
            }
            cause = current.cause
        }
    }
}
