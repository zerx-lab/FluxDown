package com.fluxdown.app.feature.settings.account

import java.io.ByteArrayInputStream
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertNull
import org.junit.Test

class AccountAvatarFlowsTest {
    @Test
    fun readAtMostReturnsBytesUpToAndIncludingLimit() {
        val data = ByteArray(200_000) { (it % 251).toByte() }
        assertArrayEquals(data, readAtMost(ByteArrayInputStream(data), data.size))
    }

    @Test
    fun readAtMostRejectsStreamLongerThanLimitEvenWhenSizeWasUnknown() {
        val data = ByteArray(100_001)
        assertNull(readAtMost(ByteArrayInputStream(data), 100_000))
    }

    @Test
    fun readAtMostTreatsEmptyStreamAsNoImage() {
        assertNull(readAtMost(ByteArrayInputStream(ByteArray(0)), 1024))
    }
}
