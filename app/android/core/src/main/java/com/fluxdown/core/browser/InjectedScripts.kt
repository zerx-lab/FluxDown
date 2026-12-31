package com.fluxdown.core.browser

import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.CallArgs
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.jsonObject

/** 嗅探脚本与界面给它的配置。 */
object SnifferScript {
    const val MAX_CONFIG = 1 shl 20

    /** 配置直接拼进脚本：必须是一个完整的 JSON 对象。 */
    fun isConfig(text: String): Boolean = text.length <= MAX_CONFIG && Json.parseOrNull(text) is JsonValue.Obj

    /** [config] 为 null 时脚本用随包规则。换行隔开源码末尾的行注释。 */
    fun compose(source: String, config: String?): String =
        "((fluxdownConfig)=>{$source\n})(${config ?: "null"})"
}

/** 用户已同意的一条插件页面脚本（契约 §3.11 `BrowserScript`）。 */
data class PageScript(
    val identity: String,
    val id: String,
    val version: String,
    val matches: List<String>,
    val excludeMatches: List<String>,
    val runAt: String,
    /** 在插件自己的隔离环境里运行；否则在网页的环境里。 */
    val isolated: Boolean,
    val allFrames: Boolean,
    val code: String,
) {
    /** 隔离环境的名字。identity 里没有 `.`，换掉 `@` 后不会重名。 */
    val worldName: String get() = "fd." + identity.replace('@', '.')

    /** 交给 WebView 的注入范围（[matches] 推出）；为空时不注入。 */
    val originRules: Set<String> by lazy { MatchPattern.originRules(matches) }

    private val wanted by lazy { matches.mapNotNull(MatchPattern::parse) }
    private val excluded by lazy { excludeMatches.mapNotNull(MatchPattern::parse) }

    /**
     * 这个框架里该不该有它。[url] 是完整地址时按路径与 [excludeMatches] 判断；只知道来源（[originOnly]，内嵌框架）
     * 时只比网站。
     */
    fun runsOn(url: String, originOnly: Boolean, mainFrame: Boolean): Boolean {
        if (!mainFrame && !allFrames) return false
        if (!originOnly) return wanted.any { it.matches(url) } && excluded.none { it.matches(url) }
        return wanted.any { it.matchesOrigin(url) } && excluded.none { it.coversEveryPath && it.matchesOrigin(url) }
    }

    /** [runtime]（`browser/page-script.js`）在前，插件源码包成函数交给它按时机调用。 */
    fun compose(runtime: String): String {
        val meta = jsonObject(
            "identity" to identity, "scriptId" to id, "version" to version, "world" to if (isolated) "isolated" else "main",
            "matches" to matches, "excludeMatches" to excludeMatches, "runAt" to runAt, "allFrames" to allFrames,
        ).toJson()
        return "((fluxdownMeta,fluxdownRun)=>{$runtime\n})($meta,function(fluxdown){$code\n})"
    }

    companion object {
        private const val MAX_SCRIPTS = 256
        private const val MAX_PATTERNS = 256
        private const val MAX_TEXT = 2_048
        private const val MAX_CODE = 8 shl 20
        private val IDENTITY = Regex("[a-z0-9_-]{1,128}@[a-z0-9_-]{1,128}")
        private val RUN_AT = setOf("document_start", "document_end", "document_idle")
        private val ORDER = compareBy<PageScript>({ it.identity }, { it.id })

        /** `browser.setScripts` 的参数。按插件与 id 排好：同一组脚本换了次序仍然相等。 */
        fun of(args: List<CallArgs>): List<PageScript> {
            if (args.size > MAX_SCRIPTS) throw BridgeException.invalid("too many scripts")
            var total = 0L
            return args.map { fields ->
                val script = PageScript(
                    fields.string("identity"), fields.string("id"), fields.string("version"),
                    fields.strings("matches"), fields.strings("excludeMatches"), fields.string("runAt"),
                    when (fields.string("world")) {
                        "isolated" -> true
                        "main" -> false
                        else -> throw BridgeException.invalid("unknown script world")
                    },
                    fields.bool("allFrames"), fields.string("code"),
                )
                total += script.code.length
                val patterns = script.matches + script.excludeMatches
                if (!IDENTITY.matches(script.identity) || script.runAt !in RUN_AT || total > MAX_CODE ||
                    script.id.length > MAX_TEXT || script.version.length > MAX_TEXT ||
                    patterns.size > MAX_PATTERNS || patterns.any { it.length > MAX_TEXT }
                ) throw BridgeException.invalid("script cannot be injected")
                script
            }.sortedWith(ORDER)
        }
    }
}
