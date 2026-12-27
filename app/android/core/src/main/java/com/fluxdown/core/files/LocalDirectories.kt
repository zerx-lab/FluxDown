package com.fluxdown.core.files

import java.io.File
import java.io.IOException
import java.nio.file.FileAlreadyExistsException
import java.nio.file.Files
import java.nio.file.InvalidPathException

// 本机目录的纯路径规则与读写探测，不依赖 Android。

private val directoryOrder = Comparator<File> { left, right ->
    val order = left.name.compareTo(right.name, ignoreCase = true)
    if (order != 0) order else left.name.compareTo(right.name)
}

/** 绝对且规范化的目录；空、相对或含非法字符的路径抛 [IOException]。 */
fun normalizedLocalDirectory(path: String): File {
    if (path.isBlank()) throw IOException("Directory path must not be blank")
    val directory = File(path)
    if (!directory.isAbsolute) throw IOException("Directory path must be absolute: $path")
    return try {
        directory.toPath().normalize().toFile()
    } catch (failure: InvalidPathException) {
        throw IOException("Invalid directory path: $path", failure)
    }
}

/** 直接下级的非隐藏目录；读不了的目录是错误，不当作空目录。 */
fun listLocalDirectories(path: String): List<File> {
    val directory = normalizedLocalDirectory(path)
    val children = try {
        directory.listFiles { child -> !child.name.startsWith('.') && child.isDirectory }
    } catch (failure: SecurityException) {
        throw IOException("Cannot read directory: ${directory.path}", failure)
    } ?: throw IOException("Cannot read directory: ${directory.path}")
    return children.sortedWith(directoryOrder)
}

/** [path] 自身或最近的、仍存在的上级目录；没有时为 null。 */
fun nearestExistingDirectory(path: String): File? {
    var current: File? = try {
        normalizedLocalDirectory(path)
    } catch (_: IOException) {
        return null
    }
    while (current != null) {
        if (current.isDirectory) return current
        current = current.parentFile
    }
    return null
}

/** 新文件夹名称不可用的原因。 */
enum class FolderNameError { Blank, Invalid, TooLong }

fun validateFolderName(name: String): FolderNameError? {
    val trimmed = name.trim()
    return when {
        trimmed.isEmpty() -> FolderNameError.Blank
        trimmed == "." || trimmed == ".." || trimmed.any { it == '/' || it == '\u0000' } -> FolderNameError.Invalid
        trimmed.toByteArray(Charsets.UTF_8).size > 255 -> FolderNameError.TooLong
        else -> null
    }
}

/** 在 [parent] 下建 [name]：已有同名文件夹直接使用，已有同名文件是错误。 */
fun createChildDirectory(parent: String, name: String): String {
    val error = validateFolderName(name)
    if (error != null) throw IOException("Invalid folder name: $error")
    val child = File(normalizedLocalDirectory(parent), name.trim())
    try {
        if (child.isDirectory) return child.path
        if (child.exists()) throw IOException("A file with this name exists: ${child.path}")
        // `File.mkdir` 不说明原因，空间不足就无从得知。
        Files.createDirectory(child.toPath())
    } catch (failure: FileAlreadyExistsException) {
        // 刚刚由别处建好的同样可用。
        if (!child.isDirectory) throw failure
    } catch (failure: SecurityException) {
        throw IOException("Cannot create directory: ${child.path}", failure)
    }
    return child.path
}

/** 需要时创建目录，并实际创建、写入、删除一个探针文件。返回规范化路径。 */
fun prepareLocalDirectory(path: String): String {
    try {
        val directory = normalizedLocalDirectory(path)
        if (!directory.isDirectory && !directory.mkdirs() && !directory.isDirectory) {
            throw IOException("Cannot create directory: ${directory.path}")
        }
        val probe = Files.createTempFile(directory.toPath(), ".fluxdown-write-", ".tmp")
        try {
            Files.newOutputStream(probe).use { it.write(0) }
        } catch (failure: Exception) {
            try {
                Files.delete(probe)
            } catch (cleanupFailure: Exception) {
                failure.addSuppressed(cleanupFailure)
            }
            throw failure
        }
        Files.delete(probe)
        return directory.path
    } catch (failure: SecurityException) {
        throw IOException("Cannot access directory: $path", failure)
    }
}

/** 同 [prepareLocalDirectory] 的判定，但不留下为探测而创建的目录。 */
fun isLocalDirectoryWritable(path: String): Boolean {
    val created = ArrayList<File>()
    return try {
        var missing: File? = normalizedLocalDirectory(path)
        while (missing != null && !missing.exists()) {
            created += missing
            missing = missing.parentFile
        }
        prepareLocalDirectory(path)
        true
    } catch (_: IOException) {
        false
    } finally {
        // 由深到浅，只删空目录：期间有别的内容写进来就保留。
        for (directory in created) if (!directory.delete()) break
    }
}

/** 按路径分段比较，不按字符串前缀。 */
fun isPathInStorageRoot(path: String, root: File): Boolean {
    val directory = File(path)
    if (!directory.isAbsolute || !root.isAbsolute) return false
    return try {
        directory.toPath().normalize().startsWith(root.toPath().normalize())
    } catch (_: InvalidPathException) {
        false
    }
}

/** 规范化，并把主存储的别名（`/sdcard`、`/storage/self/primary`）换成 [primaryRoot]。 */
fun sharedStoragePath(path: String, primaryRoot: File): File? {
    val candidate = File(path)
    if (!candidate.isAbsolute) return null
    return try {
        val candidatePath = candidate.toPath()
        val primary = primaryRoot.toPath()
        val sdcard = File("/sdcard").toPath()
        val selfPrimary = File("/storage/self/primary").toPath()
        when {
            candidatePath.startsWith(sdcard) -> primary.resolve(sdcard.relativize(candidatePath))
            candidatePath.startsWith(selfPrimary) -> primary.resolve(selfPrimary.relativize(candidatePath))
            else -> candidatePath
        }.normalize().toFile()
    } catch (_: InvalidPathException) {
        null
    }
}

/**
 * Android 11+ 对所有应用隐藏 `Android/data` 与 `Android/obb`，有「所有文件访问」也不例外；
 * 只有应用自己的目录可以访问。
 */
fun isProtectedAppDataPath(path: String, primaryRoot: File, volumeRoots: List<File>, appRoots: List<File>): Boolean {
    val directory = sharedStoragePath(path, primaryRoot) ?: return false
    if (isInAppRoots(directory, primaryRoot, appRoots)) return false
    return (volumeRoots + primaryRoot).any { root ->
        isPathInStorageRoot(directory.path, File(root, "Android/data")) || isPathInStorageRoot(directory.path, File(root, "Android/obb"))
    }
}

/** 需要共享存储授权的路径：包含 `/storage` 本身，不含应用自己的目录。 */
fun isSharedStorageAccessPath(path: String, primaryRoot: File, volumeRoots: List<File>, appRoots: List<File>): Boolean {
    val directory = sharedStoragePath(path, primaryRoot) ?: return false
    if (isInAppRoots(directory, primaryRoot, appRoots)) return false
    return directory == File("/storage") ||
        isPathInStorageRoot(directory.path, primaryRoot) ||
        volumeRoots.any { isPathInStorageRoot(directory.path, it) }
}

private fun isInAppRoots(directory: File, primaryRoot: File, appRoots: List<File>): Boolean = appRoots.any { root ->
    sharedStoragePath(root.path, primaryRoot)?.let { isPathInStorageRoot(directory.path, it) } == true
}

/** 路径所在的可移除卷根（`/storage/<卷 id>`），不论它此刻是否挂载；主存储与其他位置为 null。 */
fun removableVolumeRoot(path: String, primaryRoot: File): File? {
    val directory = sharedStoragePath(path, primaryRoot) ?: return null
    if (isPathInStorageRoot(directory.path, primaryRoot)) return null
    val names = directory.toPath()
    if (names.nameCount < 2 || names.getName(0).toString() != "storage") return null
    val volume = names.getName(1).toString()
    return if (volume == "emulated" || volume == "self") null else File("/storage", volume)
}
