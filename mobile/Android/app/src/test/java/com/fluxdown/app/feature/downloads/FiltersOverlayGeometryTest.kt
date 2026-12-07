package com.fluxdown.app.feature.downloads

import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class FiltersOverlayGeometryTest {
    @Test
    fun pinnedAndCollapsedCoversFromTopOfScreenAcrossStatusBarHeightsAndDensities() {
        val statusBarsDp = listOf(0, 24, 36, 48, 49, 54, 60)
        val densities = listOf(1.25f, 2.625f, 3.0f, 3.5f)

        for (density in densities) {
            with(Density(density)) {
                val insetPx = 54.dp.toPx()
                val fadePx = 8.dp.toPx()
                val contentHeight = 96.dp.toPx()
                for (statusBarDp in statusBarsDp) {
                    val topPx = statusBarDp.dp.toPx()
                    val expectedPin = topPx + insetPx
                    val geometry = filtersOverlayGeometry(
                        topPx = topPx,
                        insetPx = insetPx,
                        collapse = 1f,
                        slotY = expectedPin - fadePx - 40f,
                        fadePx = fadePx,
                        contentHeight = contentHeight,
                    )
                    assertEquals(expectedPin, geometry.pin, 1e-4f)
                    assertEquals(expectedPin, geometry.translationY, 1e-4f)
                    assertEquals(1f, geometry.stuckAlpha, 1e-6f)

                    val screenBackdropTop = geometry.translationY + geometry.backdropTop
                    val screenBackdropBottom = screenBackdropTop + geometry.backdropHeight
                    assertEquals(0f, screenBackdropTop, 1e-4f)
                    assertTrue(
                        "statusBarDp=$statusBarDp density=$density backdropTop=$screenBackdropTop topPx=$topPx",
                        screenBackdropTop <= topPx,
                    )
                    assertEquals(geometry.translationY + contentHeight, screenBackdropBottom, 1e-3f)
                }
            }
        }
    }

    @Test
    fun fadeInTransitionAndPartialCollapseKeepBackdropAnchoredAtTopOfScreen() {
        with(Density(3.0f)) {
            val topPx = 48.dp.toPx()
            val insetPx = 54.dp.toPx()
            val fadePx = 8.dp.toPx()
            val contentHeight = 84.dp.toPx()
            val collapse = 0.5f
            val expectedPin = topPx + insetPx * collapse
            val slotY = expectedPin - fadePx * 0.4f

            val geometry = filtersOverlayGeometry(
                topPx = topPx,
                insetPx = insetPx,
                collapse = collapse,
                slotY = slotY,
                fadePx = fadePx,
                contentHeight = contentHeight,
            )

            assertEquals(expectedPin, geometry.pin, 1e-4f)
            assertEquals(expectedPin, geometry.translationY, 1e-4f)
            assertTrue(geometry.stuckAlpha > 0f && geometry.stuckAlpha < 1f)
            assertEquals(0.4f, geometry.stuckAlpha, 1e-4f)
            assertEquals(0f, geometry.translationY + geometry.backdropTop, 1e-4f)
            assertEquals(
                geometry.translationY + contentHeight,
                geometry.translationY + geometry.backdropTop + geometry.backdropHeight,
                1e-3f,
            )
        }
    }

    @Test
    fun atRestAndUnpinnedFollowsSlotWithZeroAlpha() {
        with(Density(2.625f)) {
            val topPx = 49.dp.toPx()
            val insetPx = 54.dp.toPx()
            val fadePx = 8.dp.toPx()
            val contentHeight = 96.dp.toPx()
            val slotY = topPx + insetPx + 180.dp.toPx()

            val geometry = filtersOverlayGeometry(
                topPx = topPx,
                insetPx = insetPx,
                collapse = 0f,
                slotY = slotY,
                fadePx = fadePx,
                contentHeight = contentHeight,
            )

            assertEquals(topPx, geometry.pin, 1e-4f)
            assertEquals(slotY, geometry.translationY, 1e-4f)
            assertEquals(0f, geometry.stuckAlpha, 1e-6f)
        }
    }

    @Test
    fun emptyFilterBlockStillSpansTopOfScreenToPinLineWhenPinned() {
        with(Density(3.5f)) {
            val topPx = 48.dp.toPx()
            val insetPx = 54.dp.toPx()
            val fadePx = 8.dp.toPx()
            val expectedPin = topPx + insetPx

            val geometry = filtersOverlayGeometry(
                topPx = topPx,
                insetPx = insetPx,
                collapse = 1f,
                slotY = -1e6f,
                fadePx = fadePx,
                contentHeight = 0f,
            )

            assertEquals(expectedPin, geometry.translationY, 1e-4f)
            assertEquals(1f, geometry.stuckAlpha, 1e-6f)
            assertEquals(-expectedPin, geometry.backdropTop, 1e-4f)
            assertEquals(expectedPin, geometry.backdropHeight, 1e-4f)
            val screenBackdropTop = geometry.translationY + geometry.backdropTop
            val screenBackdropBottom = screenBackdropTop + geometry.backdropHeight
            assertEquals(0f, screenBackdropTop, 1e-4f)
            assertEquals(expectedPin, screenBackdropBottom, 1e-4f)
        }
    }

    @Test
    fun zeroFadeThresholdSwitchesImmediatelyAtPinLine() {
        val pinned = filtersOverlayGeometry(
            topPx = 100f,
            insetPx = 150f,
            collapse = 1f,
            slotY = 249f,
            fadePx = 0f,
            contentHeight = 200f,
        )
        assertEquals(1f, pinned.stuckAlpha, 1e-6f)
        assertEquals(0f, pinned.translationY + pinned.backdropTop, 1e-4f)

        val unpinned = filtersOverlayGeometry(
            topPx = 100f,
            insetPx = 150f,
            collapse = 1f,
            slotY = 250f,
            fadePx = 0f,
            contentHeight = 200f,
        )
        assertEquals(0f, unpinned.stuckAlpha, 1e-6f)
    }
}
