package com.fluxdown.core.diag

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class LogRedactorTest {
    @Test fun removesCredentials() {
        val lines = listOf(
            "GET https://user:leak@h.example/leak?token=leak failed",
            "open magnet:?xt=urn:btih:leak&dn=leak",
            "add ed2k://|file|leak name.iso|12|0123456789abcdef0123456789abcdef|/",
            "Cookie: sid=leak; other=leak",
            "Set-Cookie: sid=leak",
            "Authorization: Basic leak",
            "sent Bearer leak",
            "accessKey=leak host=1",
            """{"access_key":"leak leak","n":1}""",
            "proxy_password = leak",
        )
        for (line in lines) {
            val cleaned = LogRedactor.redact(line)
            assertFalse(cleaned, cleaned.contains("leak"))
        }
    }

    @Test fun keepsDiagnosticFacts() {
        val line = "2026-12-24 10:00:00.000 +0800 update: v2.0.0 rejected before install: Verify"
        assertEquals(line, LogRedactor.redact(line))
        assertEquals("accessKey=[REDACTED] host=1", LogRedactor.redact("accessKey=abc host=1"))
    }
}
