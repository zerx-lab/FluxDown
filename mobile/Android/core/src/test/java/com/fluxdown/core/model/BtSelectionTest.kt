package com.fluxdown.core.model

import com.fluxdown.core.protocol.Json
import com.fluxdown.core.protocol.JsonValue
import com.fluxdown.core.protocol.get
import com.fluxdown.core.protocol.int
import com.fluxdown.core.protocol.intOrNull
import com.fluxdown.core.protocol.list
import com.fluxdown.core.protocol.long
import com.fluxdown.core.protocol.str
import com.fluxdown.core.protocol.strings
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BtSelectionTest {
    @Test
    fun sharedSelectionCasesPreserveIndicesHiddenSelectionsAndTotals() {
        val text = requireNotNull(javaClass.getResourceAsStream("/bt_selection_cases.json")).bufferedReader().use { it.readText() }
        val fixture = Json.parse(text)
        val files = fixture.list("files").map { BtFile(it.int("index"), it.str("path"), it.long("size")) }
        val tree = buildBtTree(files)
        val subtitle = Category("builtin_subtitle", "Subtitles", "fileText", listOf("srt", "ass"), position = 8)
        val categoryIndex = CategoryIndex(Category.BUILTIN + subtitle)
        val categoryIds = files.associate { it.index to categoryIndex.categoryOfFileName(it.baseName())?.id }
        fun indices(value: JsonValue?, key: String): List<Int> = value.list(key).map { requireNotNull(it.intOrNull) }
        for (case in fixture.list("cases")) {
            val category = case.str("category", "all")
            val filter = BtFileFilter(
                query = case.str("query"),
                categoryIds = if (category == "all") emptySet() else setOf("builtin_$category"),
                extension = case.str("extension"),
            )
            val matching = if (filter.isActive) files.filter { filter.matches(it, categoryIds[it.index]) } else files
            val sort = case["sort"]
            val column = if (sort.str("column") == "size") BtSortColumn.Size else BtSortColumn.Name
            val direction = BtSortDirection.entries.first { it.name.equals(sort.str("direction", "original"), ignoreCase = true) }
            val visibleTree = if (filter.isActive) buildBtTree(matching) else tree
            val collapsed = if (filter.isActive) emptySet() else case.strings("collapsed").toSet()
            val rows = btVisibleRows(visibleTree, collapsed, column, direction)
            val selected = indices(case, "selected").toSet()
            val name = case.str("name")
            assertEquals(name, indices(case, "expectedMatching"), matching.map { it.index })
            assertEquals(name, indices(case, "expectedVisible"), rows.filterIsInstance<BtFileNode>().map { it.file.index })
            assertEquals(name, case.int("expectedCount"), btSelectionOutcome(selected, "/host/files", "", "")?.indices?.size ?: 0)
            assertEquals(name, case.long("expectedSize"), btSelectedBytes(files, selected))
        }
    }

    @Test
    fun byteTotalsSaturateInEveryDirectoryAndTheFullSelection() {
        val files = listOf(
            BtFile(17, "Huge/Nested/a.mkv", Long.MAX_VALUE),
            BtFile(42, "Huge/Nested/b.mkv", Long.MAX_VALUE),
            BtFile(2, "Small/c.mkv", 1),
        )
        val tree = buildBtTree(files)
        val huge = tree.children.filterIsInstance<BtFolderNode>().first { it.name == "Huge" }
        val nested = huge.children.filterIsInstance<BtFolderNode>().single()
        assertEquals(Long.MAX_VALUE, tree.size)
        assertEquals(Long.MAX_VALUE, huge.size)
        assertEquals(Long.MAX_VALUE, nested.size)
        assertEquals(Long.MAX_VALUE, btSelectedBytes(files, setOf(17, 42)))
        assertEquals(Long.MAX_VALUE, btSelectedBytes(files, setOf(17, 42, 2)))
        val rows = btVisibleRows(tree, emptySet(), BtSortColumn.Size, BtSortDirection.Descending)
        assertEquals(listOf(17, 42, 2), rows.filterIsInstance<BtFileNode>().map { it.file.index })
    }

    @Test
    fun negativeSizesCountAsZeroInTotalsAndStableSizeSorting() {
        val files = listOf(
            BtFile(17, "Pack/zero.mkv", 0),
            BtFile(42, "Pack/negative.mkv", Long.MIN_VALUE),
            BtFile(2, "Pack/positive.mkv", 7),
            BtFile(9, "Negative/only.mkv", -1),
        )
        val tree = buildBtTree(files)
        val all = files.map { it.index }.toSet()
        assertEquals(7L, tree.size)
        assertEquals(7L, tree.children.filterIsInstance<BtFolderNode>().first { it.name == "Pack" }.size)
        assertEquals(0L, tree.children.filterIsInstance<BtFolderNode>().first { it.name == "Negative" }.size)
        assertEquals(7L, btSelectedBytes(files, all))
        assertEquals(0L, btSelectedBytes(files, setOf(42, 9)))
        val rows = btVisibleRows(tree, emptySet(), BtSortColumn.Size, BtSortDirection.Ascending)
        assertEquals(listOf(9, 17, 42, 2), rows.filterIsInstance<BtFileNode>().map { it.file.index })
    }

    @Test
    fun filteredFolderSelectionSpansMatchesOnlyAndRestoresCollapsedDescendants() {
        val files = listOf(BtFile(17, "Pack/video.MKV", 4_000_000_000L), BtFile(42, "Pack/Subs/中文  字幕.SRT", 30), BtFile(2, "Other/a.txt", 9))
        val filter = BtFileFilter(query = " pack ", categoryIds = setOf("film"), extension = ".MKV", minimumSize = 100L)
        val matching = files.filter { filter.matches(it, if (it.index == 17) "film" else "other") }
        val pack = btVisibleRows(buildBtTree(matching), emptySet()).filterIsInstance<BtFolderNode>().single()
        val selected = mutableSetOf(42)
        assertEquals(BtFolderSelection.Off, btFolderSelection(pack, selected))
        selected.addAll(pack.indices)
        assertEquals(BtFolderSelection.On, btFolderSelection(pack, selected))
        assertEquals(4_000_000_030L, btSelectedBytes(files, selected))
        selected.removeAll(pack.indices)
        assertEquals(setOf(42), selected)

        val collapsedRows = btVisibleRows(buildBtTree(files), setOf("Pack"))
        val fullFolder = collapsedRows.filterIsInstance<BtFolderNode>().first { it.name == "Pack" }
        assertEquals(listOf(2), collapsedRows.filterIsInstance<BtFileNode>().map { it.file.index })
        assertEquals(BtFolderSelection.Mixed, btFolderSelection(fullFolder, selected))
        selected.addAll(fullFolder.indices)
        assertEquals(setOf(17, 42), selected)
        assertEquals(BtFolderSelection.On, btFolderSelection(fullFolder, selected))
    }

    @Test
    fun siblingSortTiesRemainStableAndOriginalRestoresInsertionOrder() {
        val files = listOf(BtFile(91, "b.MKV", 50), BtFile(7, "a.mkv", 50), BtFile(28, "A.MKV", 50))
        val tree = buildBtTree(files)
        fun order(column: BtSortColumn, direction: BtSortDirection) = btVisibleRows(tree, emptySet(), column, direction).filterIsInstance<BtFileNode>().map { it.file.index }
        assertEquals(listOf(7, 28, 91), order(BtSortColumn.Name, BtSortDirection.Ascending))
        assertEquals(listOf(91, 7, 28), order(BtSortColumn.Name, BtSortDirection.Descending))
        assertEquals(listOf(91, 7, 28), order(BtSortColumn.Size, BtSortDirection.Descending))
        assertEquals(listOf(91, 7, 28), order(BtSortColumn.Name, BtSortDirection.Original))
    }

    @Test
    fun hostDirectoryAndCustomNameSurviveConfirmation() {
        val windows = "D:\\下载 2024\\  深层\\视频"
        val unc = "\\\\nas\\share\\中文  😀"
        assertEquals(SelectionOutcome.Bt(listOf(7, 91), windows, "New"), btSelectionOutcome(setOf(91, 7), " $windows ", "Old", " New "))
        assertEquals(unc, btSelectionOutcome(setOf(7), unc, "Same", " Same ")?.saveDir)
        assertNull(btSelectionOutcome(setOf(7), unc, "Same", " Same ")?.customName)
        assertNull(btSelectionOutcome(emptySet(), windows, "Old", "New"))
        assertEquals(SelectionOutcome.Bt(listOf(7)), btSelectionOutcome(setOf(7), "  ", "Old", "Old"))
    }

    @Test
    fun downloadedTorrentEligibilityUsesRealOutputFactNotTheProtocol() {
        val task = Task("seed", "https://host/download", "", "movie.ToRrEnT", "/host/files", TaskStatus.Completed, 100, 100)
        assertTrue(task.canCreateFromTorrent)
        assertFalse(task.copy(isDirectory = true).canCreateFromTorrent)
        assertFalse(task.copy(fileMissing = true).canCreateFromTorrent)
        assertFalse(task.copy(status = TaskStatus.Downloading).canCreateFromTorrent)
        assertFalse(task.copy(fileName = "movie.torrent.zip").canCreateFromTorrent)
        assertFalse(task.copy(url = "MAGNET:?xt=x").canCreateFromTorrent)
        assertFalse(task.copy(url = "TORRENT-FILE://x").canCreateFromTorrent)
        assertFalse(task.isDirectory)
        assertFalse(task.copy(url = "magnet:?xt=x", fileName = "Movies").isDirectory)
    }
}
