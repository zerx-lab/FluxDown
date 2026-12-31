package com.fluxdown.core.browser

import com.fluxdown.core.browser.DialogGuard.Opening
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 证书放行、网页登录、弹窗与消息的限制。 */
class PageGuardsTest {
    private val nas = "https://nas.test:5001/files"

    @Test fun anAcceptedCertificateIsExplainedAgainInOtherTabs() {
        val shared = CertificateExceptions()
        val first = TabCertificates(shared)
        assertNull(first.refuseUnconfirmed(nas))
        first.refuse("nas.test", "a1", "untrusted")
        assertFalse(first.accepts("nas.test", "a1"))
        assertTrue(first.proceed())
        assertTrue(first.accepts("nas.test", "a1"))
        assertNull(first.refuseUnconfirmed(nas))
        // 换了证书要重新询问。
        assertFalse(first.accepts("nas.test", "b2"))

        val second = TabCertificates(shared)
        assertTrue(second.isExcepted(nas))
        assertFalse(second.isExcepted("http://nas.test/"))
        assertEquals("untrusted", second.refuseUnconfirmed(nas))
        assertNull(second.refuseUnconfirmed("https://other.test/"))
        assertTrue(second.proceed())
        assertFalse(second.proceed())
        assertNull(second.refuseUnconfirmed(nas))
        assertTrue(second.accepts("nas.test", "a1"))
    }

    @Test fun clearedCertificatesAreNotTrustedByConfirmedTabs() {
        val shared = CertificateExceptions()
        val tab = TabCertificates(shared)
        tab.refuse("nas.test", "a1", "expired")
        tab.proceed()
        val restored = TabCertificates(shared).apply { restore(tab.confirmedHosts) }
        assertNull(restored.refuseUnconfirmed(nas))
        shared.clear()
        assertFalse(restored.accepts("nas.test", "a1"))
        assertFalse(restored.isExcepted(nas))
    }

    @Test fun signInsAreOnlySentToTheSameOrigin() {
        val logins = SiteLogins()
        assertNull(SiteLogins.originOf("nas.test", listOf(null, "https://other.test/")))
        val origin = SiteLogins.originOf("NAS.test", listOf("https://other.test/", nas))!!
        assertEquals("https://nas.test:5001", origin)
        assertEquals("http://[fd00::1]:80", SiteLogins.originOf("[fd00::1]", listOf("http://[fd00::1]:80/a")))
        logins.remember(origin, "Aladdin", "open sesame")
        assertEquals("Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==", logins.authorization("https://nas.test:5001/f.zip"))
        for (url in listOf("http://nas.test:5001/f.zip", "https://nas.test/f.zip", "https://a.nas.test:5001/", "magnet:?xt=1")) {
            assertNull(url, logins.authorization(url))
        }
        logins.forget(origin)
        assertNull(logins.authorization(nas))
    }

    @Test fun repeatedDialogsOfferAWayOut() {
        val guard = DialogGuard()
        // 用户每个都读了一分钟，关掉之后马上又弹。
        assertEquals(Opening.Plain, guard.opening(0))
        guard.closed(60_000)
        assertEquals(Opening.Plain, guard.opening(60_100))
        guard.closed(120_000)
        assertEquals(Opening.WithExit, guard.opening(120_100))
        guard.mute()
        guard.closed(121_000)
        assertEquals(Opening.Suppressed, guard.opening(121_100))
        // 用户自己刷新后可以再弹，但仍然带出口。
        guard.reset()
        assertEquals(Opening.WithExit, guard.opening(121_200))
        guard.closed(122_000)
        assertEquals(Opening.Plain, guard.opening(200_000))
    }

    @Test fun refusedPermissionsLastUntilTheSiteChanges() {
        val guard = DialogGuard()
        guard.arrivedAt("a.test")
        guard.deny("a.test", "camera")
        guard.mute()
        // 网页自己刷新。
        guard.arrivedAt("a.test")
        assertTrue(guard.isDenied("a.test", "camera"))
        assertFalse(guard.isDenied("a.test", "location"))
        assertTrue(guard.isMuted)
        guard.arrivedAt("b.test")
        assertFalse(guard.isDenied("a.test", "camera"))
        assertFalse(guard.isMuted)
    }

    @Test fun aTapStartsNoMoreThanAPageDownloadCould() {
        val touch = UserTouch()
        assertFalse("没有碰过网页", touch.tap(1_000))
        touch.touched(10_000)
        assertTrue(touch.tap(10_100))
        assertFalse("一次触碰只放行一次", touch.tap(10_200))
        assertFalse("用掉的触碰也不能再让下载直接开始", touch.use())
        touch.touched(20_000)
        assertTrue("网页的下载先用掉了这次触碰", touch.use())
        assertFalse(touch.tap(20_100))
        touch.touched(30_000)
        assertFalse("隔得太久", touch.tap(31_000))
        assertTrue("没放行的 tap 不耗掉触碰", touch.use())
    }

    @Test fun repeatedTapsAreRateLimited() {
        val touch = UserTouch()
        val allowed = (0..5).count {
            touch.touched(it * 10L)
            touch.tap(it * 10L)
        }
        assertEquals(2, allowed)
    }

    @Test fun messageFloodsAreDropped() {
        val limit = RateLimit(burst = 3, perSecond = 2)
        assertEquals(3, (1..10).count { limit.allow(1_000) })
        assertFalse(limit.allow(1_400))
        assertTrue(limit.allow(1_500))
        assertEquals(3, (1..10).count { limit.allow(60_000) })
    }

    @Test fun aRedirectedDownloadLinkIsClaimedByTheNextDownloadOnly() {
        val clicked = ClickedDownload()
        fun click(at: Long = 0, name: String = "a.zip") = clicked.clicked("https://a.test/get?id=1", name, at)

        assertNull("没有点过", clicked.take("https://a.test/swdl/x", 0))
        click()
        assertEquals("a.zip", clicked.take("https://a.test/files/a.zip", 100))
        assertNull("只认一次", clicked.take("https://a.test/swdl/x", 200))
        click(name = "")
        assertEquals("没写名字也算下载链接", "", clicked.take("https://a.test/files/1", 100))
        click()
        assertNull("过期", clicked.take("https://a.test/swdl/x", 5_000))
        // 跨源的下载不是这个链接换来的，但也不能让标记留给再下一个。
        click()
        assertNull(clicked.take("https://b.test/file", 100))
        assertNull(clicked.take("https://a.test/swdl/x", 200))
        clicked.clicked("blob:https://a.test/1", "b.txt", 0)
        assertNull("内存里的内容不会重定向", clicked.take("https://a.test/swdl/x", 100))
    }

    @Test fun severalPostedAddressesAreRemembered() {
        val posts = RecentPosts()
        posts.requested("https://a.test/export", "POST")
        posts.requested("https://a.test/report", "post")
        posts.requested("https://a.test/page", "GET")
        assertTrue("https://a.test/export" in posts)
        assertTrue("https://a.test/report" in posts)
        assertFalse("https://a.test/page" in posts)
        posts.requested("https://a.test/export", "GET")
        assertFalse("https://a.test/export" in posts)
        repeat(100) { posts.requested("https://a.test/$it", "POST") }
        assertFalse("https://a.test/report" in posts)
        assertTrue("https://a.test/99" in posts)
    }
}
