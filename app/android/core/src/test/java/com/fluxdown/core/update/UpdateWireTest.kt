package com.fluxdown.core.update

import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.get
import com.fluxdown.core.json.longOrNull
import com.fluxdown.core.json.stringOrNull
import org.junit.Assert.assertEquals
import org.junit.Test

class UpdateWireTest {
    @Test fun usesProtocolSpelling() {
        val wire = AppUpdateStatus(
            phase = UpdatePhase.UpToDate,
            channel = "stable",
            manualReason = UpdateManualReason.ReadOnlyLocation,
            assetSize = 5_000_000_000,
            notes = listOf(ReleaseNote("2.0.0", "2026-12-01", "text")),
            failure = UpdateFailure.ElevationCancelled,
        ).toWire(channel = "frontier", installerClosed = false)

        assertEquals("upToDate", wire["phase"].stringOrNull)
        assertEquals("readOnlyLocation", wire["manualReason"].stringOrNull)
        assertEquals("elevationCancelled", wire["failure"].stringOrNull)
        assertEquals("frontier", wire["channel"].stringOrNull)
        assertEquals(5_000_000_000, wire["assetSize"].longOrNull)
        assertEquals("2026-12-01", wire["notes"][0]["publishedAt"].stringOrNull)
    }

    @Test fun absentReasonsAreNull() {
        val wire = AppUpdateStatus().toWire(channel = "stable", installerClosed = false)
        assertEquals(JsonValue.Null, wire["manualReason"])
        assertEquals(JsonValue.Null, wire["failure"])
    }
}
