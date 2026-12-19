package com.fluxdown.core.protocol

import com.fluxdown.core.model.HostInfo
import com.fluxdown.core.model.Queue
import com.fluxdown.core.model.Task
import com.fluxdown.core.model.TaskStatus
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DiagnosticsTest {
    private fun check(action: String?) =
        DiagnosticCheckDto(id = "x", repair = action?.let { DiagnosticRepairParams(it, "t") })

    @Test
    fun camelMatchesWeb() {
        assertEquals("CheckDisk", DiagnosticsLogic.camel("check_disk"))
        assertEquals("SaveDir", DiagnosticsLogic.camel("save_dir"))
        assertEquals("RefreshTrackers", DiagnosticsLogic.camel("refreshTrackers"))
        assertEquals("doctorCheckLogDir", DiagnosticsLogic.checkKey("log_dir"))
        assertEquals("doctorHintLowDiskSpace", DiagnosticsLogic.hintKey("low_disk_space"))
        assertEquals("doctorActionFixComponent", DiagnosticsLogic.actionKey("fix_component"))
    }

    @Test
    fun desktopOnlyChecksAreHidden() {
        val checks = listOf("nmh_binary", "url_protocol", "autostart", "notifications", "elevated_run", "save_dir", "daemon", "log_dir")
            .map { DiagnosticCheckDto(id = it) }
        assertEquals(listOf("save_dir", "daemon", "log_dir"), DiagnosticsLogic.visibleChecks(checks).map { it.id })
    }

    @Test
    fun repairHidesDesktopActionsAndUnlabelledOnes() {
        val labelled: (String) -> Boolean = { true }
        assertEquals("t", DiagnosticsLogic.repair(check("fix_component"), labelled)?.target)
        assertNotNull(DiagnosticsLogic.repair(check("enable_service"), labelled))
        for (hidden in listOf("open_log_dir", "openLogDir", "fix_dir_access", "open_settings", "reregister", "register", "test_notification")) {
            assertNull(hidden, DiagnosticsLogic.repair(check(hidden), labelled))
        }
        assertNull(DiagnosticsLogic.repair(check(null), labelled))
        assertNull(DiagnosticsLogic.repair(check("fix_component")) { false })
    }

    @Test
    fun repairErrorReasons() {
        assertEquals("doctorRepairCancelled", DiagnosticsLogic.repairErrorKey("elevationCancelled"))
        assertEquals("doctorRepairUnavailable", DiagnosticsLogic.repairErrorKey("elevationUnavailable"))
        assertEquals("doctorRepairRunningElevated", DiagnosticsLogic.repairErrorKey("runningElevated"))
        assertEquals("doctorRepairIncomplete", DiagnosticsLogic.repairErrorKey("repairIncomplete"))
        assertEquals("doctorRepairNotApplicable", DiagnosticsLogic.repairErrorKey("repairNotApplicable"))
        assertNull(DiagnosticsLogic.repairErrorKey("other"))
        assertNull(DiagnosticsLogic.repairErrorKey(null))
    }

    @Test
    fun issueCountIsWarnPlusError() {
        val checks = listOf(
            DiagnosticCheckDto("a", level = DiagnosticLevel.Ok),
            DiagnosticCheckDto("b", level = DiagnosticLevel.Warn),
            DiagnosticCheckDto("c", level = DiagnosticLevel.Error),
            DiagnosticCheckDto("d", level = DiagnosticLevel.Info),
            DiagnosticCheckDto("e", level = DiagnosticLevel.Unknown("fatal")),
        )
        assertEquals(2, DiagnosticsLogic.issueCount(checks))
    }

    @Test
    fun worstLevelOrdering() {
        assertEquals(DiagnosticLevel.Warn, DiagnosticsLogic.worst(listOf(DiagnosticLevel.Ok, DiagnosticLevel.Info, DiagnosticLevel.Warn)))
        assertEquals(DiagnosticLevel.Error, DiagnosticsLogic.worst(listOf(DiagnosticLevel.Ok, DiagnosticLevel.Error, DiagnosticLevel.Warn)))
        assertEquals(DiagnosticLevel.Info, DiagnosticsLogic.worst(listOf(DiagnosticLevel.Ok, DiagnosticLevel.Info)))
        assertEquals(DiagnosticLevel.Ok, DiagnosticsLogic.worst(emptyList()))
        // unknown 按 info 处理：压过 ok、不压过 warn
        val unknown = DiagnosticLevel.Unknown("x")
        assertEquals(unknown, DiagnosticsLogic.worst(listOf(DiagnosticLevel.Ok, unknown)))
        assertEquals(DiagnosticLevel.Warn, DiagnosticsLogic.worst(listOf(unknown, DiagnosticLevel.Warn)))
    }

    @Test
    fun levelWireRoundTrip() {
        for (level in listOf(DiagnosticLevel.Info, DiagnosticLevel.Ok, DiagnosticLevel.Warn, DiagnosticLevel.Error)) {
            assertEquals(level, DiagnosticLevel.fromWire(level.wire))
        }
        assertEquals(DiagnosticLevel.Unknown("fatal"), DiagnosticLevel.fromWire("fatal"))
    }

    @Test
    fun reportParsesChecksWithOptionalFields() {
        val report = DiagnosticsReportDto.fromJson(
            Json.parse(
                """{"generatedAtUnixMs":1700000000000,"appVersion":"1.4.0","platform":"linux-x86_64","agentDataDir":"/data",
                |"daemonConnected":true,"checks":[
                |{"id":"save_dir","target":"/dl","level":"warn","detail":"low","hint":"check_disk","repair":{"action":"fix_dir_access","target":"/dl"}},
                |{"id":"daemon","level":"ok","detail":"fine"},
                |{"level":"ok","detail":"no id: skipped"}]}""".trimMargin(),
            ),
        )
        assertEquals(1_700_000_000_000L, report.generatedAtUnixMs)
        assertEquals("1.4.0", report.appVersion)
        assertTrue(report.daemonConnected)
        assertEquals(listOf("save_dir", "daemon"), report.checks.map { it.id })
        val first = report.checks[0]
        assertEquals(DiagnosticLevel.Warn, first.level)
        assertEquals("check_disk", first.hint)
        assertEquals(DiagnosticRepairParams("fix_dir_access", "/dl"), first.repair)
        val second = report.checks[1]
        assertEquals("", second.target)
        assertEquals("", second.hint)
        assertNull(second.repair)
    }

    @Test
    fun repairParamsWireShape() {
        assertEquals("""{"action":"fix_component","target":"t"}""", DiagnosticRepairParams("fix_component", "t").toJson().toJson())
        assertEquals("""{"action":"enable_service","target":""}""", DiagnosticRepairParams("enable_service").toJson().toJson())
        assertEquals("""{"targetPath":"/tmp/a.zip"}""", LogExportParams("/tmp/a.zip").toJson().toJson())
    }

    @Test
    fun describeAndLogResultsParseLeniently() {
        val env = DaemonDiagnosticsDescribe.fromJson(
            Json.parse("""{"service":{"serviceVersion":"1.4.0","protocolVersion":7},"tasks":3,"queues":2,"configRevision":9,"logDir":"/logs","components":[{}]}"""),
        )
        assertEquals("1.4.0", env.service.serviceVersion)
        assertEquals(7L, env.service.protocolVersion)
        assertEquals(3L, env.tasks)
        assertEquals(0L, env.groups)
        assertEquals("/logs", env.logDir)
        assertEquals(DaemonDiagnosticsDescribe(), DaemonDiagnosticsDescribe.fromJson(Json.parse("{}")))

        assertEquals(LogExportResult("/tmp/x.zip", 42), LogExportResult.fromJson(Json.parse("""{"path":"/tmp/x.zip","bytes":42}""")))
        assertNull(LogExportResult.fromJson(Json.parse("""{"bytes":42}""")))
        assertEquals(LogPathsDto("/a", ""), LogPathsDto.fromJson(Json.parse("""{"agentLogDir":"/a"}""")))
    }

    @Test
    fun repairTagDistinguishesSameIdAndTarget() {
        val c = DiagnosticCheckDto("save_dir", target = "/dl")
        assertEquals("0-save_dir-/dl", DiagnosticsLogic.repairTag(0, c))
        assertFalse(DiagnosticsLogic.repairTag(0, c) == DiagnosticsLogic.repairTag(1, c))
    }

    @Test
    fun exportOnlyRebuildsRecognizedReasonsForTheRequestedTask() {
        val result = Json.parse(
            """{"reportId":"secret","taskId":"a","summary":"https://secret","findings":[
            {"code":"queued","layer":"task","level":"warning","value":3,"detail":"/private/file"},
            {"code":"future","layer":"task","level":"ok","action":"retry"},
            {"code":"queued\nsecret","layer":"task","level":"ok"}],"checks":["current","unrecognized"]}""",
        )
        assertNull(DownloadReport.decode(result, null) { true })
        assertNull(DownloadReport.decode(result, "b") { true })
        val report = requireNotNull(DownloadReport.decode(result, "a") { it.startsWith("queued") })
        assertEquals("queued", report.summary)
        assertEquals(listOf(DownloadCheck.Current), report.checks)
        assertEquals("unknown", report.findings[1].level)
        assertNull(report.findings[1].action)
        assertEquals(3uL, report.findings.first().value)
    }

    @Test
    fun queueActionsAreRestrictedToTheSelectedTasksActualQueue() {
        val main = Queue(Queue.MAIN, "same name")
        val custom = Queue("custom", "same name", isRunning = false)
        val task = Task("a", "", "", "file", "", TaskStatus.Pending, 0, 0, queueId = "custom")
        val state = HostState(
            connection = Connection.Live, info = HostInfo("host", "1", 1, setOf(HostCapability.daemonQueues)),
            queues = listOf(main, custom), tasks = listOf(task, task.copy(taskId = "b", queueId = "")),
        )
        assertEquals(listOf(custom), state.diagnosticQueues("a"))
        assertEquals(listOf(main), state.diagnosticQueues("b"))
        assertEquals(listOf(main, custom), state.diagnosticQueues(null))
        assertTrue(state.diagnosticQueues("deleted").isEmpty())
        assertTrue(state.copy(queues = listOf(main)).diagnosticQueues("a").isEmpty())
        assertTrue(state.copy(connection = Connection.Stale).diagnosticQueues("a").isEmpty())
        assertTrue(state.copy(info = null).diagnosticQueues("a").isEmpty())
    }

    @Test
    fun httpRecheckRequiresTheSameValidStatusAndMovesTheBaseline() {
        fun report(value: Int?, code: String = "httpStatus") = requireNotNull(DownloadReport.decode(
            jsonObject("reportId" to "r", "findings" to listOf(jsonObjectOmitNulls(
                "code" to code, "value" to value, "level" to "error", "layer" to "task",
            ))), null,
        ) { true })
        val history = DiagnosticRecheck()
        assertNull(history.observe(report(503), null))
        assertEquals(RecheckResult.Persists, history.observe(report(503), null))
        assertEquals(RecheckResult.Inconclusive, history.observe(report(502), null))
        assertEquals(RecheckResult.Persists, history.observe(report(502), null))
        for (value in listOf(null, null, 200, 200, 600, 600, 502)) {
            assertEquals(RecheckResult.Inconclusive, history.observe(report(value), null))
        }
        val limit = DiagnosticRecheck()
        assertNull(limit.observe(report(1024, "queueLimit"), null))
        assertEquals(RecheckResult.Persists, limit.observe(report(2048, "queueLimit"), null))
    }

    @Test
    fun directoryFailureRequiresNewConfirmedWriteEvidence() {
        fun report(code: String, level: String = "ok") = requireNotNull(DownloadReport.decode(
            jsonObject("reportId" to "r", "findings" to listOf(jsonObject("code" to code, "level" to level, "layer" to "device"))),
            null,
        ) { true })
        fun plan(target: String, check: DownloadCheck = DownloadCheck.Directory) = requireNotNull(DownloadPlan.decode(
            jsonObject("ticket" to "t", "target" to target, "checks" to listOf(check.wire)), check,
        ))
        val history = DiagnosticRecheck()
        val original = plan("/save")
        assertNull(history.observe(report("directoryFailed", "error"), original))
        assertEquals(RecheckResult.Inconclusive, history.observe(report("hostConnected"), null))
        assertEquals(RecheckResult.Inconclusive, history.observe(report("diskFree"), original))
        assertEquals(RecheckResult.Inconclusive, history.observe(report("directoryOk"), null))
        assertEquals(RecheckResult.Inconclusive, history.observe(report("directoryOk"), plan("/save", DownloadCheck.Current)))
        assertEquals(RecheckResult.Inconclusive, history.observe(report("directoryOk"), plan("/other")))
        assertEquals(RecheckResult.Inconclusive, history.observe(report("directoryOk", "unknown"), original))
        assertEquals(RecheckResult.Persists, history.observe(report("directoryFailed", "error"), original))
        assertEquals(RecheckResult.Resolved, history.observe(report("directoryOk"), plan("/save")))
        assertNull(history.observe(report("directoryCleanup", "error"), original))
        assertEquals(RecheckResult.Inconclusive, history.observe(report("directoryOk"), original))
    }

    @Test
    fun scopeSurvivesProgressButNotRouteOrSessionChanges() {
        val task = Task("a", "https://host/private", "", "a", "/save", TaskStatus.Pending, 0, 100)
        val state = HostState(tasks = listOf(task), connection = Connection.Live)
        val initial = state.downloadContext("a")
        assertEquals(initial, state.copy(tasks = listOf(task.copy(downloadedBytes = 1))).downloadContext("a"))
        for (changed in listOf(
            state.copy(snapshotGeneration = 1),
            state.copy(configRevision = 1),
            state.copy(connection = Connection.Stale),
            state.copy(tasks = emptyList()),
            state.copy(tasks = listOf(task.copy(autoRoute = "direct"))),
            state.copy(tasks = listOf(task.copy(saveDir = "/other"))),
            state.copy(tasks = listOf(task.copy(status = TaskStatus.Downloading))),
            state.copy(sections = mapOf(HostSection.agentSession to "null")),
        )) assertFalse(initial == changed.downloadContext("a"))
    }

    @Test
    fun pickerNeverUsesSourceOrPathAsTitle() {
        for (name in listOf("https://site/a?token=secret", "magnet:?xt=secret", "C:\\下载\\a", "a?signature=secret", "data:text/plain,secret")) {
            assertNull(diagnosticTaskName(name))
        }
        for (name in listOf("下载  资料.tar.gz", "שיר.mp3", "e\u0301".repeat(600) + ".zip")) {
            assertEquals(name, diagnosticTaskName(name))
        }
    }

    @Test
    fun summaryCannotBeExtendedByHostTextOrOversizedCodes() {
        val finding = jsonObject("code" to "directoryOk", "level" to "ok", "layer" to "device")
        val invalid = jsonObject("code" to "z".repeat(49), "level" to "ok", "layer" to "device")
        val report = DownloadReport.decode(
            jsonObject("reportId" to "id", "findings" to listOf(invalid) + List(70) { finding }, "summary" to "token"),
            null,
        ) { true }
        assertEquals(List(64) { "directoryOk" }.joinToString("\n"), report?.summary)
    }

    @Test
    fun currentRouteConsentNeverIncludesDirect() {
        fun decode(checks: String) = DownloadPlan.decode(
            Json.parse("""{"ticket":"t","target":"example","checks":$checks}"""), DownloadCheck.Current,
        )
        assertNull(decode("""["current","direct"]"""))
        assertNull(decode("""["direct"]"""))
        assertNull(decode("""["current",null]"""))
        assertEquals("t", decode("""["current"]""")?.ticket)
    }

    @Test
    fun recordResetsOnHostChange() {
        val record = DiagnosticsRecord()
        record.record("a", 2)
        record.reset(ifHostIsNot = "a")
        assertEquals(2, record.issues)
        record.reset(ifHostIsNot = "b")
        assertNull(record.issues)
        assertNull(record.hostId)
        record.record("b", 0)
        assertEquals(0, record.issues)
        record.reset(ifHostIsNot = "b")
        assertEquals(0, record.issues)
    }
}
