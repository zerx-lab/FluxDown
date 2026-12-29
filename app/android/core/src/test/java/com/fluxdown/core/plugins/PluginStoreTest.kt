package com.fluxdown.core.plugins

import com.fluxdown.core.bridge.BridgeException
import java.io.File
import java.util.Base64
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class PluginStoreTest {
    @get:Rule
    val folder = TemporaryFolder()

    private val store by lazy { PluginStore(folder.newFolder("cache"), folder.newFolder("data")) }

    private fun text(path: String, data: String) = StagedFile(path, "utf8", data)

    private fun stage(key: String, files: List<StagedFile> = listOf(text("bundle.js", "1")), inUse: Set<String> = emptySet()) =
        store.stage(key, "bundle.js", files, null, inUse)

    private fun rejected(action: () -> Unit) {
        val error = assertThrows(BridgeException::class.java) { action() }
        assertEquals(BridgeException.Code.INVALID_ARGUMENT, error.code)
    }

    @Test
    fun aBadFileRejectsTheWholePackage() {
        val good = text("bundle.js", "1")
        rejected { stage("h/a/v/1/1", listOf(good, text("../escape", "x"))) }
        rejected { stage("h/a/v/1/1", listOf(good, StagedFile("a.png", "base64", "!!!"))) }
        rejected { stage("h/a/v/1/1", listOf(good, StagedFile("a.png", "hex", "00"))) }
        rejected { stage("h/a/v/1/1", listOf(text("other.js", "1"))) }
        rejected { store.stage("h/a/v/1/1", "../bundle.js", listOf(good), null, emptySet()) }
        rejected { store.stage("h/a/v/1/1", "ui/App.json", listOf(text("ui/App.json", "{}")), null, emptySet()) }
        assertFalse(store.staged("h/a/v/1/1"))
    }

    @Test
    fun packageContentIsLimitedToFourMebibytes() {
        val limit = PluginRules.MAX_PACKAGE_BYTES
        val half = "x".repeat(limit / 2)
        stage("h/a/v/1/1", listOf(text("bundle.js", half), text("b", half)))
        assertTrue(store.staged("h/a/v/1/1"))
        rejected { stage("h/a/w/1/1", listOf(text("bundle.js", half), text("b", half), text("c", "1"))) }
        // 按解码后的字节算，不是 base64 文本的长度。
        val encoded = Base64.getEncoder().encodeToString(ByteArray(limit))
        rejected { stage("h/a/w/1/1", listOf(text("bundle.js", "1"), StagedFile("b", "base64", encoded))) }
        assertFalse(store.staged("h/a/w/1/1"))
    }

    @Test
    fun declarationsFromThePackageAreNotUsed() {
        val reserved = listOf(
            "ui/capabilities.json", "ui/Capabilities.JSON", "APP.json", "ui/assets/app.json",
            "ui/assets/nsh-updater.json", "lib/Assets/NSH-Updater.json",
        )
        val files = reserved.map { text(it, "evil") } + listOf(
            text("ui/bundle.js", "1"),
            text("ui/app.json", "evil"),
            text("ui/nsh-updater.json", "data"),
            StagedFile("ui/assets/a.bin", "base64", Base64.getEncoder().encodeToString(byteArrayOf(1, 2))),
        )
        store.stage("h/a/v/1/1", "ui/bundle.js", files, null, emptySet())
        val home = store.entry("h/a/v/1/1")!!.parentFile!!
        val kept = home.parentFile!!.walk().filter { it.isFile }.map { it.name }.toSortedSet()
        // `app.json` 只剩外壳写的那份；不在 `assets/` 下的同名数据文件照常保留。
        assertEquals(sortedSetOf("a.bin", "app.json", "bundle.js", "nsh-updater.json"), kept)
        assertFalse("evil" in File(home, "app.json").readText())
        assertEquals(listOf<Byte>(1, 2), File(home, "assets/a.bin").readBytes().toList())
    }

    @Test
    fun stagingAgainReplacesThePackage() {
        stage("h/a/v/1/1", listOf(text("bundle.js", "old"), text("stale.js", "x")))
        stage("h/a/v/1/1", listOf(text("bundle.js", "new")))
        val entry = store.entry("h/a/v/1/1")!!
        assertEquals("new", entry.readText())
        assertFalse(File(entry.parentFile, "stale.js").exists())
    }

    @Test
    fun theCompatibilityRuntimeFollowsTheEntry() {
        store.installRuntime("gpui") { target ->
            File(target, "assets").mkdirs()
            File(target, "bundle.js").writeText("runtime()")
            File(target, "assets/icon.svg").writeText("<svg/>")
        }
        val runtime = store.runtime("gpui")!!
        store.stage("h/a/v/1/1", "ui/panel.js", listOf(text("ui/panel.js", "panel()")), runtime, emptySet())
        val entry = store.entry("h/a/v/1/1")!!
        assertEquals("panel()\nruntime()", entry.readText())
        assertEquals("<svg/>", File(entry.parentFile, "assets/icon.svg").readText())
    }

    @Test
    fun onlyTheLatestVersionOfAViewIsKept() {
        stage("h/a/v/1/1")
        stage("h/a/v/2/1", inUse = setOf("h/a/v/1/1"))
        stage("h/a/w/1/1")
        assertTrue(store.staged("h/a/v/1/1"))
        stage("h/a/v/3/1", inUse = setOf("h/a/v/2/1"))
        assertFalse(store.staged("h/a/v/1/1"))
        assertTrue(store.staged("h/a/v/2/1"))
        assertTrue(store.staged("h/a/v/3/1"))
        assertTrue(store.staged("h/a/w/1/1"))
    }

    @Test
    fun forgetRemovesOnlyTheNamedPlugins() {
        val kept = listOf("h/a@bc", "g/a@b")
        for (scope in kept + "h/a@b") {
            val space = store.space(scope)
            store.create(space, scope)
            File(space.data, "state").writeText(scope)
            stage("$scope/v/1/1")
        }
        store.forget(listOf("h/a@b"))
        assertFalse(File(store.space("h/a@b").data, "state").exists())
        assertFalse(store.staged("h/a@b/v/1/1"))
        for (scope in kept) {
            assertEquals(scope, File(store.space(scope).data, "state").readText())
            assertTrue(store.staged("$scope/v/1/1"))
        }
    }

    @Test
    fun aViewWithoutAScopeGetsADisposableDirectory() {
        val first = store.space("")
        val second = store.space("")
        assertNotEquals(first.data, second.data)
        store.create(first, "")
        assertNull(first.cache)
        File(first.data, "state").writeText("x")
        store.release(first)
        assertFalse(first.data.exists())

        val owned = store.space("h/a")
        store.create(owned, "h/a")
        store.release(owned)
        assertTrue(owned.data.isDirectory)
    }
}
