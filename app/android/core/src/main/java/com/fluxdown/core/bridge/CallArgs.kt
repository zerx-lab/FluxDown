package com.fluxdown.core.bridge

import com.fluxdown.core.json.JsonValue

/**
 * 一次 `host.call` 的参数。NSH 交来的是 Map / List / String / Number / Boolean / null；
 * 缺少必填字段或类型不符以 `invalidArgument` 失败。
 */
class CallArgs(data: Any?) {
    private val fields: Map<*, *> = when (data) {
        null -> emptyMap<String, Any?>()
        is Map<*, *> -> data
        else -> throw BridgeException.invalid("arguments must be an object")
    }

    operator fun contains(key: String): Boolean = fields.containsKey(key)

    fun string(key: String): String = stringOrNull(key) ?: throw missing(key)

    fun stringOrNull(key: String): String? = when (val value = fields[key]) {
        null -> null
        is String -> value
        else -> throw mismatch(key)
    }

    fun bool(key: String): Boolean = boolOrNull(key) ?: throw missing(key)

    fun boolOrNull(key: String): Boolean? = when (val value = fields[key]) {
        null -> null
        is Boolean -> value
        else -> throw mismatch(key)
    }

    fun longOrNull(key: String): Long? = when (val value = fields[key]) {
        null -> null
        is Number -> value.toLong()
        else -> throw mismatch(key)
    }

    fun strings(key: String): List<String> = when (val value = fields[key]) {
        null -> throw missing(key)
        is List<*> -> value.map { it as? String ?: throw mismatch(key) }
        else -> throw mismatch(key)
    }

    /** 字段的原始映射，值未经转换。 */
    fun map(key: String): Map<String, Any?> = when (val value = fields[key]) {
        null -> throw missing(key)
        is Map<*, *> -> value.entries.associate { (it.key as? String ?: throw mismatch(key)) to it.value }
        else -> throw mismatch(key)
    }

    /** 对象数组，逐个按参数读取。 */
    fun objects(key: String): List<CallArgs> = when (val value = fields[key]) {
        null -> throw missing(key)
        is List<*> -> value.map { CallArgs(it as? Map<*, *> ?: throw mismatch(key)) }
        else -> throw mismatch(key)
    }

    /** 字段的 JSON 文本；缺失或为 null 时返回 null。 */
    fun json(key: String): String? = fields[key]?.let { JsonValue.from(it).toJson() }

    private fun missing(key: String) = BridgeException.invalid("missing argument: $key")

    private fun mismatch(key: String) = BridgeException.invalid("argument has the wrong type: $key")
}
