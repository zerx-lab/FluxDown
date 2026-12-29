package com.fluxdown.core.files

import com.fluxdown.core.files.TorrentSubmissions.Outcome
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class TorrentSubmissionsTest {
    @Test
    fun concurrentAndRepeatedSubmitsCreateOneTask() = runTest {
        val submissions = TorrentSubmissions(backgroundScope)
        val gate = CompletableDeferred<Unit>()
        var calls = 0
        val create: suspend () -> String = { calls++; gate.await(); "task-1" }
        val first = async { submissions.submit("a", create) }
        val second = async { submissions.submit("a", create) }
        runCurrent()
        gate.complete(Unit)
        assertEquals(Outcome.Created("task-1"), first.await())
        assertEquals(Outcome.Created("task-1"), second.await())
        assertEquals(Outcome.Created("task-1"), submissions.submit("a", create))
        assertEquals(1, calls)
    }

    @Test
    fun cancelledCallerDoesNotAllowASecondCreate() = runTest {
        val submissions = TorrentSubmissions(backgroundScope)
        val gate = CompletableDeferred<Unit>()
        var calls = 0
        val create: suspend () -> String = { calls++; gate.await(); "task-1" }
        val caller = async { submissions.submit("a", create) }
        runCurrent()
        caller.cancel()
        gate.complete(Unit)
        assertEquals(Outcome.Created("task-1"), submissions.submit("a", create))
        assertEquals(1, calls)
    }

    @Test
    fun rejectedCreateCanBeRetried() = runTest {
        val submissions = TorrentSubmissions(backgroundScope)
        assertTrue(submissions.submit("a") { throw HostException(HostErrorCode.InvalidArgument) } is Outcome.Failed)
        assertEquals(Outcome.Created("task-2"), submissions.submit("a") { "task-2" })
    }

    @Test
    fun lostReplyIsNeverSentAgain() = runTest {
        val submissions = TorrentSubmissions(backgroundScope)
        var calls = 0
        val create: suspend () -> String = {
            calls++
            throw HostException(HostErrorCode.Unavailable, reason = "rpcReplyLost")
        }
        assertTrue(submissions.submit("a", create) is Outcome.Unconfirmed)
        assertTrue(submissions.submit("a", create) is Outcome.Unconfirmed)
        assertEquals(1, calls)
    }
}
