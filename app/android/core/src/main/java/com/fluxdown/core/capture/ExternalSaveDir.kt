package com.fluxdown.core.capture

import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.arrayOrNull
import com.fluxdown.core.json.bool
import com.fluxdown.core.json.str
import com.fluxdown.core.store.HostState
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.nio.file.InvalidPathException
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.NoSuchFileException
import java.nio.file.Path

/**
 * 来源应用指定的本机保存目录。直接使用要同时满足：在用户用过的目录之内、位于系统保护的
 * [protectedRoot]、解析后没有经过链接改道。只有这时才创建目录并试写，其余交给用户确认。
 *
 * @param privateRoots 应用私有数据，任何情况都不接受。
 * @param protectedRoot 其他应用改写不了的目录；引擎重启后仍按字符串路径打开，别处的路径可能已被替换。
 */
class ExternalSaveDir(
    private val privateRoots: List<File>,
    private val protectedRoot: File?,
    private val isWritable: (String) -> Boolean,
) {
    /** [path] 是解析后的真实路径；不可写时保留来源给出的原文。 */
    data class Checked(val path: String, val state: SaveDirState)

    fun check(path: String, trustedRoots: List<String>): Checked {
        val rejected = Checked(path, SaveDirState.Unwritable)
        val destination = resolve(path)?.takeUnless(::isPrivate) ?: return rejected
        val resolved = destination.toString()
        if (!isTrusted(path, destination, trustedRoots)) return Checked(resolved, SaveDirState.Confirm)
        return if (isWritable(resolved)) Checked(resolved, SaveDirState.Ready) else rejected
    }

    private fun isTrusted(path: String, destination: Path, trustedRoots: List<String>): Boolean {
        val root = protectedRoot?.let { normalized(it.path) } ?: return false
        if (destination != normalized(path) || !destination.startsWith(root)) return false
        return trustedRoots.any { trusted ->
            val configured = normalized(trusted)
            configured != null && destination.startsWith(configured) && resolve(trusted) == configured
        }
    }

    private fun isPrivate(path: Path): Boolean = privateRoots.any { root ->
        val resolved = resolve(root.path) ?: return true
        path.startsWith(resolved)
    }

    private fun normalized(value: String): Path? = try {
        File(value.trim()).toPath().takeIf { it.isAbsolute }?.normalize()
    } catch (_: InvalidPathException) {
        null
    }

    /** 先解析实际存在的祖先，再拼回不存在的目录；不能先折叠 `..`，也不能把悬空链接当作不存在。 */
    private fun resolve(value: String): Path? = try {
        resolveAbsolute(File(value.trim()).toPath())?.takeIf { it.toString().let { path -> path == path.trim() } }
    } catch (_: InvalidPathException) {
        null
    } catch (_: IOException) {
        null
    } catch (_: SecurityException) {
        null
    }

    private fun resolveAbsolute(path: Path): Path? {
        if (!path.isAbsolute) return null
        var prefix = path
        while (true) {
            try {
                val real = prefix.toRealPath()
                return if (prefix == path) real else real.resolve(path.subpath(prefix.nameCount, path.nameCount))
            } catch (_: NoSuchFileException) {
                val name = prefix.fileName?.toString() ?: return null
                if (name == "." || name == ".." || !Files.notExists(prefix, NOFOLLOW_LINKS)) return null
                prefix = prefix.parent ?: return null
            }
        }
    }

    companion object {
        private const val CATEGORIES_PREF = "custom_categories"

        /** 用户用过的目录：主机默认目录、各分类的目录、上次保存目录。 */
        fun trustedRoots(state: HostState): List<String> {
            val stored = state.preferences[CATEGORIES_PREF]
            val categories = (if (stored is JsonValue.Str) Json.parseOrNull(stored.value) else stored).arrayOrNull.orEmpty()
            val categoryDirs = categories
                .filterNot { it.bool("isBuiltin") && it.str("builtinType") == "all" }
                .map { it.str("saveDir") }
            return (listOf(state.config["default_save_dir"].orEmpty()) + categoryDirs +
                state.preferences.string(SilentCapture.LAST_SAVE_DIR_PREF, "")).filter(String::isNotBlank)
        }
    }
}
