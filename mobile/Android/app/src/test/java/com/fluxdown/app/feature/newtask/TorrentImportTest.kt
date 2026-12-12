package com.fluxdown.app.feature.newtask

import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Test

class TorrentImportTest {
    @Test fun lostReplyIsUnconfirmedAndDoesNotResubmitEvenWhenRetryable() = runBlocking {
        var attempts = 0
        val confirmed = TorrentImport.createOnce {
            attempts++
            if (attempts == 1) {
                throw HostException(HostErrorCode.Unavailable, reason = "rpcReplyLost", retryable = true)
            }
        }

        assertFalse(confirmed)
        assertEquals(1, attempts)
    }

    @Test(timeout = 5_000)
    fun saturatedRequestLaneDoesNotWaitForANewSnapshot() = runBlocking {
        val rejection = HostException(
            HostErrorCode.Unavailable,
            reason = "rpcRequestNotSubmitted",
            retryable = true,
        )
        val result = runCatching {
            TorrentImport.createAfterSnapshot(
                beforeCreate = { afterSnapshot ->
                    check(afterSnapshot == null) { "A full lane does not reconnect" }
                    1L
                },
                create = { throw rejection },
            )
        }
        assertSame(rejection, result.exceptionOrNull())
    }

    @Test fun unavailableWithoutLostReplyStillFails() = runBlocking {
        val rejection = HostException(HostErrorCode.Unavailable, retryable = true)
        val result = runCatching { TorrentImport.createOnce { throw rejection } }
        assertSame(rejection, result.exceptionOrNull())
    }
}
