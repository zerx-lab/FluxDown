package com.fluxdown.core.browser

import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.longOrNull
import java.util.UUID

/** 插件脚本运行时与外壳之间的消息：`{"c": <序号>, "m": <请求>}` 换 `{"c": <序号>, "r": <答复>}`。 */
object ScriptMessage {
    /** 请求本身 256 KiB，另加信封。 */
    private const val MAX_LENGTH = 256 * 1024 + 64
    private const val UNAVAILABLE = """{"ok":false,"error":"unavailable"}"""

    class Call(val seq: Long, val message: String)

    fun parse(text: String?): Call? {
        if (text == null || text.length > MAX_LENGTH) return null
        val json = Json.parseOrNull(text) as? JsonValue.Obj ?: return null
        val seq = json.longOrNull("c") ?: return null
        val message = json["m"] as? JsonValue.Obj ?: return null
        return Call(seq, message.toJson())
    }

    /** [reply] 为 null 或不是 JSON 时答复不可用，脚本的调用不会一直悬着。 */
    fun reply(seq: Long, reply: String?): String {
        val value = reply?.takeIf { Json.parseOrNull(it) != null } ?: UNAVAILABLE
        return """{"c":$seq,"r":$value}"""
    }
}

/**
 * 一个标签页里交给界面、还没有答复的脚本调用。[T] 是答复要发往的地方。非线程安全。
 *
 * 换页后旧网页的调用不用再答：跳转开始时记一次（[expecting]），新网页换上来时（[arrived]）丢掉那之前的；
 * 新网页自己的调用一定在跳转开始之后，即使比换页回调先到也不会被丢。
 */
class ScriptCalls<T>(private val max: Int = MAX_IN_FLIGHT) {
    class Call<T>(val target: T, val seq: Long, val generation: Int)

    private val pending = HashMap<String, Call<T>>()
    private var generation = 0

    /** @return 交给界面的调用 id；在途的太多时为 null。id 不重复使用：迟到的答复不会答给另一个调用。 */
    fun open(target: T, seq: Long): String? {
        if (pending.size >= max) return null
        val id = UUID.randomUUID().toString()
        pending[id] = Call(target, seq, generation)
        return id
    }

    /** 每个 id 只能取一次。 */
    fun close(id: String): Call<T>? = pending.remove(id)

    fun expecting() {
        generation++
    }

    fun arrived() {
        val current = generation
        pending.values.removeAll { it.generation < current }
        generation++
    }

    private companion object {
        const val MAX_IN_FLIGHT = 64
    }
}
