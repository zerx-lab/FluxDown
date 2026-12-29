package com.fluxdown.core.plugins

import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonException
import com.fluxdown.core.json.JsonValue
import java.security.MessageDigest

/** 插件包与插件数据的命名规则（契约 §3.13）。 */
object PluginRules {
    /** 单个包全部文件内容的上限，同 `daemon.plugin.ui.package`。 */
    const val MAX_PACKAGE_BYTES = 4 * 1024 * 1024

    /** 包内相对路径按段拆开；空段、`.`、`..`、反斜杠、冒号、以 `/` 开头一律 `invalidArgument`。 */
    fun segments(path: String): List<String> {
        val segments = path.split('/')
        val bad = segments.any { it.isEmpty() || it == "." || it == ".." } ||
            path.any { it == '\\' || it == ':' || it == '\u0000' }
        if (bad) throw BridgeException.invalid("unsafe path in plugin package")
        return segments
    }

    /** `key` 与 `scope` 是不可信文本，只用哈希当目录名。 */
    fun directoryName(text: String): String =
        MessageDigest.getInstance("SHA-256").digest(text.encodeToByteArray()).joinToString("") { "%02x".format(it) }

    /** 包的 [key] 归属 [scopes] 之一：以 `scope/` 开头，`a@b` 不会匹配 `a@bc`。 */
    fun keyBelongs(key: String, scopes: List<String>): Boolean = scopes.any { key.startsWith("$it/") }

    /** 存储记录的 [scope] 就是 [scopes] 之一或在它之下（只给主机时清掉它的全部插件）。 */
    fun scopeBelongs(scope: String, scopes: List<String>): Boolean = scopes.any { scope == it || scope.startsWith("$it/") }

    /**
     * 同一界面的各版本共用的前缀 `<hostId>/<identity>/<viewId>/`（key 是
     * `<hostId>/<identity>/<viewId>/<packageRevision>/<版本>`）；形状不对时为 null，不参与清理。
     */
    fun viewPrefix(key: String): String? {
        var end = -1
        repeat(3) {
            end = key.indexOf('/', end + 1)
            if (end < 0) return null
        }
        return key.substring(0, end + 1)
    }
}

/** NSH 能力授权的过滤（契约 §3.13）。 */
object PluginCapabilities {
    /** 插件界面与宿主之间的全部通道。 */
    private val HOST = JsonValue.Arr(listOf(JsonValue.Str("fluxdown.*"), JsonValue.Str("portable.*")))
    private val FLAGS = listOf("audio", "clipboard", "picker", "homeDir")

    /**
     * 组件属性 [requested] 与外壳上限的交集，JSON 文本：只留契约列出的键，`host` 固定，类型不对的键丢弃。
     * 不是 JSON 对象时抛 `invalidArgument`。`fs`、`webview`、`network.sockets` 从不给：应用目录里有数据库与凭据。
     */
    fun grant(requested: String): String {
        val asked = try {
            Json.parse(requested) as? JsonValue.Obj
        } catch (e: JsonException) {
            throw BridgeException(BridgeException.Code.INVALID_ARGUMENT, "capabilities are not JSON", cause = e)
        } ?: throw BridgeException.invalid("capabilities must be a JSON object")

        val out = LinkedHashMap<String, JsonValue>()
        out["host"] = HOST
        strings((asked["network"] as? JsonValue.Obj)?.get("hosts"))?.let {
            out["network"] = JsonValue.Obj(mapOf("hosts" to it))
        }
        when (val openUrl = asked["openUrl"]) {
            is JsonValue.Bool -> out["openUrl"] = openUrl
            is JsonValue.Obj -> strings(openUrl["schemes"])?.let { out["openUrl"] = JsonValue.Obj(mapOf("schemes" to it)) }
            else -> Unit
        }
        for (flag in FLAGS) (asked[flag] as? JsonValue.Bool)?.let { out[flag] = it }
        return JsonValue.Obj(out).toJson()
    }

    private fun strings(value: JsonValue?): JsonValue.Arr? =
        (value as? JsonValue.Arr)?.takeIf { array -> array.items.all { it is JsonValue.Str } }
}
