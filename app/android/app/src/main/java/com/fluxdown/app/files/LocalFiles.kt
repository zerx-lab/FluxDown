package com.fluxdown.app.files

import android.content.Context
import android.os.Build
import android.os.Environment
import android.os.StatFs
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import com.fluxdown.app.R
import com.fluxdown.app.host.failure
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.BridgeException.Code
import com.fluxdown.core.export.ExportSource
import com.fluxdown.core.files.isPathInStorageRoot
import com.fluxdown.core.files.normalizedLocalDirectory
import com.fluxdown.core.files.removableVolumeRoot
import com.fluxdown.core.files.sharedStoragePath
import java.io.File
import java.io.IOException

// 本机路径的状态判定：把系统错误区分成已删除、无权限、存储已拔出。全部在 IO 线程调用。

internal class LocalEntry(val file: File, val isDirectory: Boolean)

/** 绝对的规范化路径；否则 `invalidArgument`。 */
internal fun Context.localPath(path: String): File = try {
    normalizedLocalDirectory(path)
} catch (e: IOException) {
    throw failure(Code.INVALID_ARGUMENT, "not an absolute path", R.string.mobileSaveDirInvalid, cause = e)
}

/** 路径上现有的文件或目录。 */
internal fun Context.localEntry(path: String): LocalEntry {
    val file = localPath(path)
    requireMounted(file.path)
    val mode = try {
        Os.stat(file.path).st_mode
    } catch (e: ErrnoException) {
        throw fileFailure(e)
    }
    return when {
        OsConstants.S_ISDIR(mode) -> LocalEntry(file, isDirectory = true)
        OsConstants.S_ISREG(mode) -> LocalEntry(file, isDirectory = false)
        else -> throw failure(Code.UNSUPPORTED, "neither a file nor a folder", R.string.mobileOpenFileFailed)
    }
}

/** 实际打开一次：分区存储下看得到的文件不一定读得了（例如重装之后）。 */
internal fun Context.requireReadable(file: File) {
    try {
        Os.close(Os.open(file.path, OsConstants.O_RDONLY, 0))
    } catch (e: ErrnoException) {
        throw fileFailure(e)
    }
}

private fun Context.fileFailure(e: ErrnoException): BridgeException = when (e.errno) {
    OsConstants.ENOENT, OsConstants.ENOTDIR -> failure(Code.NOT_FOUND, "file not found", R.string.mobileFileNotFound, cause = e)
    OsConstants.EACCES, OsConstants.EPERM -> storageAccessDenied(e)
    OsConstants.EIO, OsConstants.ENODEV, OsConstants.ENXIO, OsConstants.ENOTCONN, OsConstants.ESTALE -> storageUnavailable(e)
    else -> failure(Code.IO_ERROR, "cannot open the file", R.string.mobileOpenFileFailed, cause = e)
}

internal fun Context.storageAccessDenied(cause: Throwable? = null): BridgeException {
    val text = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) R.string.mobileAllFilesDescNative else R.string.mobileStoragePermDesc
    return failure(Code.PERMISSION_DENIED, "no access to shared storage", text, cause = cause)
}

private fun Context.storageUnavailable(cause: Throwable? = null) =
    failure(Code.UNAVAILABLE, "the storage volume is not available", R.string.appStorageUnavailable, cause = cause)

/** 路径所在的存储卷已拔出或未挂载时抛 `unavailable`。 */
internal fun Context.requireMounted(path: String) {
    val primary = Environment.getExternalStorageDirectory()
    val root = removableVolumeRoot(path, primary)
        ?: primary.takeIf { root -> sharedStoragePath(path, primary)?.let { isPathInStorageRoot(it.path, root) } == true }
        ?: return
    if (!isMounted(root)) throw storageUnavailable()
}

/**
 * 任务的成品已被删除；所在的存储卡此刻没有挂载时不能断定，为 false。
 * 引擎先删文件再删记录，所以记录消失时文件还在，就是只清理了记录。
 */
internal fun isResultDeleted(path: String): Boolean =
    ExportSource.isDeleted(File(path), removableVolumeRoot(path, Environment.getExternalStorageDirectory()))

internal fun isMounted(root: File): Boolean = when (Environment.getExternalStorageState(root)) {
    Environment.MEDIA_MOUNTED, Environment.MEDIA_MOUNTED_READ_ONLY -> true
    // 部分厂商的附加存储（如应用分身）不在系统卷列表里；真正拔出的卷连挂载点也不存在。
    Environment.MEDIA_UNKNOWN -> root.isDirectory
    else -> false
}

internal class StorageSpace(val free: Long, val total: Long)

/** 所在文件系统的空间；读不到（刚被拔出）时为 null。 */
internal fun storageSpace(directory: File): StorageSpace? = try {
    val stat = StatFs(directory.path)
    StorageSpace(stat.availableBytes, stat.totalBytes)
} catch (_: IllegalArgumentException) {
    null
}
