package com.fluxdown.app.files

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.Environment
import android.os.storage.StorageManager
import androidx.core.content.ContextCompat
import com.fluxdown.app.R
import com.fluxdown.app.i18n.str
import com.fluxdown.core.files.isSharedStorageAccessPath
import com.fluxdown.core.files.prepareLocalDirectory
import com.fluxdown.core.files.sharedStoragePath
import java.io.File
import java.io.IOException

/**
 * 本机主机的默认保存目录：应用专属外部目录，不需要存储权限，卸载时随应用清理。
 * 首次启动写给引擎的 `default_save_dir` 也是它。
 */
fun defaultLocalSaveDir(context: Context): File =
    context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: File(context.filesDir, "downloads")

/**
 * 系统公共下载目录（`/storage/emulated/0/Download`）。引擎按路径写入：
 * Android 11 起需要所有文件访问，Android 8–10 需要存储运行时权限。
 */
fun publicDownloadSaveDir(): File =
    Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)

/** 一个已挂载存储卷的根目录；[label] 是系统给出的卷名。 */
class StorageRoot(val label: String, val path: String, val removable: Boolean)

/** 目录浏览与授权判断共用的布局：主存储、已挂载的卷、不需要权限的应用自有目录。 */
class StorageLayout(val primary: File, val volumes: List<StorageRoot>, val appRoots: List<File>) {
    val volumeFiles: List<File> get() = volumes.map { File(it.path) }
}

/** 会访问存储服务，放在 IO 线程调用。 */
fun storageLayout(context: Context): StorageLayout {
    val primary = Environment.getExternalStorageDirectory()
    val internalLabel = context.str(R.string.mobileLocalFolderInternal)
    val sdLabel = context.str(R.string.mobileLocalFolderSdCard)
    val externalFiles = context.getExternalFilesDirs(null).filterNotNull()
    val mounted = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        context.getSystemService(StorageManager::class.java).storageVolumes
            .filter { it.state == Environment.MEDIA_MOUNTED || it.state == Environment.MEDIA_MOUNTED_READ_ONLY }
            .mapNotNull { volume ->
                val dir = volume.directory ?: return@mapNotNull null
                val label = if (volume.isPrimary) internalLabel else volume.getDescription(context).ifBlank { sdLabel }
                StorageRoot(label, dir.path, !volume.isPrimary)
            }
    } else {
        // Android 8–10 没有 StorageVolume.directory：由 <卷>/Android/data/<包名>/files 反推卷根。
        externalFiles
            .filter { Environment.getExternalStorageState(it) == Environment.MEDIA_MOUNTED }
            .mapNotNull { it.parentFile?.parentFile?.parentFile?.parentFile }
            .map { root ->
                val isPrimary = root.path == primary.path
                StorageRoot(if (isPrimary) internalLabel else sdLabel, root.path, !isPrimary)
            }
    }.distinctBy { it.path }
    val volumes =
        if (mounted.any { it.path == primary.path }) mounted
        else listOf(StorageRoot(internalLabel, primary.path, false)) + mounted
    val appRoots = externalFiles.mapNotNull { it.parentFile } + context.filesDir + context.cacheDir
    return StorageLayout(primary, volumes, appRoots)
}

private val HIDDEN_SUBTREES = arrayOf("Android/data", "Android/obb", "Android/sandbox")

/**
 * [path] 在系统外部存储文档提供者里的 id；不在任何已挂载的卷上时为 null。
 * [restrictAppDirectories]：排除系统文件界面列不出的应用目录（Android 11 起，包括本应用自己的）。
 */
fun StorageLayout.folderDocumentId(path: String, restrictAppDirectories: Boolean = true): String? {
    val normalized = sharedStoragePath(path, primary)?.path ?: return null
    val volume = volumes.firstOrNull { normalized == it.path || normalized.startsWith("${it.path}/") } ?: return null
    val relative = normalized.removePrefix(volume.path).trimStart('/')
    if (restrictAppDirectories && HIDDEN_SUBTREES.any { isWithin(relative, it) }) return null
    val volumeId = if (volume.path == primary.path) "primary" else File(volume.path).name
    return "$volumeId:$relative"
}

private fun isWithin(relative: String, subtree: String): Boolean =
    relative.startsWith(subtree, ignoreCase = true) &&
        (relative.length == subtree.length || relative[subtree.length] == '/')

/**
 * 按路径写入共享存储的授权：Android 11 起是「所有文件访问」，更低版本是存储运行时权限
 * （Android 10 另靠清单里的 `requestLegacyExternalStorage`）。
 */
fun hasSharedStorageAccess(context: Context): Boolean =
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        Environment.isExternalStorageManager()
    } else {
        ContextCompat.checkSelfPermission(context, Manifest.permission.WRITE_EXTERNAL_STORAGE) ==
            PackageManager.PERMISSION_GRANTED
    }

/** [path] 在共享存储里而且还没有授权：浏览或保存之前要先授权。 */
fun canRequestStorageAccess(context: Context, layout: StorageLayout, path: String): Boolean =
    !hasSharedStorageAccess(context) &&
        isSharedStorageAccessPath(path, layout.primary, layout.volumeFiles, layout.appRoots)

/**
 * 本机保存目录能否写入，不存在时先创建。空路径表示由引擎决定，视为可写。
 *
 * 没有权限的目录（拼错的 `Android/dta/…`、其他应用的私有目录）要到下载开始后才会报
 * `Operation not permitted`，提交前在这里拦住。远端主机的路径不能在手机上校验。
 * 会写探针文件，放在 IO 线程调用。
 */
fun isLocalDirWritable(path: String): Boolean = try {
    prepareLocalSaveDir(path)
    true
} catch (_: IOException) {
    false
}

/** 同 [isLocalDirWritable]，不能写入时抛出原因。 */
fun prepareLocalSaveDir(path: String) {
    if (path.isNotBlank()) prepareLocalDirectory(path.trim())
}
