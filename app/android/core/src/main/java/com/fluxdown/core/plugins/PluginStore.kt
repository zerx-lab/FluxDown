package com.fluxdown.core.plugins

import com.fluxdown.core.bridge.BridgeException
import java.io.File
import java.io.IOException
import java.util.Base64
import java.util.UUID

/** `plugins.stage` 的一个文件；`encoding` 为 `utf8` 或 `base64`。 */
class StagedFile(val path: String, val encoding: String, val data: String)

/**
 * 一个插件界面的存储目录与图片缓存目录。[temporary] 非 null 时是一次性的，用完整个删除；
 * 这样的界面没有 [cache]：图片不落盘。
 */
class PluginSpace(val data: File, val cache: File?, val temporary: File?)

/**
 * 插件界面落盘（契约 §3.13）。都是阻塞 IO，调用方串行使用（同一时刻只有一个操作）。
 *
 * ```
 * cache/packages/<hash(key)>/{key, entry, files/…}   落盘的包，系统可随时清掉
 * cache/runtime/<name>/…                             随包运行时的副本
 * cache/images/<hash(scope)>/                        插件下载的图片
 * cache/once/<uuid>/                                 没有数据归属的界面
 * cache/staging/<uuid>/                              写到一半的包
 * data/<hash(scope)>/{scope, storage/}               插件的存储
 * ```
 */
class PluginStore(private val cache: File, private val data: File) {
    private val packages = File(cache, "packages")
    private val runtimes = File(cache, "runtime")
    private val images = File(cache, "images")
    private val once = File(cache, "once")
    private val staging = File(cache, "staging")

    /** 上一个进程留下的一次性目录与写到一半的包。 */
    fun purge() {
        once.deleteRecursively()
        staging.deleteRecursively()
    }

    /**
     * 写入一个插件包，同一 [key] 整个替换；全部校验通过后才动磁盘。包自带的能力声明、应用清单与更新器配置丢弃。
     * [runtime] 是兼容层运行时的目录（`base: "gpui"`）：它的 `bundle.js` 接在入口内容之后，资产放在入口旁。
     * 随后删掉同一界面的其他版本，[inUse] 里正在显示的除外。
     */
    fun stage(key: String, entry: String, files: List<StagedFile>, runtime: File?, inUse: Set<String>) {
        val entryPath = PluginRules.segments(entry)
        val folder = entryPath.dropLast(1)
        if (reserved(entryPath)) throw BridgeException.invalid("entry is a reserved file")

        var total = 0
        val contents = LinkedHashMap<List<String>, ByteArray>()
        for (file in files) {
            val path = PluginRules.segments(file.path)
            val bytes = decode(file)
            total += bytes.size
            if (total > PluginRules.MAX_PACKAGE_BYTES) throw BridgeException.invalid("plugin package is too large")
            if (!reserved(path)) contents[path] = bytes
        }
        val script = contents[entryPath] ?: throw BridgeException.invalid("entry is not in the package")

        val draft = File(staging, UUID.randomUUID().toString())
        try {
            val root = File(draft, FILES)
            val home = File(root, folder.joinToString("/"))
            mkdirs(home)
            if (runtime != null) File(runtime, ASSETS).takeIf { it.isDirectory }?.copyRecursively(File(home, ASSETS))
            for ((path, bytes) in contents) {
                val target = File(root, path.joinToString("/"))
                mkdirs(target.parentFile!!)
                target.writeBytes(bytes)
            }
            if (runtime != null) {
                File(home, entryPath.last()).outputStream().use { out ->
                    out.write(script)
                    out.write('\n'.code)
                    File(runtime, BUNDLE).inputStream().use { it.copyTo(out) }
                }
            }
            File(home, APP).writeText(APP_JSON)
            File(draft, KEY).writeText(key)
            File(draft, ENTRY).writeText(entry)
            replace(draft, File(packages, PluginRules.directoryName(key)))
        } finally {
            draft.deleteRecursively()
        }
        prune(key, inUse)
    }

    fun staged(key: String): Boolean = entry(key) != null

    /** 已落盘的包的入口脚本；没有（或缓存被系统清过）时为 null。 */
    fun entry(key: String): File? {
        val root = File(packages, PluginRules.directoryName(key))
        val record = File(root, ENTRY)
        if (!record.isFile) return null
        return File(File(root, FILES), record.readText()).takeIf { it.isFile }
    }

    /** 把随包运行时复制到缓存：[fill] 写进一个新目录，写完整体替换。返回它的入口脚本。 */
    fun installRuntime(name: String, fill: (File) -> Unit): File {
        val draft = File(staging, UUID.randomUUID().toString())
        val target = File(runtimes, name)
        try {
            fill(draft)
            if (!File(draft, BUNDLE).isFile) throw IOException("plugin runtime has no $BUNDLE")
            replace(draft, target)
        } finally {
            draft.deleteRecursively()
        }
        return File(target, BUNDLE)
    }

    /** 已经复制好的运行时目录；还没有（或缓存被系统清过）时为 null。 */
    fun runtime(name: String): File? = File(runtimes, name).takeIf { File(it, BUNDLE).isFile }

    /** [scope] 的目录，空串 = 一次性。只算路径，建目录用 [create]。 */
    fun space(scope: String): PluginSpace {
        if (scope.isEmpty()) {
            val root = File(once, UUID.randomUUID().toString())
            return PluginSpace(File(root, STORAGE), null, root)
        }
        val name = PluginRules.directoryName(scope)
        return PluginSpace(File(File(data, name), STORAGE), File(images, name), null)
    }

    fun create(space: PluginSpace, scope: String) {
        mkdirs(space.data)
        space.cache?.let(::mkdirs)
        // 记下原文：[forget] 按它匹配。
        if (space.temporary == null) File(space.data.parentFile, SCOPE).writeText(scope)
    }

    fun release(space: PluginSpace) {
        space.temporary?.deleteRecursively()
    }

    /** 删除 [scopes] 的存储、图片缓存与名下的包。 */
    fun forget(scopes: List<String>) {
        data.listFiles()?.forEach { directory ->
            val record = File(directory, SCOPE)
            if (record.isFile && PluginRules.scopeBelongs(record.readText(), scopes)) {
                delete(File(images, directory.name))
                delete(directory)
            }
        }
        forEachPackage { directory, key -> if (PluginRules.keyBelongs(key, scopes)) delete(directory) }
    }

    /**
     * 包里不采用的文件，任意层级、不分大小写：能力与应用清单只认外壳写的那份；
     * `assets/nsh-updater.json` 会让引擎改跑别处下载的包。
     */
    private fun reserved(path: List<String>): Boolean =
        path.any { it.equals(CAPABILITIES, ignoreCase = true) || it.equals(APP, ignoreCase = true) } ||
            path.size >= 2 && path[path.size - 2].equals(ASSETS, ignoreCase = true) &&
            path.last().equals(UPDATER, ignoreCase = true)

    private fun prune(key: String, inUse: Set<String>) {
        val prefix = PluginRules.viewPrefix(key) ?: return
        forEachPackage { directory, other ->
            if (other != key && other !in inUse && other.startsWith(prefix)) directory.deleteRecursively()
        }
    }

    private fun forEachPackage(action: (File, String) -> Unit) {
        packages.listFiles()?.forEach { directory ->
            val record = File(directory, KEY)
            if (record.isFile) action(directory, record.readText())
        }
    }

    private fun decode(file: StagedFile): ByteArray = when (file.encoding) {
        "utf8" -> file.data.encodeToByteArray()
        "base64" -> try {
            Base64.getDecoder().decode(file.data)
        } catch (e: IllegalArgumentException) {
            throw BridgeException(BridgeException.Code.INVALID_ARGUMENT, "invalid base64 in plugin package", cause = e)
        }
        else -> throw BridgeException.invalid("unknown encoding in plugin package")
    }

    /** [draft] 换到 [target] 的位置；换不过去时原来的内容留在原处。 */
    private fun replace(draft: File, target: File) {
        mkdirs(target.parentFile!!)
        val old = File(staging, UUID.randomUUID().toString())
        val replaced = target.exists()
        if (replaced) rename(target, old)
        try {
            rename(draft, target)
        } catch (e: IOException) {
            if (replaced) rename(old, target)
            throw e
        }
        old.deleteRecursively()
    }

    private fun rename(from: File, to: File) {
        if (!from.renameTo(to)) throw IOException("cannot move a plugin directory into place")
    }

    private fun mkdirs(directory: File) {
        if (!directory.isDirectory && !directory.mkdirs()) throw IOException("cannot create a plugin directory")
    }

    private fun delete(directory: File) {
        if (!directory.deleteRecursively()) throw IOException("cannot delete plugin data")
    }

    companion object {
        const val BUNDLE = "bundle.js"
        const val CAPABILITIES = "capabilities.json"
        private const val APP = "app.json"
        private const val APP_JSON = """{"id":"com.fluxdown.plugin"}"""
        private const val UPDATER = "nsh-updater.json"
        private const val ASSETS = "assets"
        private const val FILES = "files"
        private const val KEY = "key"
        private const val ENTRY = "entry"
        private const val SCOPE = "scope"
        private const val STORAGE = "storage"
    }
}
