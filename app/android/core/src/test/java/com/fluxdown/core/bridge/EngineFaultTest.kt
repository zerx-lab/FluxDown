package com.fluxdown.core.bridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class EngineFaultTest {
    @Test
    fun onlyAStoppedEngineNeedsReloading() {
        assertTrue(EngineFault.isFatal("the app was stopped: node limit exceeded"))
        assertTrue(EngineFault.isFatal("InternalError: Out of memory"))
        assertFalse(EngineFault.isFatal("TypeError: cannot read property 'id' of undefined\n    at row (bundle.js:1)"))
        assertFalse(EngineFault.isFatal("InternalError: interrupted"))
    }

    @Test
    fun summaryLeavesOutTheStack() {
        assertEquals("TypeError: x", EngineFault.summary("TypeError: x\n    at secret (bundle.js:1)"))
        assertTrue(EngineFault.summary("x".repeat(10_000)).length <= 200)
    }

    @Test
    fun repeatedStopsLeaveTheDecisionToTheUser() {
        val budget = ReloadBudget()
        assertTrue(budget.allows(0))
        assertTrue(budget.allows(1_000))
        assertFalse(budget.allows(2_000))
        // 过了一段时间的停机按新的一次处理。
        assertTrue(budget.allows(61_500))
    }
}
