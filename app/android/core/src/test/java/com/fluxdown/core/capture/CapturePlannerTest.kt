package com.fluxdown.core.capture

import com.fluxdown.core.host.CloudDevice
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.LinkDevice
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.bool
import com.fluxdown.core.json.get
import com.fluxdown.core.json.jsonObject
import com.fluxdown.core.json.strOrNull
import com.fluxdown.core.store.AgentPreferences
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import java.net.URLEncoder
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** 唤起是直接建任务、下发到设备，还是交给用户确认。 */
class CapturePlannerTest {
    private val apk = ExternalDownload("https://h.test/a.apk")
    private val zip = ExternalDownload("https://h.test/a.zip")

    private fun state(silent: Boolean = true, rules: String = "apk=cloud:pc", connection: Connection = Connection.Live) = HostState(
        connection = connection,
        config = mapOf("default_save_dir" to "/d"),
        cloudDevices = listOf(CloudDevice("pc", "PC", isOnline = false, isCurrent = false)),
        linkDevices = listOf(LinkDevice("fp", "NAS", online = true, revoked = false)),
        preferences = AgentPreferences.parse(
            jsonObject(
                "values" to jsonObject(SilentCapture.SILENT_PREF to silent, CaptureDeviceRules.PREFERENCE_KEY to rules),
            ).toJson(),
        ),
    )

    private fun plan(
        vararg downloads: ExternalDownload,
        state: HostState = state(),
        source: CaptureSource = CaptureSource.Url,
        dir: SaveDirState = SaveDirState.None,
        guide: Boolean = false,
        phone: ThisPhone? = null,
    ) = CapturePlanner.plan(source, downloads.toList(), dir, state, guide, phone)

    /** 当前主机是 NAS，保存着 [accessKey]；手机自己没有开免打扰。 */
    private fun phone(accessKey: String? = "fdl1.me.mac", connection: Connection = Connection.Live, guide: Boolean = false) = ThisPhone(
        ThisPhone.fingerprintOf(accessKey),
        HostState(
            connection = connection,
            config = mapOf("default_save_dir" to "/phone"),
            cloudDevices = listOf(
                CloudDevice("phone", "Phone", isOnline = true, isCurrent = true),
                CloudDevice("pc", "PC", isOnline = true, isCurrent = false),
            ),
        ),
        guide,
    )

    private fun hereIn(dir: String, plan: CapturePlan) {
        val create = plan as CapturePlan.Create
        assertTrue(create.onThisPhone)
        assertEquals(dir, create.request.saveDir)
    }

    private fun confirm(vararg groups: Pair<ExternalDownload, CaptureRoute>) =
        CapturePlan.Confirm(groups.map { (download, route) -> CaptureGroup(listOf(download), route) })

    @Test fun silentDownloadGoesToTheMatchedDeviceOnly() {
        val dispatch = plan(apk.copy(fileName = "b.apk")) as CapturePlan.Dispatch
        assertEquals("agent.remote.dispatch", dispatch.method)
        assertEquals(
            Json.parse("""{"toDevice":"pc","url":"https://h.test/a.apk","fileName":"b.apk","nameIsHint":true}"""),
            Json.parse(dispatch.paramsJson()),
        )
        val link = plan(apk, state = state(rules = "apk=link:fp")) as CapturePlan.Dispatch
        assertEquals("agent.link.dispatch", link.method)
        assertEquals(Json.parse("""{"fingerprint":"fp","url":"https://h.test/a.apk"}"""), Json.parse(link.paramsJson()))
        assertEquals("/d", (plan(zip) as CapturePlan.Create).request.saveDir)
    }

    @Test fun matchedDeviceNeverFallsBackToASilentLocalDownload() {
        assertEquals(
            confirm(apk to CaptureRoute("cloud:gone", RoutingError.TargetUnavailable)),
            plan(apk, state = state(rules = "apk=cloud:gone")),
        )
        val withCookie = apk.copy(cookies = "sid=1")
        assertEquals(confirm(withCookie to CaptureRoute(error = RoutingError.ContextRequired)), plan(withCookie))
    }

    @Test fun thisPhoneByFingerprintDownloadsHere() {
        val here = state(rules = "apk=link:me")
        hereIn("/phone", plan(apk, state = here, phone = phone()))
        assertFalse((plan(zip, state = here, phone = phone()) as CapturePlan.Create).onThisPhone)
        assertTrue(plan(apk, state = state(rules = "apk=link:fp"), phone = phone()) is CapturePlan.Dispatch)
        // 要不要免打扰看当前主机；需要确认时仍预选这部手机。
        val suggested = CaptureRoute("link:me")
        assertEquals(confirm(apk to suggested), plan(apk, state = state(silent = false, rules = "apk=link:me"), phone = phone()))
        val declined = apk.copy(autoStart = false)
        assertEquals(confirm(declined to suggested), plan(declined, state = here, phone = phone()))
        // 目录引导只看实际要存到的那台。
        assertEquals(confirm(apk to suggested), plan(apk, state = here, phone = phone(guide = true)))
        hereIn("/phone", plan(apk, state = here, guide = true, phone = phone()))
    }

    @Test fun thisPhoneByCloudDeviceDownloadsHere() {
        hereIn("/phone", plan(apk, state = state(rules = "apk=cloud:phone"), phone = phone(accessKey = null)))
        assertTrue(plan(apk, state = state(rules = "apk=cloud:pc"), phone = phone()) is CapturePlan.Dispatch)
    }

    @Test fun plainAccessKeyDoesNotIdentifyThisPhone() {
        for (key in listOf(null, "", "me", "s3cret.me.mac", "fdl1.me", "fdl1..mac", "fdl1.me.", "fdl1.me.mac.x", "xfdl1.me.mac")) {
            assertEquals(key, null, ThisPhone.fingerprintOf(key))
            assertEquals(
                confirm(apk to CaptureRoute("link:me", RoutingError.TargetUnavailable)),
                plan(apk, state = state(rules = "apk=link:me"), phone = phone(key)),
            )
        }
    }

    @Test fun thisPhoneNotConnectedIsUnavailable() {
        for (target in listOf("link:me", "cloud:phone")) {
            assertEquals(
                confirm(apk to CaptureRoute(target, RoutingError.TargetUnavailable)),
                plan(apk, state = state(rules = "apk=$target"), phone = phone(connection = Connection.Stale)),
            )
        }
    }

    @Test fun requestWithLoginCanStayOnThisPhone() {
        val login = apk.copy(cookies = "sid=1", headers = mapOf("Authorization" to "Bearer x"))
        val here = state(rules = "apk=link:me")
        val plan = plan(login, state = here, phone = phone())
        hereIn("/phone", plan)
        val request = (plan as CapturePlan.Create).request
        assertEquals("sid=1" to mapOf("Authorization" to "Bearer x"), request.cookies to request.headers)
        assertEquals(listOf("link:me", null), CapturePlanner.ruleTargets(CaptureSource.Browser, listOf(login, zip), here))
        // 内容可能不完整时仍要确认。
        val damaged = login.copy(hasUnusableRoutingContext = true)
        assertEquals(confirm(damaged to CaptureRoute("link:me")), plan(damaged, state = here, phone = phone()))
    }

    @Test fun confirmationKeepsTheSuggestedDevice() {
        assertEquals(confirm(apk to CaptureRoute("cloud:pc")), plan(apk, state = state(silent = false)))
        val declined = apk.copy(autoStart = false)
        assertEquals(confirm(declined to CaptureRoute("cloud:pc")), plan(declined))
    }

    @Test fun severalLinksAreConfirmedAndGroupedByDevice() {
        val second = ExternalDownload("https://h.test/b.apk")
        assertEquals(
            CapturePlan.Confirm(
                listOf(CaptureGroup(listOf(apk, second), CaptureRoute("cloud:pc")), CaptureGroup(listOf(zip), CaptureRoute())),
            ),
            plan(apk, zip, second),
        )
    }

    @Test fun copiedLinkIgnoresDeviceRules() {
        assertTrue(plan(apk, source = CaptureSource.Tile) is CapturePlan.Create)
        assertEquals(confirm(apk to CaptureRoute()), plan(apk, source = CaptureSource.Tile, state = state(silent = false)))
    }

    @Test fun onlyACheckedDirectoryIsUsedSilently() {
        val fixed = apk.copy(saveDir = "/d/apps", autoStart = true)
        assertEquals("/d/apps", (plan(fixed, dir = SaveDirState.Ready) as CapturePlan.Create).request.saveDir)
        for (dir in listOf(SaveDirState.Confirm, SaveDirState.Unwritable)) {
            assertEquals(confirm(fixed to CaptureRoute()), plan(fixed, dir = dir))
        }
    }

    @Test fun unclearLinksAreNeverSentAutomatically() {
        val link = "fluxdown://download?url=https%3A%2F%2Fh.test%2F"
        for (data in listOf("${link}a%20b.zip", "${link}a+b.zip", "${link}a.zip&future=1", "${link}a.zip&filename=a&filename=b", "${link}a.zip&dir=/a&saveDir=/b")) {
            assertTrue(data, plan(ExternalIntake.fromView(data).single()) is CapturePlan.Confirm)
        }
        for (data in listOf("https://h.test/a b.zip", "ftp://h.test/a b.zip", "fluxdown://download?url=ftp%3A%2F%2Fh.test%2Fa%20b")) {
            assertTrue(data, plan(ExternalIntake.fromView(data).single()) is CapturePlan.Confirm)
        }
        assertTrue(plan(ExternalIntake.fromView("${link}a.zip").single()) is CapturePlan.Create)
        // 只影响自动处理：设备规则照常给出建议。
        assertEquals(confirm(apk.copy(incomplete = true) to CaptureRoute("cloud:pc")), plan(apk.copy(incomplete = true)))
    }

    @Test fun linksReadAgainFromTheTextShareOneConfirmation() {
        val links = listOf(apk, zip).map { it.copy(incomplete = true) }
        assertEquals(CapturePlan.Confirm(listOf(CaptureGroup(links, CaptureRoute()))), plan(*links.toTypedArray()))
    }

    @Test fun onlyTextThatNeedsEditingSkipsTheHost() {
        fun editOnly(data: String) = CapturePlanner.editOnly(ExternalIntake.fromView(data))
        val link = "fluxdown://download?url=https%3A%2F%2Fh.test%2F"
        for (data in listOf("${link}a%20b.apk", "${link}a.apk%0Ah.test%2Fb", "fluxdown://download?url=h.test%3A8080%2Fa", "https://h.test/a b.apk")) {
            assertEquals(data, CaptureRoute(), editOnly(data)?.groups?.single()?.route)
        }
        // 有完整链接的仍要等主机：可能自动处理，或给出设备建议。
        for (data in listOf("${link}a.apk", "${link}a.apk&future=1", "${link}a.apk%0Ahttps%3A%2F%2Fh.test%2Fb", "magnet:?xt=urn:btih:abc&dn=a b")) {
            assertEquals(data, null, editOnly(data))
        }
        assertEquals(null, CapturePlanner.editOnly(emptyList()))
    }

    @Test fun magnetAndEd2kLinksMayContainSpaces() {
        for (url in listOf("magnet:?xt=urn:btih:abc&dn=My File.mkv", "ed2k://|file|My File.iso|1|ABC|/")) {
            val envelope = "fluxdown://download?url=" + URLEncoder.encode(url, "UTF-8")
            for (data in listOf(url, envelope)) {
                assertEquals(url, (plan(ExternalIntake.fromView(data).single()) as CapturePlan.Create).request.url)
            }
            assertTrue(plan(ExternalIntake.fromView("$envelope&future=1").single()) is CapturePlan.Confirm)
        }
    }

    @Test fun folderGuideOnlyInterruptsDownloadsIntoTheDefaultDirectory() {
        assertEquals(confirm(zip to CaptureRoute()), plan(zip, guide = true))
        assertTrue(plan(apk, guide = true) is CapturePlan.Dispatch)
        val fixed = zip.copy(saveDir = "/d/apps", autoStart = true)
        assertTrue(plan(fixed, dir = SaveDirState.Ready, guide = true) is CapturePlan.Create)
    }

    @Test fun folderGuideIsNeededUntilADirectoryIsChosenOrSkipped() {
        val state = state()
        assertTrue(PublicDownloadGuide.isNeeded("/d/", done = false, state))
        assertFalse(PublicDownloadGuide.isNeeded("/d", done = true, state))
        assertFalse(PublicDownloadGuide.isNeeded("/app", done = false, state))
        assertFalse(PublicDownloadGuide.isNeeded(null, done = false, state))
        assertFalse(PublicDownloadGuide.isNeeded("/d", done = false, HostState()))
    }

    @Test fun nothingIsSentWhileTheHostIsNotLive() {
        assertEquals(confirm(zip to CaptureRoute()), plan(zip, state = state(connection = Connection.Stale)))
    }

    @Test fun silentTaskKeepsTheWholeRequest() {
        val download = zip.copy(
            fileName = "b.zip", cookies = "sid=1", referrer = "https://h.test/", headers = mapOf("X-T" to "1"), hlsHint = true,
        )
        val create = plan(download) as CapturePlan.Create
        assertEquals("daemon.task.create", create.method)
        val params = Json.parse(create.paramsJson())
        assertEquals(
            Json.parse(
                """{"url":"https://h.test/a.zip","fileName":"b.zip","saveDir":"/d","segments":0,
                    "queueId":"${create.request.queueId}","startPaused":false,"cookies":"sid=1",
                    "referrer":"https://h.test/","headers":{"X-T":"1"}}""",
            ),
            params["request"],
        )
        assertTrue(params.bool("hlsHint"))
        assertTrue(params.bool("nameIsHint"))
        assertFalse(params.bool("unattended"))
        assertEquals("/d", params.strOrNull("_offeredSaveDir"))
        // 提交表单换来的文件带着表单内容重新请求。
        val form = Json.parse((plan(zip.copy(form = "id=42")) as CapturePlan.Create).paramsJson())["request"]
        assertEquals("POST", form?.strOrNull("method"))
        assertEquals(Json.parse("""{"kind":"urlencoded","raw":"id=42"}"""), form?.get("body"))
        // 来源指定的目录不按分类改放。
        val fixed = plan(zip.copy(saveDir = "/d/apps", autoStart = true), dir = SaveDirState.Ready) as CapturePlan.Create
        assertEquals(null, Json.parse(fixed.paramsJson())["_offeredSaveDir"])
    }

    @Test fun requestsTheCoreNeverDeliveredCanBeSentAgain() {
        fun error(code: HostErrorCode, reason: String? = null, undelivered: Boolean) =
            HostException(code, reason, data = jsonObject("code" to code.wire, "dispatchNotDelivered" to undelivered))
        for (code in listOf(HostErrorCode.Unavailable, HostErrorCode.Timeout, HostErrorCode.Cancelled)) {
            assertFalse(code.wire, CaptureDelivery.isCreateUncertain(error(code, undelivered = true), remote = true))
            assertTrue(code.wire, CaptureDelivery.isCreateUncertain(error(code, undelivered = false), remote = true))
        }
        assertFalse(CaptureDelivery.isDispatchUncertain(error(HostErrorCode.Cancelled, undelivered = true)))
        assertTrue(CaptureDelivery.isDispatchUncertain(error(HostErrorCode.Cancelled, undelivered = false)))
    }

    @Test fun lostRepliesAreNotTreatedAsRejections() {
        fun error(code: HostErrorCode, reason: String? = null) = HostException(code, reason)
        assertTrue(CaptureDelivery.isDispatchUncertain(error(HostErrorCode.Unavailable, "dispatchDeliveryUncertain")))
        assertTrue(CaptureDelivery.isDispatchUncertain(error(HostErrorCode.Cancelled)))
        // 核心确认没有写出请求时给出的就是没有原因的 unavailable。
        assertFalse(CaptureDelivery.isDispatchUncertain(error(HostErrorCode.Unavailable)))
        assertFalse(CaptureDelivery.isDispatchUncertain(error(HostErrorCode.Conflict, "targetDeviceOffline")))

        assertTrue(CaptureDelivery.isCreateUncertain(error(HostErrorCode.Unavailable), remote = true))
        assertFalse(CaptureDelivery.isCreateUncertain(error(HostErrorCode.Unavailable), remote = false))
        assertFalse(CaptureDelivery.isCreateUncertain(error(HostErrorCode.Unavailable, "rpcRequestNotSubmitted"), remote = true))
        assertFalse(CaptureDelivery.isCreateUncertain(error(HostErrorCode.InvalidArgument), remote = true))
    }
}
