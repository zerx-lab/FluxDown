package com.fluxdown.core.store

import com.fluxdown.core.host.HostEvent
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.host.HostSignal
import com.fluxdown.core.host.HostSnapshot
import com.fluxdown.core.model.HostInfo
import com.fluxdown.core.model.RuntimeStats
import com.fluxdown.core.model.Segment
import com.fluxdown.core.model.Queue
import com.fluxdown.core.model.QueueOrderEntry
import com.fluxdown.core.model.SelectionKind
import com.fluxdown.core.model.SelectionOutcome
import com.fluxdown.core.model.SelectionRequest
import com.fluxdown.core.model.Task
import com.fluxdown.core.model.TaskRuntime
import com.fluxdown.core.model.TaskStatus
import com.fluxdown.core.protocol.DiagnosticQueueWatch
import com.fluxdown.core.protocol.DownloadReport
import com.fluxdown.core.protocol.jsonObject
import com.fluxdown.core.protocol.HostSection
import com.fluxdown.core.protocol.downloadContext
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.lang.reflect.Proxy

@OptIn(ExperimentalCoroutinesApi::class)
class HostStoreTest {
    private fun task(id: String, status: TaskStatus, done: Long = 50, total: Long = 100) =
        Task(taskId = id, url = "https://x/$id", originUrl = "", fileName = "$id.bin", saveDir = "/d", status = status, downloadedBytes = done, totalBytes = total)

    private fun seg(i: Int, active: Boolean?) = Segment(i, i * 10L, i * 10L + 9, 5, active)

    private fun runtime(id: String, seq: Long, segs: List<Segment>) = TaskRuntime(id, seq, 2, null, 100, segs)

    private fun snapshot(vararg tasks: Task, runtime: Map<String, TaskRuntime> = emptyMap()) = HostSignal.Snapshot(
        HostSnapshot(
            info = HostInfo("t", "1", 7, emptySet()), daemonConnected = true, tasks = tasks.toList(), runtime = runtime,
            queues = emptyList(), queueOrder = emptyList(), groups = emptyList(), stats = RuntimeStats(), priorityTaskId = null,
            pendingSelections = emptyList(), config = emptyMap(), configRevision = 1, rssSources = emptyList(),
            cloudDevices = emptyList(), linkDevices = emptyList(),
        ),
    )

    private fun progress(id: String, status: TaskStatus, speed: Long, error: String = "") = HostSignal.Event(
        HostEvent.TaskProgress(id, status.wire, 60, 100, speed, 0, "", error, 0, 0),
    )

    private fun TestScope.store(): HostStore = HostStore(this, clock = { 1_000_000 })

    @Test
    fun identicalSnapshotWakesReconnectWaitersWithoutAStaleTransition() = runTest {
        val s = store()
        val current = snapshot()
        s.apply(current)
        val generation = s.state.value.snapshotGeneration
        val refreshed = async(start = CoroutineStart.UNDISPATCHED) {
            s.state.first { !it.isReadOnly && it.snapshotGeneration != generation }
        }
        assertFalse(refreshed.isCompleted)
        s.apply(current)
        assertEquals(Connection.Live, withTimeout(1_000) { refreshed.await() }.connection)
    }

    @Test
    fun daemonReconnectRetiresBothScopesWithoutWakingSnapshotWaiters() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading)))
        val before = s.state.value
        s.apply(HostSignal.Event(HostEvent.DaemonConnectionChanged(false)))
        val disconnected = s.state.value
        s.apply(HostSignal.Event(HostEvent.DaemonConnectionChanged(true)))
        val after = s.state.value
        assertEquals(Connection.Live, disconnected.connection)
        assertEquals(before.snapshotGeneration, after.snapshotGeneration)
        for (id in listOf(null, "a")) {
            assertFalse(before.downloadContext(id) == disconnected.downloadContext(id))
            assertFalse(disconnected.downloadContext(id) == after.downloadContext(id))
            assertFalse(before.downloadContext(id) == after.downloadContext(id))
        }
    }

    @Test
    fun remoteThrottleRoundTripRetiresDiagnosticContextsBeforeSamplePublication() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading)))
        fun stats(epoch: Long) = HostSignal.Event(
            HostEvent.RuntimeStatsChanged(RuntimeStats(totalDownloadBps = 512, downloadPolicyEpoch = epoch)),
        )
        val before = s.state.value
        s.apply(stats(0))
        assertEquals(before.downloadContext("a"), s.state.value.downloadContext("a"))
        s.apply(stats(1))
        val limited = s.state.value
        assertFalse(before.downloadContext(null) == limited.downloadContext(null))
        s.apply(stats(2))
        assertFalse(before.downloadContext("a") == s.state.value.downloadContext("a"))
        assertFalse(limited.downloadContext("a") == s.state.value.downloadContext("a"))
    }

    @Test
    fun onlyChangedEffectiveGameLimitRetiresDiagnosticsEvenAcrossFastReverts() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading)))
        val before = s.state.value
        fun limit(value: String) = HostSignal.Event(HostEvent.SectionChanged(HostSection.agentGameMode, value))
        s.apply(limit("0"))
        assertEquals(before.downloadContext("a"), s.state.value.downloadContext("a"))
        s.apply(limit("18446744073709551615"))
        val limited = s.state.value
        assertFalse(before.downloadContext(null) == limited.downloadContext(null))
        s.apply(limit("18446744073709551615"))
        assertEquals(limited.downloadContext("a"), s.state.value.downloadContext("a"))
        s.apply(limit("0"))
        assertFalse(before.downloadContext("a") == s.state.value.downloadContext("a"))
    }

    @Test
    fun queueChangesRetireOnlyRelevantReviewsEvenWhenRevertedBeforePublication() = runTest {
        val s = store()
        val original = task("a", TaskStatus.Pending).copy(queueId = "first")
        s.apply(snapshot(original))
        val first = Queue("first", "one")
        val other = Queue("other", "two", speedLimitKbps = 1)
        fun queues(vararg rows: Queue) = s.apply(HostSignal.Event(HostEvent.QueuesChanged(rows.toList())))
        queues(first, other)
        val environment = DiagnosticQueueWatch(null)
        val target = DiagnosticQueueWatch("a")
        val stopEnvironment = s.watchDiagnosticQueues(environment)
        val stopTarget = s.watchDiagnosticQueues(target)
        queues(other.copy(speedLimitKbps = 2, maxConcurrent = 3), first.copy(name = "renamed", uploadLimitKbps = 2))
        assertEquals(0L, environment.revision.value)
        assertEquals(0L, target.revision.value)
        queues(first, other.copy(isRunning = false, scheduleEnabled = true))
        queues(first, other)
        assertEquals(2L, environment.revision.value)
        assertEquals(0L, target.revision.value)
        for (changed in listOf(
            first.copy(isRunning = false), first.copy(maxConcurrent = 3),
            first.copy(scheduleEnabled = true), first.copy(speedLimitKbps = 1),
        )) {
            val before = target.revision.value
            queues(changed, other)
            queues(first, other)
            assertEquals(before + 2, target.revision.value)
        }
        val before = target.revision.value
        queues(other)
        queues(first, other)
        assertEquals(before + 2, target.revision.value)
        val counts = environment.revision.value
        s.apply(HostSignal.Event(HostEvent.TaskChanged(original.copy(queueId = "other"))))
        s.apply(HostSignal.Event(HostEvent.TaskChanged(original)))
        assertEquals(before + 4, target.revision.value)
        assertEquals(counts, environment.revision.value)
        stopTarget()
        stopEnvironment()
        queues(first.copy(isRunning = false))
        assertEquals(before + 4, target.revision.value)
        assertEquals(counts, environment.revision.value)
    }

    @Test
    fun movedDownloadWatchesDestinationSchedulingButOriginalRawLimit() = runTest {
        val s = store()
        val original = task("a", TaskStatus.Downloading).copy(queueId = "old")
        val sample = runtime("a", 5, emptyList()).copy(diagnosticLimiterQueueId = "old")
        s.apply(snapshot(original, runtime = mapOf("a" to sample)))
        val old = Queue("old", "old")
        val destination = Queue("new", "new")
        fun queues(vararg rows: Queue) = s.apply(HostSignal.Event(HostEvent.QueuesChanged(rows.toList())))
        queues(old, destination)
        val target = DiagnosticQueueWatch("a")
        s.watchDiagnosticQueues(target)
        s.apply(HostSignal.Event(HostEvent.TaskChanged(original.copy(queueId = "new"))))
        assertEquals(1L, target.revision.value)
        val changed = destination.copy(speedLimitKbps = 10)
        queues(old.copy(isRunning = false, maxConcurrent = 4, scheduleEnabled = true), changed)
        assertEquals(1L, target.revision.value)
        queues(old.copy(speedLimitKbps = 10), changed)
        queues(old, changed)
        queues(changed) // A missing limiter differs from an explicit zero.
        queues(old, changed)
        assertEquals(5L, target.revision.value)
        queues(old, changed.copy(maxConcurrent = 3))
        assertEquals(6L, target.revision.value)
    }

    @Test
    fun acceptedBindingsInvalidateBeforePublicationAndGlobalOnlyIgnoresQueueSpeed() = runTest {
        val s = store()
        val task = task("a", TaskStatus.Downloading).copy(queueId = "new")
        val sample = runtime("a", 5, emptyList()).copy(diagnosticLimiterQueueId = "old")
        s.apply(snapshot(task, runtime = mapOf("a" to sample)))
        val owner = Queue("new", "new")
        fun queues(row: Queue) = s.apply(HostSignal.Event(HostEvent.QueuesChanged(listOf(row))))
        fun bind(seq: Long, id: String?) = s.apply(HostSignal.Event(HostEvent.TaskRuntimeChanged(
            sample.copy(sampleSequence = seq, diagnosticLimiterQueueId = id),
        )))
        queues(owner)
        val target = DiagnosticQueueWatch("a")
        s.watchDiagnosticQueues(target)
        bind(4, null)
        bind(6, "old")
        bind(6, "")
        assertEquals(0L, target.revision.value)
        bind(7, null)
        bind(8, "new")
        assertEquals(1L, target.revision.value)
        bind(9, "")
        bind(10, null)
        assertEquals(3L, target.revision.value)
        bind(11, "")
        queues(owner.copy(speedLimitKbps = 100))
        assertEquals(4L, target.revision.value)
        queues(owner.copy(isRunning = false))
        assertEquals(5L, target.revision.value)
    }

    @Test
    fun inactiveSnapshotsAndLateSamplesNeverRebindRestartedDownload() = runTest {
        val s = store()
        val active = task("a", TaskStatus.Downloading).copy(queueId = "new")
        val bound = runtime("a", 1, emptyList()).copy(diagnosticLimiterQueueId = "old")
        val owner = Queue("new", "new")
        val old = Queue("old", "old")
        fun queues(a: Queue, b: Queue) = s.apply(HostSignal.Event(HostEvent.QueuesChanged(listOf(a, b))))
        s.apply(snapshot(active, runtime = mapOf("a" to bound)))
        queues(old, owner)
        val target = DiagnosticQueueWatch("a")
        s.watchDiagnosticQueues(target)
        s.apply(progress("a", TaskStatus.Paused, 0))
        s.apply(HostSignal.Event(HostEvent.TaskRuntimeChanged(bound.copy(sampleSequence = 2))))
        s.apply(progress("a", TaskStatus.Downloading, 1))
        assertEquals(2L, target.revision.value)
        queues(old.copy(speedLimitKbps = 10), owner)
        assertEquals(2L, target.revision.value)
        queues(old, owner.copy(speedLimitKbps = 10))
        assertEquals(3L, target.revision.value)

        s.apply(snapshot(active.copy(status = TaskStatus.Failed), runtime = mapOf("a" to bound)))
        s.apply(HostSignal.Event(HostEvent.TaskChanged(active)))
        assertNull(s.state.value.runtime.getValue("a").diagnosticLimiterQueueId)
        s.apply(snapshot(active.copy(status = TaskStatus.Preparing), runtime = mapOf("a" to bound)))
        queues(old, owner)
        val before = target.revision.value
        queues(old.copy(speedLimitKbps = 10), owner)
        assertEquals(before, target.revision.value)
        queues(old, owner.copy(speedLimitKbps = 10))
        assertEquals(before + 1, target.revision.value)
    }

    @Test
    fun onlyDisplayedWaitingRankChangesRetireATicketIncludingIndirectMoves() = runTest {
        val s = store()
        val original = task("a", TaskStatus.Pending).copy(queueId = "q")
        s.apply(snapshot(original))
        val a = QueueOrderEntry("a", 20)
        val b = QueueOrderEntry("b", 10)
        fun order(vararg entries: QueueOrderEntry) =
            s.apply(HostSignal.Event(HostEvent.QueuePositionsChanged(entries.toList())))
        fun delta(removed: List<String>, added: List<QueueOrderEntry>) =
            s.apply(HostSignal.Event(HostEvent.QueueOrderChanged(removed, added)))
        order(b, a)
        val environment = DiagnosticQueueWatch(null)
        val target = DiagnosticQueueWatch("a")
        val stopEnvironment = s.watchDiagnosticQueues(environment)
        val stopTarget = s.watchDiagnosticQueues(target)
        fun finding(code: String) = target.observe(requireNotNull(DownloadReport.decode(
            jsonObject("taskId" to "a", "reportId" to "r", "findings" to listOf(
                jsonObject("code" to code, "level" to "info", "layer" to "task"),
            )), "a",
        ) { true }))
        finding("queuePosition")
        delta(emptyList(), listOf(QueueOrderEntry("c", 30)))
        order(b, a.copy(order = 25))
        assertEquals(0L, target.revision.value)
        delta(listOf("b"), emptyList())
        delta(emptyList(), listOf(b))
        assertEquals(2L, target.revision.value)
        finding("scheduled")
        order(a)
        assertEquals(2L, target.revision.value)
        finding("queued")
        order(b, a)
        assertEquals(3L, target.revision.value)
        s.apply(HostSignal.Event(HostEvent.QueuesChanged(listOf(Queue("q", "queue", isRunning = false)))))
        val stopped = target.revision.value
        val counts = environment.revision.value
        order(a)
        assertEquals(stopped, target.revision.value)
        assertEquals(counts, environment.revision.value)

        // Queue start reuses this watcher. A predecessor leaves after host capture, before the RPC returns.
        finding("queueStopped")
        order(b, a)
        s.apply(HostSignal.Event(HostEvent.QueuesChanged(listOf(Queue("q", "queue")))))
        target.beginReport()
        val issued = target.revision.value
        delta(listOf("b"), emptyList())
        assertFalse(issued == target.revision.value)
        target.beginReport()
        finding("scheduled")
        val scheduled = target.revision.value
        order(b, a)
        assertEquals(scheduled, target.revision.value)
        target.beginReport()
        order(a)
        assertFalse(scheduled == target.revision.value)

        s.apply(HostSignal.Event(HostEvent.QueuesChanged(emptyList())))
        s.apply(HostSignal.Event(HostEvent.TaskChanged(original.copy(status = TaskStatus.Downloading))))
        val running = target.revision.value
        order(b, a)
        assertEquals(running, target.revision.value)
        stopTarget()
        stopEnvironment()
    }

    @Test
    fun secondarySelectionsRetireOnlyTheirOwnersReview() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Pending), task("b", TaskStatus.Pending)))
        fun pending(id: String, owner: String) {
            val request = SelectionRequest(id, owner, SelectionKind.Bt(emptyList()), SelectionOutcome.Cancelled, 0)
            s.apply(HostSignal.Event(HostEvent.SelectionPending(request)))
        }
        fun resolve(id: String) = s.apply(HostSignal.Event(HostEvent.SelectionResolved(id)))

        pending("a1", "a")
        val target = DiagnosticQueueWatch("a")
        val environment = DiagnosticQueueWatch(null)
        s.watchDiagnosticQueues(target)
        s.watchDiagnosticQueues(environment)
        val initial = target.revision.value
        pending("b1", "b")
        assertEquals(initial, target.revision.value)
        pending("a2", "a")
        val both = target.revision.value
        assertTrue(both > initial)
        resolve("b1")
        assertEquals(both, target.revision.value)
        resolve("a2")
        val remaining = target.revision.value
        assertTrue(remaining > both)
        resolve("a2")
        assertEquals(remaining, target.revision.value)
        resolve("a1")
        assertTrue(target.revision.value > remaining)
        assertEquals(0L, environment.revision.value)
    }

    @Test
    fun fullTaskEventRetiresReviewEvenWhenOnlyAgentVisibleFactsChanged() = runTest {
        val s = store()
        val original = task("a", TaskStatus.Downloading)
        val other = task("b", TaskStatus.Downloading)
        s.apply(snapshot(original, other))
        val target = DiagnosticQueueWatch("a")
        val environment = DiagnosticQueueWatch(null)
        s.watchDiagnosticQueues(target)
        s.watchDiagnosticQueues(environment)
        target.beginReport()
        val issued = target.revision.value
        s.apply(HostSignal.Event(HostEvent.TaskChanged(other.copy(saveDir = "/other"))))
        s.apply(progress("a", TaskStatus.Downloading, 99))
        advanceUntilIdle()
        assertEquals(issued, target.revision.value)

        // A hash-only update maps to the same mobile DTO as the latest progress sample.
        val current = requireNotNull(s.state.value.task("a"))
        s.apply(HostSignal.Event(HostEvent.TaskChanged(current.copy())))
        assertEquals(issued + 1, target.revision.value)
        assertEquals(0L, environment.revision.value)
    }

    @Test
    fun progressKeepsDirectoryAndOnlyTheChangedTargetRetiresDiagnostics() = runTest {
        val s = store()
        val original = task("a", TaskStatus.Downloading)
        s.apply(snapshot(original))
        val before = s.state.value
        s.apply(progress("a", TaskStatus.Downloading, 99))
        advanceUntilIdle()
        assertEquals(before.downloadContext("a"), s.state.value.downloadContext("a"))
        s.apply(HostSignal.Event(HostEvent.RuntimeStatsChanged(RuntimeStats(saveDir = "/default"))))
        advanceUntilIdle()
        val changed = s.state.value
        assertFalse(before.downloadContext(null) == changed.downloadContext(null))
        assertEquals(before.downloadContext("a"), changed.downloadContext("a"))
        s.apply(HostSignal.Event(HostEvent.TaskChanged(original.copy(saveDir = "/other"))))
        assertFalse(changed.downloadContext("a") == s.state.value.downloadContext("a"))
        assertEquals(changed.downloadContext(null), s.state.value.downloadContext(null))
    }

    @Test
    fun progressWithDeletedSentinelRemovesTaskAndRuntime() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading), runtime = mapOf("a" to runtime("a", 1, listOf(seg(0, true))))))
        s.apply(progress("a", TaskStatus.Failed, 0, error = "deleted"))
        assertNull(s.state.value.task("a"))
        assertFalse("a" in s.state.value.runtime)
    }

    @Test
    fun staleRuntimeSampleIsDroppedAndEmptySegmentsKeepPrevious() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading), runtime = mapOf("a" to runtime("a", 5, listOf(seg(0, true), seg(1, true))))))
        s.apply(HostSignal.Event(HostEvent.TaskRuntimeChanged(runtime("a", 4, listOf(seg(0, false))))))
        advanceUntilIdle()
        assertEquals(2, s.state.value.runtime.getValue("a").segments.size)

        s.apply(HostSignal.Event(HostEvent.TaskRuntimeChanged(runtime("a", 6, emptyList()).copy(activeTransfers = 1))))
        advanceUntilIdle()
        val rt = s.state.value.runtime.getValue("a")
        assertEquals(6, rt.sampleSequence)
        assertEquals(2, rt.segments.size)
        assertEquals(1, rt.activeTransfers)
    }

    @Test
    fun pausingClearsActiveSegmentsAndLiveSpeed() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading), runtime = mapOf("a" to runtime("a", 1, listOf(seg(0, true), seg(1, null))))))
        s.apply(progress("a", TaskStatus.Downloading, 4096))
        advanceUntilIdle()
        assertEquals(4096, s.state.value.speeds.getValue("a").down)

        s.apply(progress("a", TaskStatus.Paused, 4096))
        val st = s.state.value
        assertEquals(TaskStatus.Paused, st.task("a")?.status)
        assertEquals(0L, st.speeds.getValue("a").down)
        assertTrue(st.runtime.getValue("a").segments.all { it.active == false })
        assertEquals(0, st.runtime.getValue("a").activeTransfers)
    }

    @Test
    fun resumingDoesNotReviveRecordingFromPreviousRunOrInactiveSnapshot() = runTest {
        val s = store()
        val live = runtime("a", 1, emptyList()).copy(recording = "hls")
        s.apply(snapshot(task("a", TaskStatus.Downloading), runtime = mapOf("a" to live)))
        s.apply(progress("a", TaskStatus.Paused, 0))
        s.apply(HostSignal.Event(HostEvent.TaskRuntimeChanged(live.copy(sampleSequence = 2))))
        s.apply(progress("a", TaskStatus.Downloading, 0))
        advanceUntilIdle()
        assertNull(s.state.value.runtime.getValue("a").recording)

        s.apply(snapshot(task("a", TaskStatus.Failed), runtime = mapOf("a" to live)))
        s.apply(progress("a", TaskStatus.Preparing, 0))
        advanceUntilIdle()
        assertNull(s.state.value.runtime.getValue("a").recording)
    }

    @Test
    fun completedTasksLeaveNoRuntimeAndLateSamplesCannotReaddIt() = runTest {
        val s = store()
        s.apply(snapshot())
        for (index in 0 until 600) {
            val id = "t$index"
            s.apply(HostSignal.Event(HostEvent.TaskChanged(task(id, TaskStatus.Downloading))))
            s.apply(HostSignal.Event(HostEvent.TaskRuntimeChanged(runtime(id, index + 1L, listOf(seg(0, true))))))
            advanceUntilIdle()
            assertEquals(setOf(id), s.state.value.runtime.keys)
            // 两条完成路径：TaskChanged / TaskProgress。
            if (index % 2 == 0) {
                s.apply(HostSignal.Event(HostEvent.TaskChanged(task(id, TaskStatus.Completed))))
            } else {
                s.apply(progress(id, TaskStatus.Completed, 0))
            }
            advanceUntilIdle()
            assertTrue(id, s.state.value.runtime.isEmpty())
            // 迟到的采样（序号更高也一样）不得把条目加回来。
            s.apply(HostSignal.Event(HostEvent.TaskRuntimeChanged(runtime(id, index + 10_000L, listOf(seg(0, true))))))
            advanceUntilIdle()
            assertTrue(id, s.state.value.runtime.isEmpty())
        }
        assertEquals(600, s.state.value.tasks.size)
    }

    @Test
    fun snapshotRuntimeOfCompletedTasksIsDroppedButPausedAndFailedKeepSegments() = runTest {
        val s = store()
        s.apply(
            snapshot(
                task("run", TaskStatus.Downloading), task("paused", TaskStatus.Paused),
                task("failed", TaskStatus.Failed), task("done", TaskStatus.Completed),
                runtime = listOf("run", "paused", "failed", "done", "gone").associateWith { runtime(it, 1, listOf(seg(0, true))) },
            ),
        )
        assertEquals(setOf("run", "paused", "failed"), s.state.value.runtime.keys)
        s.apply(progress("paused", TaskStatus.Completed, 0))
        s.apply(progress("failed", TaskStatus.Paused, 0))
        advanceUntilIdle()
        assertEquals(setOf("run", "failed"), s.state.value.runtime.keys)
        assertTrue(s.state.value.runtime.getValue("failed").segments.all { it.active == false })
    }

    @Test
    fun staleSignalMakesStateReadOnlyAndDropsRuntimeAndSpeeds() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading), runtime = mapOf("a" to runtime("a", 1, listOf(seg(0, true))))))
        s.apply(progress("a", TaskStatus.Downloading, 100))
        s.apply(HostSignal.Stale)
        val st = s.state.value
        assertTrue(st.isReadOnly)
        assertTrue(st.runtime.isEmpty())
        assertTrue(st.speeds.isEmpty())
        assertEquals(1, st.tasks.size)
    }

    @Test
    fun highFrequencyProgressIsCoalescedIntoOnePublish() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading)))
        val before = s.state.value
        repeat(20) { s.apply(progress("a", TaskStatus.Downloading, it.toLong() + 1)) }
        assertTrue("non-structural progress must not publish synchronously", s.state.value === before)
        advanceUntilIdle()
        assertEquals(20L, s.state.value.speeds.getValue("a").down)
    }

    @Test
    fun sectionChangedReplacesTheSectionImmediatelyAndNoticesDoNotTouchState() = runTest {
        val s = store()
        s.apply(
            HostSignal.Snapshot(
                HostSnapshot(
                    info = HostInfo("t", "1", 7, emptySet()),
                    daemonConnected = true,
                    tasks = emptyList(),
                    runtime = emptyMap(),
                    queues = emptyList(),
                    queueOrder = emptyList(),
                    groups = emptyList(),
                    stats = RuntimeStats(),
                    priorityTaskId = null,
                    pendingSelections = emptyList(),
                    config = emptyMap(),
                    configRevision = 1,
                    rssSources = emptyList(),
                    cloudDevices = emptyList(),
                    linkDevices = emptyList(),
                    sections = mapOf("agent.gateway" to """{"takeoverEnabled":false}"""),
                ),
            ),
        )
        assertEquals("""{"takeoverEnabled":false}""", s.state.value.sections["agent.gateway"])
        s.apply(HostSignal.Event(HostEvent.SectionChanged("agent.gateway", """{"takeoverEnabled":true}""")))
        assertEquals("""{"takeoverEnabled":true}""", s.state.value.sections["agent.gateway"])
        val before = s.state.value
        s.apply(HostSignal.Event(HostEvent.Notice("captureTasksStarted", """["t1"]""")))
        advanceUntilIdle()
        assertEquals(before, s.state.value)
    }

    private fun keys(vararg pairs: Pair<String, Long>) = pairs.map { QueueOrderEntry(it.first, it.second) }

    private fun HostStore.rank(id: String) = state.value.queueOrder.rank(id)

    @Test
    fun queueOrderDeltaKeepsRanksByKeyAndDoesNotRekeyOthers() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Pending), task("b", TaskStatus.Pending), task("c", TaskStatus.Pending)))
        s.apply(HostSignal.Event(HostEvent.QueuePositionsChanged(keys("a" to 10, "b" to 20, "c" to 30))))
        advanceUntilIdle()
        assertEquals(listOf(1, 2, 3), listOf("a", "b", "c").map { s.rank(it) })

        // 队首出队：其余任务的键不变，名次整体前移。
        s.apply(HostSignal.Event(HostEvent.QueueOrderChanged(listOf("a"), emptyList())))
        advanceUntilIdle()
        assertEquals(listOf(0, 1, 2), listOf("a", "b", "c").map { s.rank(it) })
        assertEquals(20L, s.state.value.queueOrder.orderOf("b"))

        // 新增排在键的名次位置；同任务多次出现以最后一项为准；已有任务按新键移动。
        s.apply(
            HostSignal.Event(
                HostEvent.QueueOrderChanged(emptyList(), keys("d" to 5, "d" to 25, "b" to 40)),
            ),
        )
        advanceUntilIdle()
        assertEquals(listOf("d", "c", "b"), s.state.value.queueOrder.entries.map { it.taskId })
        assertEquals(listOf(1, 2, 3), listOf("d", "c", "b").map { s.rank(it) })

        // 全量消息整表替换。
        s.apply(HostSignal.Event(HostEvent.QueuePositionsChanged(keys("c" to 1, "b" to 2))))
        advanceUntilIdle()
        assertEquals(listOf(0, 2, 1), listOf("d", "b", "c").map { s.rank(it) })
    }

    @Test
    fun queueOrderInstanceIsReusedWhenOrderUnchanged() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Pending), task("b", TaskStatus.Downloading)))
        s.apply(HostSignal.Event(HostEvent.QueuePositionsChanged(keys("a" to 1))))
        advanceUntilIdle()
        val before = s.state.value.queueOrder
        s.apply(progress("b", TaskStatus.Downloading, 5))
        advanceUntilIdle()
        assertTrue(s.state.value.queueOrder === before)
    }

    private fun loadingSnapshot(total: Long) = HostSignal.Snapshot(
        HostSnapshot(
            info = HostInfo("t", "1", 17, emptySet()), daemonConnected = true, tasks = emptyList(), runtime = emptyMap(),
            queues = emptyList(), queueOrder = emptyList(), groups = emptyList(), stats = RuntimeStats(), priorityTaskId = null,
            pendingSelections = emptyList(), config = emptyMap(), configRevision = 1, rssSources = emptyList(),
            cloudDevices = emptyList(), linkDevices = emptyList(),
            tasksLoading = true, taskTotal = total,
        ),
    )

    @Test
    fun loadingSnapshotIsLoadingPhaseNotAnEmptyList() = runTest {
        val s = store()
        assertEquals(TaskTable.Ready, s.state.value.taskTable)

        s.apply(loadingSnapshot(230_000))
        val loading = s.state.value
        assertEquals(Connection.Live, loading.connection)
        assertTrue(loading.tasks.isEmpty())
        assertTrue(loading.tasksLoading)
        assertEquals(TaskTable.Loading(230_000), loading.taskTable)

        s.apply(snapshot(task("a", TaskStatus.Downloading), task("b", TaskStatus.Completed)))
        val ready = s.state.value
        assertFalse(ready.tasksLoading)
        assertEquals(TaskTable.Ready, ready.taskTable)
        assertEquals(listOf("a", "b"), ready.tasks.map { it.taskId })
    }

    @Test
    fun resyncReloadDropsTheStaleListInsteadOfPresentingItAsComplete() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading)))
        assertEquals(TaskTable.Ready, s.state.value.taskTable)

        s.apply(loadingSnapshot(1))
        assertEquals(TaskTable.Loading(1), s.state.value.taskTable)
        assertTrue("半份 / 旧列表不得在载入期间继续当作完整列表", s.state.value.tasks.isEmpty())
    }

    @Test
    fun taskSpeedHistorySurvivesALoadingSnapshot() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading)))
        s.apply(progress("a", TaskStatus.Downloading, 4096))
        advanceUntilIdle()
        assertTrue("a" in s.state.value.taskSpeedHistory)

        s.apply(loadingSnapshot(1))
        s.apply(snapshot(task("a", TaskStatus.Downloading)))
        assertTrue("a" in s.state.value.taskSpeedHistory)
    }

    @Test
    fun taskSpeedHistoryIsPrunedWhenTheCompleteSnapshotLacksTheTask() = runTest {
        val s = store()
        s.apply(snapshot(task("a", TaskStatus.Downloading)))
        s.apply(progress("a", TaskStatus.Downloading, 4096))
        advanceUntilIdle()

        s.apply(loadingSnapshot(1))
        s.apply(snapshot(task("b", TaskStatus.Downloading)))
        assertFalse("a" in s.state.value.taskSpeedHistory)
    }

    private fun session(signals: Flow<HostSignal>): HostSession {
        val unused = Proxy.newProxyInstance(HostSession::class.java.classLoader, arrayOf(HostSession::class.java)) { _, method, _ ->
            throw UnsupportedOperationException(method.name)
        } as HostSession
        return object : HostSession by unused {
            override val signals: Flow<HostSignal> = signals
        }
    }

    @Test
    fun signalStreamEndingWithoutFatalSurfacesAFailureInsteadOfFreezingOnLoading() = runTest {
        val s = store()
        s.attach(session(flowOf(loadingSnapshot(1))))
        advanceUntilIdle()
        val failed = s.state.value.connection
        assertTrue("会话意外结束必须进入失败态（断连横幅），不能停在加载态 Live", failed is Connection.Failed)
        assertEquals(HostErrorCode.Unavailable, (failed as Connection.Failed).error.code)
    }

    @Test
    fun fatalBeforeStreamEndKeepsTheRealReason() = runTest {
        val s = store()
        val fatal = HostException(HostErrorCode.Unauthorized, message = "revoked")
        val live = runtime("a", 1, emptyList()).copy(recording = "flv")
        val active = snapshot(task("a", TaskStatus.Downloading), runtime = mapOf("a" to live))
        s.attach(session(flowOf(active, progress("a", TaskStatus.Downloading, 4096), HostSignal.Fatal(fatal))))
        advanceUntilIdle()
        val state = s.state.value
        assertEquals(Connection.Failed(fatal), state.connection)
        assertEquals(TaskStatus.Downloading, state.task("a")?.status)
        assertTrue(state.runtime.isEmpty())
        assertTrue(state.speeds.isEmpty())
    }

    @Test
    fun detachDoesNotReportTheCancelledStreamAsFailure() = runTest {
        val s = store()
        val signals = MutableSharedFlow<HostSignal>(replay = 1)
        signals.emit(snapshot())
        s.attach(session(signals))
        advanceUntilIdle()
        s.detach()
        advanceUntilIdle()
        assertEquals(Connection.Live, s.state.value.connection)
    }

    @Test
    fun checkedExceptionFromTheBindingBecomesFailureNotACrash() = runTest {
        val s = store()
        s.attach(session(flow { emit(snapshot()); throw Exception("uniffi internal") }))
        advanceUntilIdle()
        val failed = s.state.value.connection
        assertTrue(failed is Connection.Failed)
        assertEquals(HostErrorCode.Internal, (failed as Connection.Failed).error.code)
    }
}
