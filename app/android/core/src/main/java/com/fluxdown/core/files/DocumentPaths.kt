package com.fluxdown.core.files

import java.io.File

/** 系统文件夹选择结果对应的真实位置。 */
sealed interface DocumentLocation {
    data class Local(val path: String) : DocumentLocation

    /** 属于本机存储，但所在的卷此刻没有挂载。 */
    data class Unmounted(val volumeId: String) : DocumentLocation

    /** 网盘等没有文件路径的来源。 */
    data object NoPath : DocumentLocation
}

/** 引擎按文件路径写入，因此要把 SAF 的文档 id 换算成路径；换算不了时如实返回，不改用其他目录。 */
object DocumentPaths {
    const val EXTERNAL_STORAGE = "com.android.externalstorage.documents"
    const val DOWNLOADS = "com.android.providers.downloads.documents"

    fun resolve(
        authority: String?,
        documentId: String,
        primary: File,
        publicDownload: File,
        volumes: List<File>,
    ): DocumentLocation = when (authority) {
        EXTERNAL_STORAGE -> externalStorage(documentId, primary, volumes)
        DOWNLOADS -> when {
            documentId == "downloads" -> DocumentLocation.Local(publicDownload.path)
            documentId.startsWith("raw:/") -> DocumentLocation.Local(documentId.removePrefix("raw:"))
            else -> DocumentLocation.NoPath
        }
        else -> DocumentLocation.NoPath
    }

    /** [EXTERNAL_STORAGE] 的文档 id 对应的位置。同一个文件夹可能有两种 id，要按这里的结果比较。 */
    fun externalStorage(documentId: String, primary: File, volumes: List<File>): DocumentLocation {
        val separator = documentId.indexOf(':')
        if (separator <= 0) return DocumentLocation.NoPath
        val volumeId = documentId.substring(0, separator)
        val root = when (volumeId) {
            "primary" -> primary
            // 旧系统把「文档」单列为一个根。
            "home" -> File(primary, "Documents")
            else -> volumes.firstOrNull { it.name.equals(volumeId, ignoreCase = true) }
                ?: return DocumentLocation.Unmounted(volumeId)
        }
        val relative = documentId.substring(separator + 1).trim('/')
        val path = if (relative.isEmpty()) root else File(root, relative)
        return if (isPathInStorageRoot(path.path, root)) DocumentLocation.Local(path.path) else DocumentLocation.NoPath
    }
}
