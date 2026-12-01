package com.fluxdown.fluxui.theme

import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Test

class FluxWindowClassTest {
    @Test
    fun aSmallWindowKeepsTheFullWidthForOnePane() {
        assertEquals(FluxWindowClass.Compact, FluxWindowClass.forWidth(320.dp))
        assertEquals(FluxWindowClass.Compact, FluxWindowClass.forWidth(703.dp))
    }

    @Test
    fun landscapePhoneDoesNotReserveBothRailAndDetailPane() {
        assertEquals(FluxWindowClass.Medium, FluxWindowClass.forWidth(704.dp))
        assertEquals(FluxWindowClass.Medium, FluxWindowClass.forWidth(900.dp))
        assertEquals(FluxWindowClass.Medium, FluxWindowClass.forWidth(1091.dp))
    }

    @Test
    fun threePanesFitOnceTheRailAndDetailLeave360DpForTheList() {
        val width = 1092.dp
        val window = FluxWindowClass.forWidth(width)
        assertEquals(FluxWindowClass.Expanded, window)
        assertEquals(360.dp, width - FluxRailWidth - window.detailPaneWidth)
    }
}
