package com.fluxdown.app.ui

import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.stringResource
import com.fluxdown.app.R
import com.fluxdown.core.model.Category
import com.fluxdown.core.model.Queue
import com.fluxdown.core.model.Task
import com.fluxdown.core.model.TaskProtocol
import com.fluxdown.core.model.TaskStatus
import com.fluxdown.fluxui.data.RingKind
import com.fluxdown.fluxui.data.fileTileIcon
import com.fluxdown.fluxui.icons.FluxIcons
import com.fluxdown.fluxui.theme.FileCategory

/**
 * 跨特性共享的任务视觉映射（列表行、详情英雄头、搜索结果、选择请求里的任务行同一套规则）。
 */

/** 分类 → 色点槽位。自定义分类统一用 Ebook 色（青），其余按内置类型。 */
fun Category?.fileCategory(): FileCategory = when (this?.builtinType) {
    "video" -> FileCategory.Video
    "audio" -> FileCategory.Audio
    "document" -> FileCategory.Document
    "image" -> FileCategory.Image
    "program" -> FileCategory.Program
    "archive" -> FileCategory.Archive
    null -> if (this == null) FileCategory.Other else FileCategory.Ebook
    else -> FileCategory.Other
}

/**
 * 目录优先显示文件夹；文件使用分类的 icon（用户在分类编辑器里选的，内置分类同样生效）。
 * 无分类、或 BT 任务落在仍是默认「文件」图标的 other 分类时，沿用 file / magnet。
 */
fun Category?.tileIcon(task: Task): ImageVector =
    if (task.isDirectory) FluxIcons.Folder else tileIcon(bt = task.protocol == TaskProtocol.Bt)

fun Category?.tileIcon(bt: Boolean): ImageVector = when {
    this == null -> fileTileIcon(FileCategory.Other, bt)
    bt && isOther && icon == "file" -> FluxIcons.Magnet
    else -> categoryIcon(icon)
}

/** 分类图标 wire 名 → Lucide 图标（wire 名原样保留，与 PC / Web / iOS 互通）；未知名回退「文件」。 */
internal fun categoryIcon(wire: String): ImageVector = when (wire) {
    "folders" -> FluxIcons.Folders
    "film" -> FluxIcons.Film
    "music" -> FluxIcons.Music
    "fileText" -> FluxIcons.FileText
    "image" -> FluxIcons.Image
    "archive" -> FluxIcons.Archive
    "file" -> FluxIcons.File
    "code" -> FluxIcons.Code
    "database" -> FluxIcons.Database
    "gamepad" -> FluxIcons.Gamepad
    "globe" -> FluxIcons.Globe
    "bookmark" -> FluxIcons.Bookmark
    "box" -> FluxIcons.Box
    "cpu" -> FluxIcons.Cpu
    "disc" -> FluxIcons.Disc
    "font" -> FluxIcons.Font
    "hardDrive" -> FluxIcons.HardDrive
    "library" -> FluxIcons.Library
    "package2" -> FluxIcons.Package
    "pen" -> FluxIcons.Pen
    "printer" -> FluxIcons.Printer
    "smartphone" -> FluxIcons.Smartphone
    "subtitles" -> FluxIcons.Subtitles
    "type" -> FluxIcons.Type
    "zap" -> FluxIcons.Zap
    else -> FluxIcons.File
}

/** 分类显示名：内置走 i18n（App / GPUI / Web 共用键），自定义用其名称。 */
@Composable
fun Category.label(): String = when (builtinType) {
    "all" -> stringResource(R.string.categoryAll)
    "video" -> stringResource(R.string.categoryVideo)
    "audio" -> stringResource(R.string.categoryAudio)
    "document" -> stringResource(R.string.categoryDocument)
    "image" -> stringResource(R.string.categoryImage)
    "program" -> stringResource(R.string.categoryProgram)
    "archive" -> stringResource(R.string.categoryArchive)
    "other" -> stringResource(R.string.categoryOther)
    else -> name
}

/** 内置队列名走 i18n；用户队列用其名称。 */
@Composable
fun Queue.label(): String = when (queueId) {
    "", Queue.MAIN -> stringResource(R.string.mainQueue)
    Queue.LATER -> stringResource(R.string.downloadLater)
    else -> name
}

/** 派生显示状态（§2.6：颜色 + 图形冗余）。 */
enum class TaskVisualState { Downloading, Queued, Pending, Preparing, Verifying, Paused, Failed, Seeding, Missing, Completed }

/** [queued]：任务在引擎排队顺序里（有排序键）。 */
fun Task.visualState(queued: Boolean): TaskVisualState = when (status) {
    TaskStatus.Downloading -> TaskVisualState.Downloading
    TaskStatus.Pending -> if (queued) TaskVisualState.Queued else TaskVisualState.Pending
    TaskStatus.Preparing -> if (totalBytes > 0) TaskVisualState.Verifying else TaskVisualState.Preparing
    TaskStatus.Paused -> TaskVisualState.Paused
    TaskStatus.Failed -> TaskVisualState.Failed
    TaskStatus.Completed -> when {
        fileMissing -> TaskVisualState.Missing
        isSeeding -> TaskVisualState.Seeding
        else -> TaskVisualState.Completed
    }
    TaskStatus.Unknown -> TaskVisualState.Pending
}

/** 行尾环钮字形（数据可视化组件约定的映射）。 */
fun TaskVisualState.ringKind(): RingKind = when (this) {
    TaskVisualState.Downloading, TaskVisualState.Pending -> RingKind.Pause
    TaskVisualState.Queued -> RingKind.Queued
    TaskVisualState.Preparing, TaskVisualState.Verifying -> RingKind.Spinning
    TaskVisualState.Paused -> RingKind.Play
    TaskVisualState.Failed -> RingKind.Retry
    TaskVisualState.Missing -> RingKind.Redownload
    TaskVisualState.Seeding -> RingKind.Seeding
    TaskVisualState.Completed -> RingKind.Open
}
