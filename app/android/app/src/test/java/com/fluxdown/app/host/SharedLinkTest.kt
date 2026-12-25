package com.fluxdown.app.host

import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostEvent
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.host.HostSignal
import com.fluxdown.core.host.HostSnapshot
import com.fluxdown.core.host.RuntimeStats
import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.host.TaskStatus
import com.fluxdown.core.host.WireStream
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostOccurrence
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.setMain
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test
import java.util.Collections
import java.util.concurrent.Executors

/** 底层会话的共享与更换：同一主机只连一次，结束的不再交出，作废的连接不会留下。 */
@OptIn(ExperimentalCoroutinesApi::class)
class SharedLinkTest {
    private val main = Executors.newSingleThreadExecutor().asCoroutineDispatcher()
    private val scope = CoroutineScope(SupervisorJob() + main)
    private val sessions = Collections.synchronizedList(ArrayList<FakeSession>())
    private val occurrences = Channel<HostOccurrence>(Channel.UNLIMITED)

    /** 每次连接时执行；默认立即成功。 */
    private var beforeConnect: suspend (attempt: Int) -> Unit = {}
    private var attempts = 0
    private val link = SharedLink(
        hostId = "nas",
        scope = scope,
        connect = {
            val attempt = attempts++
            beforeConnect(attempt)
            FakeSession().also { sessions += it }
        },
        announce = { _, occurrence -> occurrences.send(occurrence) },
    ).apply { users = 1 }

    private class FakeSession : HostSession {
        val signals = Channel<HostSignal>(Channel.UNLIMITED)

        @Volatile
        var closed = false

        override suspend fun nextSignal(): HostSignal? = signals.receiveCatching().getOrNull()
        override suspend fun invoke(method: String, paramsJson: String?): String = "null"
        override fun attachWire(): WireStream = throw UnsupportedOperationException()
        override fun retryNow() = Unit
        override fun close() {
            closed = true
            signals.close()
        }
    }

    @Before
    fun setUp() = Dispatchers.setMain(main)

    @After
    fun tearDown() {
        scope.cancel()
        Dispatchers.resetMain()
        main.close()
    }

    private fun onMain(block: suspend CoroutineScope.() -> Unit) = runBlocking {
        withTimeout(10_000) { withContext(main, block) }
    }

    private fun snapshot(vararg tasks: TaskInfo) = HostSignal.Snapshot(
        HostSnapshot(
            tasksLoading = false, tasks = tasks.toList(), fragments = emptyMap(), stats = RuntimeStats(),
            selections = emptyList(), config = emptyMap(), queueIds = emptyList(),
            cloudDevices = emptyList(), linkDevices = emptyList(), preferences = null, cloudConnection = null,
        ),
    )

    private fun task(id: String, status: TaskStatus) =
        TaskInfo(taskId = id, fileName = "$id.bin", saveDir = "/dl", status = status)

    private suspend fun awaitConnection(wanted: (Connection) -> Boolean) = link.state.first { wanted(it.connection) }

    @Test
    fun simultaneousUsersShareOneConnection() = onMain {
        val gate = CompletableDeferred<Unit>()
        beforeConnect = { gate.await() }
        val first = async { link.session() }
        val second = async { link.share() }
        gate.complete(Unit)
        assertSame(first.await(), second.await().session)
        assertEquals(1, sessions.size)
    }

    @Test
    fun endedSessionStaysWithItsHolderButIsNotHandedOutAgain() = onMain {
        val held = link.share()
        sessions[0].signals.close()
        awaitConnection { it is Connection.Failed }
        val reopened = link.session()
        assertNotSame(held.session, reopened)
        // 旧会话上可能还有没确认的导入结果，由持有它的界面决定何时关闭。
        assertFalse(sessions[0].closed)
        held.release()
        assertTrue(sessions[0].closed)
        assertFalse(sessions[1].closed)
    }

    @Test
    fun connectionThatOutlivesADisconnectIsClosed() = onMain {
        val gate = CompletableDeferred<Unit>()
        beforeConnect = { attempt -> if (attempt == 0) gate.await() }
        val waiting = async { link.session() }
        // 等第一次连接真正开始。
        while (attempts == 0) withContext(Dispatchers.Default) { Thread.sleep(1) }
        link.disconnect()
        val replacement = link.session()
        gate.complete(Unit)
        // 等待旧连接的使用者拿到新的，不会得到按旧地址打开的会话。
        assertSame(replacement, waiting.await())
        assertEquals(2, sessions.size)
        assertEquals(1, sessions.count { it.closed })
        assertFalse((replacement as FakeSession).closed)
    }

    @Test
    fun failureIsReportedToEveryWaiterAndCanBeRetried() = onMain {
        beforeConnect = { attempt -> if (attempt == 0) throw HostException(HostErrorCode.Unauthorized) }
        try {
            link.session()
            fail("the first attempt must fail")
        } catch (e: HostException) {
            assertEquals(HostErrorCode.Unauthorized, e.code)
        }
        val shown = awaitConnection { it is Connection.Failed }.connection as Connection.Failed
        assertEquals(HostErrorCode.Unauthorized, shown.error.code)
        val reopened = link.session()
        assertSame(sessions.single(), reopened)
    }

    @Test
    fun abandonedLinkRefusesToConnect() = onMain {
        link.users = 0
        try {
            link.session()
            fail("nobody would close this connection")
        } catch (e: HostException) {
            assertEquals(HostErrorCode.Unavailable, e.code)
        }
        assertEquals(0, attempts)
    }

    @Test
    fun replacedHostDoesNotAnnounceItsOldDownloads() = onMain {
        link.session()
        sessions[0].signals.send(snapshot(task("a", TaskStatus.Downloading)))
        awaitConnection { it == Connection.Live }
        link.disconnect()
        link.session()
        // 换了地址后是另一台机器：以前就完成的任务不算新完成，之后完成的照常通知。
        sessions[1].signals.send(snapshot(task("a", TaskStatus.Completed), task("b", TaskStatus.Downloading)))
        sessions[1].signals.send(HostSignal.Event(HostEvent.TaskChanged(task("b", TaskStatus.Completed))))
        var finished: HostOccurrence.Finished? = null
        while (finished == null) finished = occurrences.receive() as? HostOccurrence.Finished
        assertEquals("b", finished.event.task.taskId)
    }
}
