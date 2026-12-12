package com.fluxdown.app.ui

import com.fluxdown.core.model.Category
import com.fluxdown.core.model.Task
import com.fluxdown.core.model.TaskStatus
import com.fluxdown.fluxui.icons.FluxIcons
import org.junit.Assert.assertSame
import org.junit.Test

class TaskVisualsTest {
    @Test
    fun directoryOverridesMisleadingExtensionAndMagnetFallback() {
        val task = Task(
            taskId = "t", url = "magnet:?xt=urn:btih:1", originUrl = "", fileName = "Season.mkv", saveDir = "/d",
            status = TaskStatus.Completed, downloadedBytes = 1, totalBytes = 1,
        )
        val video = builtin("video")
        val directory = task.copy(isDirectory = true)
        assertSame(FluxIcons.Film, video.tileIcon(task))
        assertSame(FluxIcons.Folder, video.tileIcon(directory))
        assertSame(FluxIcons.Magnet, null.tileIcon(task.copy(fileName = "seed.torrent")))
        assertSame(FluxIcons.Folder, null.tileIcon(directory.copy(fileName = "seed.torrent")))
    }

    private fun builtin(type: String) = Category.BUILTIN.first { it.builtinType == type }

    @Test
    fun builtinCategoryTileFollowsEditedIcon() {
        val program = builtin("program")
        assertSame(FluxIcons.Cpu, program.tileIcon(bt = false))
        assertSame(FluxIcons.Box, program.copy(icon = "box").tileIcon(bt = false))
        assertSame(FluxIcons.Package, program.copy(icon = "package2").tileIcon(bt = true))
    }

    @Test
    fun customCategoryTileUsesFullIconSet() {
        val custom = Category("c1", "Games", "gamepad", listOf("iso"), position = 8)
        assertSame(FluxIcons.Gamepad, custom.tileIcon(bt = false))
        assertSame(FluxIcons.File, custom.copy(icon = "unknown").tileIcon(bt = false))
    }

    @Test
    fun btTaskKeepsMagnetOnlyForUncategorizedOrDefaultOther() {
        val other = builtin("other")
        val none: Category? = null
        assertSame(FluxIcons.Magnet, none.tileIcon(bt = true))
        assertSame(FluxIcons.File, none.tileIcon(bt = false))
        assertSame(FluxIcons.Magnet, other.tileIcon(bt = true))
        assertSame(FluxIcons.File, other.tileIcon(bt = false))
        assertSame(FluxIcons.Zap, other.copy(icon = "zap").tileIcon(bt = true))
    }
}
