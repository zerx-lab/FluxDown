package com.fluxdown.bridge

import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostEvent
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSignal
import com.fluxdown.core.host.SelectionRequest
import com.fluxdown.core.json.strOrNull
import kotlinx.coroutines.CancellationException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/** 生成的类型与 `:core` 模型的换算。 */
class MappingTest {
    @Test
    fun everyErrorCodeMapsToItsNamesake() {
        for (dto in ErrorCodeDto.entries) {
            val code = FluxException.Rpc(dto, null, false, "", null).toHost().code
            assertEquals(dto.name.replace("_", ""), code.name.uppercase())
        }
    }

    /** 界面靠 `data` 里的字段指出哪一项不对、请求有没有发出。 */
    @Test
    fun invokeFailureKeepsTheProtocolData() {
        val data = """{"code":"conflict","reason":"revisionConflict","retryable":true,"field":"url","dispatchNotDelivered":true}"""
        val error = InvokeException.Failed(ErrorCodeDto.CONFLICT, "stale revision", data).toHost()
        assertEquals(HostErrorCode.Conflict, error.code)
        assertEquals("revisionConflict", error.reason)
        assertEquals("stale revision", error.message)
        assertTrue(error.retryable)
        assertEquals("url", error.data.strOrNull("field"))
        assertEquals(data, error.data?.toJson())
    }

    /** 取消是 IllegalStateException 的子类，不能被当成会话已关闭。 */
    @Test
    fun releasedObjectMeansClosedWhileCancellationPassesThrough() {
        for (cause in listOf(IllegalStateException("destroyed"), FluxException.Closed())) {
            val error = assertThrows(HostException::class.java) { guarded { throw cause } }
            assertEquals(HostErrorCode.Unavailable, error.code)
            assertTrue(error.retryable)
            assertNull(error.data)
        }
        assertThrows(CancellationException::class.java) { guarded { throw CancellationException("gone") } }
    }

    /** 插件类选择没有界面可答，外壳据此不发通知。 */
    @Test
    fun selectionsWithoutAnInterfaceAreToldApart() {
        assertEquals(SelectionRequest.Kind.Plugin, kindOf(SelectionKindDto.Variant(emptyList())))
        assertEquals(SelectionRequest.Kind.Plugin, kindOf(SelectionKindDto.Plugin("site", "https://e.com", emptyList())))
        assertEquals(SelectionRequest.Kind.Other, kindOf(SelectionKindDto.Hls(emptyList())))
        assertEquals(SelectionRequest.Kind.Other, kindOf(SelectionKindDto.Bt(emptyList(), "/dl")))
        assertEquals(
            SelectionRequest.Kind.FileExists,
            kindOf(SelectionKindDto.FileExists("a.bin", "/dl", null, null, null, "a (1).bin", emptyList())),
        )
    }

    private fun kindOf(kind: SelectionKindDto): SelectionRequest.Kind {
        val request = SelectionRequestDto("request", "task", kind, SelectionOutcomeDto.Cancelled, 0)
        val signal = HostSignalDto.Event(HostEventDto.SelectionPending(request)).toCore() as HostSignal.Event
        return (signal.event as HostEvent.SelectionPending).request.kind
    }
}
