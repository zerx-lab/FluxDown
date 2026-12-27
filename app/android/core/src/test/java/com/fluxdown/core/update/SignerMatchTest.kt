package com.fluxdown.core.update

import org.junit.Assert.assertEquals
import org.junit.Test

class SignerMatchTest {
    private fun signers(vararg current: String, legacy: Set<String> = emptySet(), history: Set<String> = emptySet()) =
        PackageSigners(current.toSet(), legacy, history)

    @Test
    fun sameOrRotatedCertificateIsAccepted() {
        assertEquals(SignerMatch.Same, SignerMatch.of(signers("a"), signers("a")))
        assertEquals(SignerMatch.Same, SignerMatch.of(signers("a", "b"), signers("b", "a")))
        assertEquals(SignerMatch.Same, SignerMatch.of(signers("a"), signers("b", history = setOf("a", "b"))))
    }

    @Test
    fun otherCertificatesAreRejected() {
        assertEquals(SignerMatch.Different, SignerMatch.of(signers("a"), signers("b")))
        assertEquals(SignerMatch.Different, SignerMatch.of(signers("a"), signers("a", "b")))
        assertEquals(SignerMatch.Different, SignerMatch.of(signers("a"), signers("c", history = setOf("b", "c"))))
        // 不能装回轮换之前的证书签的包。
        assertEquals(SignerMatch.Different, SignerMatch.of(signers("b", history = setOf("a", "b")), signers("a")))
    }

    @Test
    fun legacyFieldIsUsedOnlyWhenSigningInfoIsEmpty() {
        assertEquals(SignerMatch.Same, SignerMatch.of(signers("a"), signers(legacy = setOf("a"))))
        assertEquals(SignerMatch.Different, SignerMatch.of(signers("a"), signers(legacy = setOf("b"))))
        assertEquals(SignerMatch.Different, SignerMatch.of(signers("a"), signers("b", legacy = setOf("a"))))
    }

    @Test
    fun missingCertificatesNeverMatch() {
        assertEquals(SignerMatch.Unreadable, SignerMatch.of(signers("a"), signers()))
        assertEquals(SignerMatch.Unreadable, SignerMatch.of(signers(), signers("a")))
        assertEquals(SignerMatch.Unreadable, SignerMatch.of(signers(), signers()))
    }
}
