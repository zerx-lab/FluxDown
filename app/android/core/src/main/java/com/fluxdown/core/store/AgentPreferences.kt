package com.fluxdown.core.store

import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.boolOrNull
import com.fluxdown.core.json.get
import com.fluxdown.core.json.objOrNull
import com.fluxdown.core.json.stringOrNull

/** `agent.preferences` 分区的偏好值，外壳只读。 */
data class AgentPreferences(private val values: Map<String, JsonValue> = emptyMap()) {
    operator fun get(key: String): JsonValue? = values[key]

    fun bool(key: String, default: Boolean): Boolean = values[key].boolOrNull ?: default

    fun string(key: String, default: String): String = values[key].stringOrNull ?: default

    companion object {
        val Empty = AgentPreferences()

        /** 分区缺失或损坏时为空。 */
        fun parse(json: String?): AgentPreferences {
            val values = Json.parseOrNull(json)["values"].objOrNull ?: return Empty
            return AgentPreferences(values)
        }
    }
}
