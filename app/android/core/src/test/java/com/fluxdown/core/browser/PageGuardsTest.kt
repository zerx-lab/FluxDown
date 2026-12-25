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

    @Test fun messageFloodsAreDropped() {
        val limit = RateLimit(burst = 3, perSecond = 2)
        assertEquals(3, (1..10).count { limit.allow(1_000) })
        assertFalse(limit.allow(1_400))
        assertTrue(limit.allow(1_500))
        assertEquals(3, (1..10).count { limit.allow(60_000) })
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
