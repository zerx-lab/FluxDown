package com.fluxdown.bridge

import com.fluxdown.core.capture.CapturePlan
import com.fluxdown.core.host.CreateTaskRequest
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.TaskStatus
import com.fluxdown.core.host.HostSession as HostPort
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.jsonObject
import com.fluxdown.core.json.longOrNull
import com.fluxdown.core.json.strOrNull
import com.fluxdown.core.store.HostMirror
import com.fluxdown.core.store.HostOccurrence
import com.fluxdown.core.store.NotificationEvent
import com.sun.net.httpserver.HttpServer
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.File
import java.net.InetAddress
import java.net.InetSocketAddress
import java.nio.file.Files

/**
 * 经生成的绑定与宿主机原生库跑起真实的内嵌引擎：证明库能加载、绑定与库一致，
 * 外壳依赖的信号、事件流、调用与错误换算在真实数据上成立。离线：下载源是本测试里的回环 HTTP 服务。
 * 进程内只有一个引擎，因此全部检查共用一次启动。
 */
class LocalHostSmokeTest {
    private val payload = ByteArray(256 * 1024) { i -> ((i * 31) xor (i ushr 8)).toByte() }
    private val root = Files.createTempDirectory("fluxdown-bridge").toFile()
    private val server = HttpServer.create(InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0)
    private val engine = LocalEngine(
        dataDir = File(root, "data").path,
        saveDir = File(root, "downloads").path,
        deviceName = null,
        externalLogDir = null,
    )

    @Before
    fun startServer() {
        server.createContext("/file.bin") { exchange ->
            try {
                val head = exchange.requestMethod == "HEAD"
                exchange.sendResponseHeaders(200, if (head) -1 else payload.size.toLong())
                if (!head) exchange.responseBody.write(payload)
            } finally {
                exchange.close()
            }
        }
        server.start()
    }

    @After
    fun cleanUp() {
        server.stop(0)
        root.deleteRecursively()
    }

    @Test
    fun localEngineServesTheShellAndTheInterface() = runBlocking {
        val session = FluxBridge.openLocal(engine)

        // 界面的事件流：每批是 JSON 数组，第一项是快照。
        val wire = session.attachWire()
        val batch = withTimeout(STEP_MS) { wire.nextBatch() }.orEmpty()
        assertTrue(batch.take(80), batch.startsWith("""[{"t":"snapshot""""))

        // 外壳的信号：免打扰唤起建的任务下载完成，完成后的路径指向真实文件。
        val shell = Consumer(session)
        shell.await<HostOccurrence.Synced>()
        val saveDir = shell.mirror.state().config["default_save_dir"].orEmpty()
        assertEquals(engine.saveDir, saveDir)
        val source = "http://127.0.0.1:${server.address.port}/file.bin"
        val create = CapturePlan.Create(CreateTaskRequest(url = source, saveDir = saveDir, offeredSaveDir = saveDir))
        val taskId = Json.parse(session.invoke(create.method, create.paramsJson())).strOrNull("taskId")
        val finished = shell.await<HostOccurrence.Finished>().event
        assertEquals(NotificationEvent.Kind.Completed to taskId, finished.kind to finished.task.taskId)
        assertArrayEquals(payload, File(finished.task.path!!).readBytes())

        // 界面的调用：结果与失败都是协议原样的 JSON。
        val revision = Json.parse(session.invoke("daemon.config.get")).longOrNull("revision")
        val patch = jsonObject("expectedRevision" to revision, "values" to mapOf("max_auto_retries" to "5")).toJson()
        session.invoke("daemon.config.patch", patch)
        val stale = failureOf { session.invoke("daemon.config.patch", patch) }
        assertEquals(HostErrorCode.Conflict, stale.code)
        assertEquals("conflict", stale.data.strOrNull("code"))

        // 停止事件流唤醒等待者；会话关闭后，取信号得到结束，调用得到可重试的失败。
        val drained = launch { do { val more = wire.nextBatch() } while (more != null) }
        wire.stop()
        withTimeout(STEP_MS) { drained.join() }
        wire.close()
        session.close()
        assertNull(session.nextSignal())
        val closed = failureOf { session.invoke("daemon.config.get") }
        assertEquals(HostErrorCode.Unavailable, closed.code)
        assertTrue(closed.retryable)

        // 引擎还在运行：重新打开的会话看得到刚才的任务。
        val again = FluxBridge.openLocal(engine)
        val tasks = Consumer(again).await<HostOccurrence.Synced>().tasks
        assertEquals(TaskStatus.Completed, tasks.single { it.taskId == taskId }.status)
        again.close()
    }

    /** 与外壳相同的消费方式：信号进镜像，再看镜像报告了什么。首个快照可能只有表头，任务表随后才到。 */
    private class Consumer(private val session: HostPort) {
        val happened = ArrayList<HostOccurrence>()
        val mirror = HostMirror { happened += it }

        suspend fun step() {
            val signal = withTimeout(STEP_MS) { session.nextSignal() } ?: throw AssertionError("the session ended")
            mirror.apply(signal, System.currentTimeMillis() / 1000)
        }

        suspend inline fun <reified T : HostOccurrence> await(): T {
            while (true) {
                happened.firstNotNullOfOrNull { it as? T }?.let { return it }
                step()
            }
        }
    }

    private suspend fun failureOf(call: suspend () -> Unit): HostException = try {
        call()
        throw AssertionError("expected a failure")
    } catch (e: HostException) {
        e
    }

    private companion object {
        const val STEP_MS = 60_000L
    }
}
