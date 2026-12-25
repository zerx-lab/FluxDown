package com.fluxdown.core.files

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SharedFileNameTest {
    private fun png(name: String) = SharedFileName.of(name, "png", "qr")

    @Test
    fun ordinaryNamesAreKept() {
        assertEquals("FluxDown 配对码.png", png("FluxDown 配对码"))
        assertEquals("v1.2.png", png("v1.2"))
    }

    @Test
    fun nameCannotLeaveItsDirectory() {
        assertEquals("etc_passwd.png", png("../etc/passwd"))
        assertEquals("a_.._b.png", png("a/../b"))
        assertEquals("qr.png", png(".."))
        assertEquals("a_b.png", png("a\\b"))
    }

    @Test
    fun illegalCharactersAreReplaced() {
        assertEquals("pay_12_24.png", png("pay:12/24"))
        assertEquals("a_b.png", png("a\u0000\n<>b"))
        assertEquals("a_gnp.png", png("a\u202Egnp"))
    }

    @Test
    fun emptyNameFallsBack() {
        for (name in listOf("", "   ", "///", "\u0000", " . ")) assertEquals("qr.png", png(name))
    }

    @Test
    fun longNamesFitTheFileSystemWithoutSplittingCharacters() {
        val name = png("a" + "\uD83D\uDE00".repeat(200))
        assertTrue(name.toByteArray().size <= 255)
        assertEquals("a" + "\uD83D\uDE00".repeat(49) + ".png", name)
    }
}
