package com.fluxdown.core.browser

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test

/** 全局代理到 WebView 代理的换算，以及工具栏与地址栏状态。 */
class BrowserProxyTest {
    private fun manual(vararg extra: Pair<String, String>) = BrowserProxy.of(
        mapOf("proxy_mode" to "manual", "proxy_type" to "socks5", "proxy_host" to "10.0.0.2", "proxy_port" to "1080") + extra,
    )

    @Test fun modesFollowTheEngine() {
        assertEquals(BrowserProxy.System, BrowserProxy.of(emptyMap()))
        assertEquals(BrowserProxy.System, manual("proxy_mode" to "none"))
        assertEquals(BrowserProxy.System, manual("proxy_mode" to "system"))
        assertEquals(BrowserProxy.Override(listOf("socks5://10.0.0.2:1080")), manual())
        assertEquals(BrowserProxy.Override(listOf("socks5://10.0.0.2:1080", "direct://")), manual("proxy_mode" to "auto"))
        assertEquals(BrowserProxy.System, manual("proxy_host" to ""))
        assertEquals(BrowserProxy.System, manual("proxy_port" to "0"))
        assertEquals(BrowserProxy.Override(listOf("http://[::1]:1080")), manual("proxy_type" to "http", "proxy_host" to "::1"))
    }

    @Test fun protocolOverrideWins() {
        assertEquals(BrowserProxy.Override(emptyList()), manual("proxy_protocol_http" to "direct://"))
        assertEquals(
            BrowserProxy.Override(listOf("socks5://p.test:1081")),
            BrowserProxy.of(mapOf("proxy_protocol_http" to "socks5h://p.test:1081")),
        )
        assertEquals(BrowserProxy.Unsupported, manual("proxy_protocol_http" to "not a url"))
    }

    @Test fun credentialsAreKeptForTheChallengeAndNeverPrinted() {
        val login = arrayOf("proxy_username" to "me", "proxy_password" to "secret")
        val proxy = manual("proxy_type" to "http", *login) as BrowserProxy.Override
        assertEquals(listOf("http://10.0.0.2:1080"), proxy.rules)
        assertEquals("secret", proxy.endpoint?.password)
        assertFalse("secret" in proxy.toString())
        assertEquals(BrowserProxy.Unsupported, manual(*login))
    }

    @Test fun bypassListKeepsTheEngineMeaning() {
        assertEquals(
            listOf("corp.com", "*.corp.com", "192.168.*", "169.254.0.0/16", "10.1.2.3", "[fe80::1]"),
            BrowserProxy.bypassRules("*.corp.com; corp.com, 192.168.*,169.254/16,10.1.2.3,fe80::1,bad host,1.2.3.4/99"),
        )
    }

    @Test fun toolbarHearsOnlyDirectionChanges() {
        val scroll = ScrollDirection(threshold = 20)
        fun moved(y: Int, atEnd: Boolean = false) = scroll.moved(y, atEnd, byUser = true)
        assertNull(moved(10))
        assertEquals("down", moved(25))
        assertNull(moved(300))
        assertNull(moved(310))
        assertNull(moved(295))
        assertEquals("up", moved(289))
        assertEquals("end", moved(900, atEnd = true))
        assertEquals("up", moved(0))
        // 不能滚动的短网页同时在顶部和底部，工具栏保持显示。
        assertNull(moved(0, atEnd = true))
    }

    @Test fun toolbarStaysWhenThePageScrollsItself() {
        val scroll = ScrollDirection(threshold = 20)
        assertNull(scroll.moved(400, atEnd = false, byUser = false))
        // 用户从网页停下的位置开始算，不把网页自己滚的那段算进去。
        assertNull(scroll.moved(410, atEnd = false, byUser = true))
        assertEquals("down", scroll.moved(420, atEnd = false, byUser = true))
        // 网页自己回到顶部，或滚到底，工具栏要出现。
        assertEquals("up", scroll.moved(0, atEnd = false, byUser = false))
        assertEquals("end", scroll.moved(900, atEnd = true, byUser = false))
    }

    @Test fun securityAndDesktopAgent() {
        assertEquals(PageSecurity.Secure, PageSecurity.of("https://a.test/", certificateAccepted = false))
        assertEquals(PageSecurity.Invalid, PageSecurity.of("https://a.test/", certificateAccepted = true))
        assertEquals(PageSecurity.Insecure, PageSecurity.of("http://a.test/", certificateAccepted = false))
        assertEquals(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36",
            UserAgents.desktop(
                "Mozilla/5.0 (Linux; Android 16; Pixel 9 Build/X; wv) AppleWebKit/537.36 (KHTML, like Gecko) " +
                    "Version/4.0 Chrome/140.0.0.0 Mobile Safari/537.36",
            ),
        )
    }
}
