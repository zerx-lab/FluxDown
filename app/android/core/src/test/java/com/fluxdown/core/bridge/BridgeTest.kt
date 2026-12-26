package com.fluxdown.core.bridge

import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.i18n.LocaleTags
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.get
import com.fluxdown.core.json.jsonObject
import com.fluxdown.core.json.stringOrNull
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.FileNotFoundException
import java.io.IOException

/** 与界面之间的错误编码、参数读取与语言标签。 */
class BridgeTest {
    private fun codeOf(block: () -> Unit): String = try {
        block()
        "none"
    } catch (e: BridgeException) {
        e.code
    }

    private fun encoded(error: Throwable) = Json.parse(BridgeErrors.failure(error) { "空间不足" }.toWire().toJson())

    @Test fun hostFailuresCarryProtocolData() {
        val error = HostException(HostErrorCode.Conflict, reason = "configRevisionConflict", retryable = true, message = "说 \"不\"\n")
        assertEquals(
            jsonObject(
                "code" to "conflict",
                "message" to "说 \"不\"\n",
                "data" to mapOf("reason" to "configRevisionConflict", "retryable" to true),
            ),
            encoded(error),
        )
    }

    @Test fun aClosedSessionSaysNothingWasSent() {
        val encoded = encoded(HostException.sessionClosed())
        assertEquals(
            jsonObject("code" to "unavailable", "retryable" to true, "dispatchNotDelivered" to true),
            encoded["data"],
        )
    }

    @Test fun shellFailuresHaveACodeButNoData() {
        val encoded = encoded(BridgeException.cancelled())
        assertEquals(jsonObject("code" to "cancelled", "message" to "cancelled"), encoded)
        assertNull(encoded["data"])
        assertEquals("notFound", BridgeErrors.code(FileNotFoundException("x")))
        assertEquals("ioError", BridgeErrors.code(IOException("x")))
        assertEquals("permissionDenied", BridgeErrors.code(SecurityException("x")))
        assertEquals("internal", BridgeErrors.code(IllegalStateException()))
    }

    @Test fun textIsSentOnlyWhenTheShellKnowsMoreThanTheCode() {
        val cause = IOException("read failed: EIO (I/O error)")
        assertEquals(
            jsonObject("code" to "ioError", "message" to "cannot read: read failed: EIO (I/O error)", "text" to "无法读取“a.txt”。"),
            encoded(BridgeException("ioError", "cannot read", "无法读取“a.txt”。", cause)),
        )
        // 系统原文只留在 message 里。
        assertEquals(jsonObject("code" to "ioError", "message" to "read failed: EIO (I/O error)"), encoded(cause))
        // 包装异常会把内层的文字再说一遍。
        assertEquals("java.io.IOException: read failed: EIO (I/O error)", BridgeErrors.describe(IllegalStateException(cause)))
    }

    @Test fun fullStorageIsNamedWhateverWrapsIt() {
        val full = IOException("write failed: ENOSPC (No space left on device)")
        assertEquals("空间不足", encoded(full)["text"].stringOrNull)
        assertEquals("ioError", encoded(full)["code"].stringOrNull)
        val wrapped = encoded(BridgeException("ioError", "cannot save", "无法保存“a.zip”。", IOException("copy", full)))
        assertEquals("空间不足", wrapped["text"].stringOrNull)
        assertEquals("cannot save: copy: write failed: ENOSPC (No space left on device)", wrapped["message"].stringOrNull)
        // 主机说的是它自己的磁盘，不能说成这台手机。
        val remote = encoded(HostException(HostErrorCode.Internal, message = "write failed: ENOSPC", cause = full))
        assertNull(remote["text"])
    }

    @Test fun argumentsAreCheckedBeforeUse() {
        val args = CallArgs(mapOf("id" to "a", "on" to true, "tag" to null, "tokens" to listOf("x", 1)))
        assertEquals("a", args.string("id"))
        assertNull(args.stringOrNull("tag"))
        assertTrue("tag" in args)
        assertFalse("name" in args)
        assertEquals("invalidArgument", codeOf { args.string("tag") })
        assertEquals("invalidArgument", codeOf { args.string("on") })
        assertEquals("invalidArgument", codeOf { args.strings("tokens") })
        assertEquals("invalidArgument", codeOf { CallArgs(listOf(1)) })
    }

    @Test fun numbersArriveInAnyWidth() {
        val args = CallArgs(mapOf("int" to 5, "double" to 6_000_000_000.0, "none" to null, "text" to "5"))
        assertEquals(5L, args.longOrNull("int"))
        assertEquals(6_000_000_000L, args.longOrNull("double"))
        assertNull(args.longOrNull("none"))
        assertNull(args.longOrNull("missing"))
        assertEquals("invalidArgument", codeOf { args.longOrNull("text") })
    }

    @Test fun nestedParametersKeepTheirJsonTypes() {
        val args = CallArgs(mapOf("params" to mapOf("n" to 1.0, "big" to 9_007_199_254_740_991L, "list" to listOf(true, null, "x"))))
        assertEquals("""{"n":1,"big":9007199254740991,"list":[true,null,"x"]}""", args.json("params"))
        assertNull(CallArgs(null).json("params"))
    }

    @Test fun systemLocalesMapToPackagedLanguages() {
        val expected = mapOf(
            "zh-Hant" to "zh-TW", "zh-HK" to "zh-TW", "zh-Hant-MO" to "zh-TW", "zh-Hans-CN" to "zh", "zh" to "zh",
            "pt-PT" to "pt-BR", "en-GB" to "en", "in-ID" to "id", "" to null, "und" to null,
        )
        assertEquals(expected, expected.mapValues { LocaleTags.fromSystem(it.key) })
        for (tag in listOf("zh-TW", "zh", "pt-BR", "de")) assertEquals(tag, LocaleTags.fromSystem(LocaleTags.toSystem(tag)))
    }
}
