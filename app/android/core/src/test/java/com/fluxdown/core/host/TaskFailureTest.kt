package com.fluxdown.core.host

import com.fluxdown.core.json.Json
import com.fluxdown.core.json.arrayOrNull
import com.fluxdown.core.json.intOrNull
import com.fluxdown.core.json.get
import com.fluxdown.core.json.str
import com.fluxdown.core.json.strOrNull
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/** 失败归类；用例与界面、iOS 共用 `app/src/features/task/__tests__/failure-cases.json`。 */
class TaskFailureTest {
    @Test fun classifiesLikeTheInterface() {
        val cases = Json.parse(File(System.getProperty("fluxdown.failureCases")!!).readText()).arrayOrNull.orEmpty()
        assertTrue(cases.isNotEmpty())
        val expected = cases.map { Triple(it.str("message"), it.strOrNull("key") ?: it.strOrNull("text"), it["status"].intOrNull) }
        val actual = expected.map { (message) ->
            when (val failure = TaskFailure.of(message)) {
                is TaskFailure.Known -> Triple(message, failure.reason.key, failure.status)
                is TaskFailure.PluginWords -> Triple(message, failure.text, null)
            }
        }
        assertEquals(expected.joinToString("\n"), actual.joinToString("\n"))
    }

    @Test fun aPluginWithoutWordsIsUnknown() {
        assertEquals(TaskFailure.Known(FailureReason.Unknown), TaskFailure.of("[插件] "))
    }
}
