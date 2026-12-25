package com.fluxdown.core.store

import org.junit.Assert.assertEquals
import org.junit.Test

class HostRosterTest {
    private val fingerprint = "a".repeat(64)
    private val nas = RemoteHostRecord(SavedHost("nas", "NAS", "http://10.0.0.2:17800"), "k1")
    private val desk = RemoteHostRecord(SavedHost("desk", "书房电脑", "http://10.0.0.3:17800", fingerprint), "k2")
    private val records = listOf(nas, desk)

    private fun entry(name: String, endpoint: String, linkFingerprint: String?) =
        HostRoster.entry(records, name, endpoint, linkFingerprint) { "new" }

    @Test
    fun pairingAgainMovesTheSameHostInsteadOfAddingOne() {
        val again = entry("DESKTOP-1", "http://10.0.0.9:17800", fingerprint)
        assertEquals(SavedHost("desk", "书房电脑", "http://10.0.0.9:17800", fingerprint), again)
        val updated = HostRoster.put(records, RemoteHostRecord(again, "k3"))
        assertEquals(listOf(nas, RemoteHostRecord(again, "k3")), updated)
    }

    @Test
    fun hostWithoutANameIsShownByItsAddress() {
        assertEquals("nas.local", entry("  ", "http://nas.local:17800", null).name)
        assertEquals("10.0.0.7", entry("", "10.0.0.7:17800", null).name)
        assertEquals("fe80::1", entry("", "http://[fe80::1]:17800", null).name)
        assertEquals(listOf("nas", "desk", "new"), HostRoster.put(records, RemoteHostRecord(entry("", "http://x:1", null), "k")).map { it.host.id })
    }

    @Test
    fun updateKeepsWhatIsNotGiven() {
        assertEquals(desk.host, HostRoster.update(desk.host, name = "  ", endpoint = null))
        assertEquals("客厅", HostRoster.update(desk.host, name = " 客厅 ", endpoint = null).name)
        assertEquals("http://b:1", HostRoster.update(desk.host, name = null, endpoint = "http://b:1").endpoint)
    }
}
