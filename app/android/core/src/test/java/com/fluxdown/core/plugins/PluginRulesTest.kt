package com.fluxdown.core.plugins

import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

class PluginRulesTest {
    private fun rejected(action: () -> Unit) {
        val error = assertThrows(BridgeException::class.java) { action() }
        assertEquals(BridgeException.Code.INVALID_ARGUMENT, error.code)
    }

    private fun grant(requested: String) = Json.parse(PluginCapabilities.grant(requested))

    @Test
    fun unsafePathsAreRejected() {
        val unsafe = listOf(
            "", "/", "/a", "a/", "a//b", ".", "..", "./a", "a/./b", "../a", "a/..", "a\\b", "..\\a", "c:a",
            "a/b:c", "a\u0000b",
        )
        for (path in unsafe) rejected { PluginRules.segments(path) }
        assertEquals(listOf("ui", "assets", "..a", ".b"), PluginRules.segments("ui/assets/..a/.b"))
    }

    @Test
    fun scopesMatchWholeSegments() {
        assertEquals(true, PluginRules.keyBelongs("local/a@b/view/1/2", listOf("local/a@b")))
        assertEquals(false, PluginRules.keyBelongs("local/a@bc/view/1/2", listOf("local/a@b")))
        assertEquals(false, PluginRules.scopeBelongs("local/a@bc", listOf("local/a@b")))
        assertEquals(true, PluginRules.scopeBelongs("local/a@b", listOf("local")))
        assertEquals(false, PluginRules.scopeBelongs("locale/a@b", listOf("local")))
    }

    @Test
    fun versionsOfAViewShareAPrefix() {
        assertEquals("h/a@b/main/", PluginRules.viewPrefix("h/a@b/main/3/1.0.0"))
        assertNull(PluginRules.viewPrefix("h/a@b/main"))
    }

    @Test
    fun grantKeepsOnlyContractKeys() {
        val requested = """
            {"host":["app.*","*"],"network":{"hosts":["a.example"],"sockets":["a.example:1"],"http":[{"host":"*"}]},
             "fs":{"read":["/"],"write":["/"]},"webview":{"hosts":["*"]},"process":{"exit":true},
             "openUrl":{"schemes":["https","mailto"]},"audio":true,"clipboard":false,"picker":true,"homeDir":true,
             "statusBar":true,"notifications":true,"mystery":1}
        """
        val expected = """
            {"host":["fluxdown.*","portable.*"],"network":{"hosts":["a.example"]},"openUrl":{"schemes":["https","mailto"]},
             "audio":true,"clipboard":false,"picker":true,"homeDir":true}
        """
        assertEquals(Json.parse(expected), grant(requested))
    }

    @Test
    fun grantAlwaysFixesTheHostChannelsAndNothingElseByDefault() {
        assertEquals(Json.parse("""{"host":["fluxdown.*","portable.*"]}"""), grant("{}"))
        assertEquals(Json.parse("""{"host":["fluxdown.*","portable.*"],"openUrl":true}"""), grant("""{"openUrl":true}"""))
    }

    @Test
    fun valuesOfTheWrongTypeGrantNothing() {
        val requested = """{"network":{"hosts":["a",1]},"openUrl":"yes","audio":"true","clipboard":1}"""
        assertEquals(Json.parse("""{"host":["fluxdown.*","portable.*"]}"""), grant(requested))
    }

    @Test
    fun malformedCapabilitiesAreRejected() {
        for (text in listOf("", "{", "[]", "\"all\"", "null", "{\"audio\":true}x")) {
            rejected { PluginCapabilities.grant(text) }
        }
    }
}
