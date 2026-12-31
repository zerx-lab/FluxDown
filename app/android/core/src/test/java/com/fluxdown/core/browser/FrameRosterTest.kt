package com.fluxdown.core.browser

import org.junit.Assert.assertEquals
import org.junit.Test

/** 换页时只丢旧文档的框架。 */
class FrameRosterTest {
    private val frames = FrameRoster<String, String>(max = 3)

    private fun add(vararg names: String) = names.forEach { frames[it] = it }

    @Test fun framesOfTheNewDocumentSurviveHoweverEarlyTheySayHello() {
        add("old", "child")
        frames.expecting()
        add("new")
        assertEquals(listOf("old", "child"), frames.arrived())
        add("late")
        // 同一次跳转重复报告换页。
        assertEquals(emptyList<String>(), frames.arrived())
        assertEquals(listOf("new", "late"), frames.values)
    }

    @Test fun aNavigationThatNeverArrivesKeepsTheCurrentDocument() {
        add("page")
        frames.expecting()
        assertEquals("page", frames["page"])
        frames.expecting()
        add("next")
        assertEquals(listOf("page"), frames.arrived())
    }

    @Test fun boundedByTheLatestHandshakes() {
        add("a", "b", "c", "a", "d")
        assertEquals(listOf("c", "a", "d"), frames.values)
        assertEquals(listOf("c", "a", "d"), frames.clear())
    }
}
