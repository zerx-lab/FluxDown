package com.fluxdown.core.browser

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** 插件脚本的注入范围与调用核对：只能收紧，不能放宽。 */
class MatchPatternTest {
    private fun rules(vararg patterns: String) = MatchPattern.originRules(patterns.asList())

    @Test fun originRulesCoverExactlyTheNamedSites() {
        assertEquals(
            setOf("http://a.test", "http://*.a.test", "https://a.test", "https://*.a.test"),
            rules("*://*.A.test./*"),
        )
        assertEquals(setOf("https://a.test:8443"), rules("https://a.test:8443/x*"))
        assertEquals(setOf("http://a.test"), rules("http://a.test:*/*"))
        assertEquals(setOf("http://127.0.0.1", "https://[::1]:1"), rules("http://127.0.0.1/*", "https://[::1]:1/*"))
    }

    @Test fun onlyAllSitesPatternsOpenEverything() {
        assertEquals(setOf("*"), rules("<all_urls>"))
        assertEquals(setOf("*"), rules("https://a.test/*", "*://*/*"))
    }

    @Test fun whatTheWebViewCannotExpressIsDropped() {
        for (pattern in listOf(
            "file:///*", "ftp://a.test/*", "https://a b/*", "https://a*.test/*", "https://a.test:0/*",
            "https://a.test:70000/*", "https://1.2.3/*", "https:///x", "a.test", "data://a/*",
        )) assertEquals(pattern, emptySet<String>(), rules(pattern))
        assertEquals(setOf("https://a.test"), rules("https://a b/*", "https://a.test/*"))
    }

    @Test fun matchingFollowsHostPortAndPath() {
        fun matches(pattern: String, url: String) = MatchPattern.parse(pattern)!!.matches(url)
        assertTrue(matches("*://*.a.test/watch*", "https://www.a.test:8080/watch?v=1#t"))
        assertTrue(matches("*://a.test/*", "http://a.test"))
        assertTrue(matches("https://a.test:443/*", "https://a.test./x"))
        assertFalse(matches("*://*.a.test/*", "https://evila.test/"))
        assertFalse(matches("*://a.test/*", "https://a.test.evil/"))
        assertFalse(matches("*://a.test/watch*", "https://a.test/other?watch"))
        assertFalse(matches("http://a.test/*", "https://a.test/"))
        assertFalse(matches("*://a.test:81/*", "http://a.test/"))
        // 反复回溯的写法不能卡住。
        assertFalse(matches("*://a.test/" + "*a".repeat(40) + "*b", "https://a.test/" + "a".repeat(5_000)))
    }

    private fun script(matches: List<String>, exclude: List<String> = emptyList(), allFrames: Boolean = false) =
        PageScript("a@b", "s", "1", matches, exclude, "document_end", true, allFrames, "")

    @Test fun aCallIsCheckedAgainstWhatTheShellKnows() {
        val script = script(listOf("*://a.test/v/*"), listOf("*://a.test/v/private/*"))
        fun runs(url: String) = script.runsOn(url, originOnly = false, mainFrame = true)
        assertTrue(runs("https://a.test/v/1"))
        assertFalse(runs("https://a.test/home"))
        assertFalse(runs("https://a.test/v/private/1"))
        assertFalse(runs("https://b.test/v/1"))
        assertFalse("只在顶层", script.runsOn("https://a.test/", originOnly = true, mainFrame = false))
    }

    @Test fun aChildFrameIsCheckedBySiteOnly() {
        val frames = script(listOf("*://a.test/v/*"), listOf("*://a.test/v/private/*", "http://a.test/*"), allFrames = true)
        assertTrue(frames.runsOn("https://a.test/", originOnly = true, mainFrame = false))
        // 整个网站都排除的才按来源排除。
        assertFalse(frames.runsOn("http://a.test/", originOnly = true, mainFrame = false))
        assertFalse(frames.runsOn("https://b.test/", originOnly = true, mainFrame = false))
    }
}
