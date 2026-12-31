package com.fluxdown.core.browser

import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.CallArgs
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.get
import com.fluxdown.core.json.strOrNull
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/** 注入网页的脚本怎么拼，以及插件脚本调用的往返。 */
class InjectedScriptsTest {
    private val wire = mapOf(
        "identity" to "me@plugin", "id" to "s1", "version" to "1.0", "matches" to listOf("*://*/*"),
        "excludeMatches" to emptyList<String>(), "runAt" to "document_start", "world" to "isolated",
        "allFrames" to false, "code" to "x() // </script>",
    )

    private fun scripts(vararg changes: Map<String, Any?>) = PageScript.of(changes.map { CallArgs(wire + it) })

    @Test fun sourcesCannotSwallowTheWrapper() {
        assertEquals("((fluxdownConfig)=>{a // </script>\n})(null)", SnifferScript.compose("a // </script>", null))
        assertEquals("((fluxdownConfig)=>{a\n})({\"x\":1})", SnifferScript.compose("a", """{"x":1}"""))
        val script = scripts(emptyMap()).single()
        val source = script.compose("run() // runtime")
        assertTrue(source, source.startsWith("((fluxdownMeta,fluxdownRun)=>{run() // runtime\n})("))
        assertTrue(source, source.endsWith(",function(fluxdown){x() // </script>\n})"))
        val meta = Json.parse(source.substringAfter("\n})(").substringBefore(",function(fluxdown){"))
        assertEquals("s1", meta.strOrNull("scriptId"))
        assertEquals("isolated", meta.strOrNull("world"))
    }

    @Test fun theConfigurationMustBeOneJsonObject() {
        assertTrue(SnifferScript.isConfig("""{"packs":[]}"""))
        for (text in listOf("", "null", "[]", "{}) ; alert(1) ;({", "{\"a\":1}{}", "{a:1}", "{\"a\":\"${"x".repeat(SnifferScript.MAX_CONFIG)}\"}")) {
            assertFalse(text.take(40), SnifferScript.isConfig(text))
        }
    }

    @Test fun eachPluginHasItsOwnWorld() {
        assertEquals("fd.me.plugin", scripts(emptyMap()).single().worldName)
    }

    @Test fun unusableScriptSetsAreRefused() {
        for (change in listOf(
            mapOf("identity" to "no-at"), mapOf("identity" to "a@b.c"), mapOf("runAt" to "now"),
            mapOf("world" to "page"), mapOf("allFrames" to null), mapOf("matches" to "*"),
        )) assertThrows(change.toString(), BridgeException::class.java) { scripts(change) }
        assertThrows(BridgeException::class.java) { PageScript.of(List(257) { CallArgs(wire) }) }
    }

    @Test fun theSameSetInAnotherOrderIsNotAChange() {
        val a = mapOf("id" to "a")
        val b = mapOf("identity" to "other@plugin")
        assertEquals(scripts(a, b), scripts(b, a))
        for (change in listOf(mapOf("code" to "y()"), mapOf("version" to "2"), mapOf("matches" to listOf("https://a.test/*")))) {
            assertNotEquals(change.toString(), scripts(a, b), scripts(a + change, b))
        }
        assertNotEquals(scripts(a), scripts(a, b))
    }

    @Test fun scriptMessagesRoundTrip() {
        val call = ScriptMessage.parse("""{"c":7,"m":{"method":"download","args":{}}}""")!!
        assertEquals(7L, call.seq)
        assertEquals("download", Json.parse(call.message).strOrNull("method"))
        for (text in listOf("", "{", """{"m":{}}""", """{"c":1}""", """{"c":1,"m":"x"}""", """{"c":1,"m":{"p":"${"x".repeat(300_000)}"}}""")) {
            assertNull(text.take(40), ScriptMessage.parse(text))
        }
        assertEquals("""{"c":7,"r":{"ok":true}}""", ScriptMessage.reply(7, """{"ok":true}"""))
        // 不是 JSON 的答复不能拼出可执行内容。
        for (reply in listOf(null, "", "1},\"c\":2")) {
            val unavailable = Json.parse(ScriptMessage.reply(7, reply))
            assertEquals("unavailable", unavailable["r"].strOrNull("error"))
        }
    }

    @Test fun callsInFlightAreBoundedAndAnsweredOnce() {
        val calls = ScriptCalls<String>(max = 2)
        val first = calls.open("p", 1)!!
        assertNotNull(calls.open("p", 2))
        assertNull(calls.open("p", 3))
        assertEquals(1L, calls.close(first)!!.seq)
        assertNull(calls.close(first))
        assertNotEquals(first, calls.open("p", 1))
    }

    @Test fun aNewPageDropsOnlyTheOldPagesCalls() {
        val calls = ScriptCalls<String>()
        val old = calls.open("old", 1)!!
        calls.expecting()
        // 新网页的消息可能比换页回调先到。
        val early = calls.open("new", 1)!!
        calls.arrived()
        assertNull(calls.close(old))
        assertNotNull(calls.close(early))

        val next = calls.open("new", 2)!!
        // 没有经过网络的跳转：上一页的调用最迟在再下一次换页时丢掉。
        calls.arrived()
        calls.arrived()
        assertNull(calls.close(next))
    }
}
