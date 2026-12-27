package com.fluxdown.core.capture

import com.fluxdown.core.json.Json
import com.fluxdown.core.json.bool
import com.fluxdown.core.json.get
import com.fluxdown.core.json.str
import java.io.ByteArrayInputStream
import java.util.Base64
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** `.torrent` 导入校验与 `daemon.task.create` 参数（同 iOS `torrentValidationAndCreateParams`）。 */
class TorrentFileTest {
    private val torrent = "d8:announce3:url4:infod6:lengthi1e4:name1:aee".toByteArray()

    @Test fun rejectsEmpty() {
        assertEquals(TorrentFile.Issue.Empty, TorrentFile.validate(ByteArray(0)))
    }

    @Test fun rejectsOversize() {
        assertEquals(TorrentFile.Issue.TooLarge, TorrentFile.validate(ByteArray(TorrentFile.MAX_BYTES + 1)))
        // 恰好等于上限不算超限（内容不合法才失败）
        assertEquals(TorrentFile.Issue.NotTorrent, TorrentFile.validate(ByteArray(TorrentFile.MAX_BYTES)))
    }

    @Test fun rejectsNonBencode() {
        assertEquals(TorrentFile.Issue.NotTorrent, TorrentFile.validate("<html>login</html>".toByteArray()))
        assertEquals(TorrentFile.Issue.NotTorrent, TorrentFile.validate("d8:announce3:foo".toByteArray()))
        assertEquals(TorrentFile.Issue.NotTorrent, TorrentFile.validate("x4:info".toByteArray()))
    }

    @Test fun readsOnlyWhatIsNeeded() {
        assertArrayEquals(torrent, TorrentFile.read(ByteArrayInputStream(torrent)))
        assertEquals(TorrentFile.Issue.Empty, TorrentFile.validate(TorrentFile.read(ByteArrayInputStream(ByteArray(0)))))

        val video = ByteArrayInputStream(ByteArray(1_000))
        assertEquals(TorrentFile.Issue.NotTorrent, TorrentFile.validate(TorrentFile.read(video)))
        assertEquals("读到首字节就停", 999, video.available())

        val huge = ByteArrayInputStream(ByteArray(TorrentFile.MAX_BYTES + 100) { 'd'.code.toByte() })
        assertEquals(TorrentFile.Issue.TooLarge, TorrentFile.validate(TorrentFile.read(huge)))
        assertEquals(99, huge.available())
    }

    @Test fun acceptsValidTorrent() {
        assertNull(TorrentFile.validate(torrent))
    }

    @Test fun fileNameMatchIgnoresCase() {
        assertTrue(TorrentFile.isTorrentFileName("Movie.TORRENT"))
        assertFalse(TorrentFile.isTorrentFileName("a.txt"))
    }

    @Test fun createParamsCarryBase64Torrent() {
        val json = Json.parse(TorrentFile.createParams(torrent, "/d", "later", true).toJson())
        val request = json["request"]
        assertEquals("", request.str("url"))
        assertEquals(Base64.getEncoder().encodeToString(torrent), request.str("torrentB64"))
        assertTrue(request.bool("startPaused", false))
        assertEquals("later", request.str("queueId"))
        assertEquals("/d", request.str("saveDir"))
        assertFalse(json.bool("unattended", true))
    }
}
