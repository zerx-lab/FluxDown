package com.fluxdown.core.export

import com.fluxdown.core.files.DocumentPaths
import java.io.File
import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

/** 任何时刻至少留有一份完整的文件。 */
class ExportSafetyTest {
    @get:Rule val folder = TemporaryFolder()

    private val target = "content://doc/a"
    private val copying =
        ExportLedger().enqueue(ExportEntry("a", "a.zip", "/dl/a.zip", "content://tree/1", move = true)).start("a", 10)
    private val done = copying.finish("a", target)["a"]!!

    private fun mayDelete(
        entry: ExportEntry? = done,
        authority: String? = DocumentPaths.EXTERNAL_STORAGE,
        sizeVerified: Boolean = true,
        recorded: Boolean = true,
    ) = ExportSafety.mayDeleteSource(entry, target, authority, sizeVerified, recorded)

    @Test fun movingToDeviceStorageDeletesTheOriginal() = assertTrue(mayDelete())

    @Test fun cloudFoldersKeepTheOriginal() {
        // 缓存文件的大小核对也会通过。
        for (authority in listOf("org.nextcloud.documents", DocumentPaths.DOWNLOADS, null)) {
            assertFalse("$authority", mayDelete(authority = authority))
        }
    }

    @Test fun unverifiedCopiedOrSharedFilesKeepTheOriginal() {
        assertFalse(mayDelete(sizeVerified = false))
        assertFalse(mayDelete(done.copy(move = false)))
        assertFalse(mayDelete(done.copy(shared = true)))
    }

    @Test fun cancelledExportKeepsTheOriginal() {
        // 收尾时被取消：条目已是失败或已移除，完成不再生效。
        assertFalse(mayDelete(copying.fail("a", "cancelled", ExportFailureReason.Other).finish("a", target)["a"]))
        assertFalse(mayDelete(null))
        assertFalse(mayDelete(done.copy(target = "content://doc/other")))
    }

    @Test fun failedLedgerWriteKeepsTheOriginal() {
        val path = File(folder.root, "ledger.json")
        val file = ExportLedgerFile(path)
        assertNull(file.read())
        file.save(copying.encode())
        // 新内容写不进去：报告失败，磁盘上仍是旧台账。
        File(folder.root, "ledger.json.new").mkdir()
        val recorded = try {
            file.save(copying.finish("a", target).encode())
            true
        } catch (_: IOException) {
            false
        }
        assertFalse(mayDelete(recorded = recorded))
        assertEquals(copying, ExportLedger.decode(file.read()))
    }

    @Test fun ledgerThatCannotBeReplacedIsAnError() {
        val path = File(folder.root, "ledger.json").apply { mkdir() }
        File(path, "blocker").writeText("x")
        assertThrows(IOException::class.java) { ExportLedgerFile(path).save("{}") }
    }

    @Test fun restartDeletesOnlyFilesThatStillHaveTheTemporaryName() {
        val temporary = ExportSafety.temporaryName("a")
        // 旧台账仍把它记为半成品，但来源改名后地址不变，它已经是成品。
        val stale = ExportLedger.decode(copying.partial("a", target).encode()).recover()["a"]!!
        assertEquals(target, stale.partial)
        assertFalse(ExportSafety.isPartial("a", stale.name, unfinished = false))
        assertTrue(ExportSafety.isPartial("a", temporary, unfinished = false))
        assertTrue(ExportSafety.isPartial("a", temporary.replace(".part", " (1).part"), unfinished = false))
        // 不支持改名的来源一开始就用正式名，只有本进程知道它没写完。
        assertTrue(ExportSafety.isPartial("a", stale.name, unfinished = true))
    }
}
