package com.fluxdown.app.feature.downloads

import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import com.fluxdown.fluxui.chrome.FluxTopStripHeight
import org.junit.Assert.assertEquals
import org.junit.Test

class FiltersOverlayGeometryTest {
    @Test
    fun fullyCollapsedFiltersPinFiveDpBelowTheToolbarAt49DpStatusInset() {
        assertCollapsedBounds(density = 1f, inset = 49, toolbarTop = 45, filterTop = 98)
        assertCollapsedBounds(density = 1.25f, inset = 61, toolbarTop = 56, filterTop = 122)
        assertCollapsedBounds(density = 2.625f, inset = 129, toolbarTop = 119, filterTop = 258)
        assertCollapsedBounds(density = 3.5f, inset = 172, toolbarTop = 158, filterTop = 344)
    }

    @Test
    fun statusInsetShorterThanToolbarOverlapClampsToolbarToViewportTop() {
        assertCollapsedBounds(density = 3.5f, inset = 0, toolbarTop = 0, filterTop = 186)
        assertCollapsedBounds(density = 3.5f, inset = 7, toolbarTop = 0, filterTop = 186)
    }

    @Test
    fun partialCollapseKeepsSlotUntilItCrossesTheInterpolatedPin() {
        val geometry = CompactHeaderGeometry(Density(2.625f), statusBarPx = 129)
        val collapse = 0.5f
        val abovePin = 188.25f
        val pin = 193.5f
        val belowPin = 198.75f

        assertEquals(129f, geometry.pinY(0f), 0f)
        assertEquals(pin, geometry.pinY(collapse), 0f)
        assertEquals(belowPin, geometry.filtersTopY(collapse, belowPin), 0f)
        assertEquals(pin, geometry.filtersTopY(collapse, pin), 0f)
        assertEquals(pin, geometry.filtersTopY(collapse, abovePin), 0f)
        assertEquals(0f, geometry.backdropAlpha(pin, belowPin), 0f)
        assertEquals(0f, geometry.backdropAlpha(pin, pin), 0f)
        assertEquals(0.25f, geometry.backdropAlpha(pin, abovePin), 0f)
    }

    @Test
    fun unpinnedFiltersFollowSlotEvenAfterToolbarFullyAppears() {
        val geometry = CompactHeaderGeometry(Density(2.625f), statusBarPx = 129)
        val slotY = 427f

        assertEquals(slotY, geometry.filtersTopY(0f, slotY), 0f)
        assertEquals(slotY, geometry.filtersTopY(1f, slotY), 0f)
        assertEquals(0f, geometry.backdropAlpha(geometry.pinY(1f), slotY), 0f)
    }

    private fun assertCollapsedBounds(density: Float, inset: Int, toolbarTop: Int, filterTop: Int) {
        with(Density(density)) {
            val geometry = CompactHeaderGeometry(this, inset)
            val actualToolbarTop = geometry.toolbarTopPadding.roundToPx()
            val toolbarBottom = actualToolbarTop + FluxTopStripHeight.roundToPx()
            val slotY = (toolbarBottom - 40.dp.roundToPx()).toFloat()
            val actualFilterTop = geometry.filtersTopY(1f, slotY)

            assertEquals(toolbarTop, actualToolbarTop)
            assertEquals(filterTop.toFloat(), actualFilterTop, 0f)
            assertEquals(5.dp.roundToPx().toFloat(), actualFilterTop - toolbarBottom, 0f)
            assertEquals(1f, geometry.backdropAlpha(geometry.pinY(1f), slotY), 0f)
        }
    }
}
