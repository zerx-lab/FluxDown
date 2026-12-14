package com.fluxdown.app.feature.selection

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.triStateToggleable
import androidx.compose.runtime.Composable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.mutableStateSetOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.state.ToggleableState
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.fluxdown.app.R
import com.fluxdown.app.feature.newtask.isValidSaveDir
import com.fluxdown.app.i18n.str
import com.fluxdown.app.shell.LocalAppearance
import com.fluxdown.app.shell.LocalAppContainer
import com.fluxdown.app.shell.hostState
import com.fluxdown.app.ui.IoOutcome
import com.fluxdown.app.ui.WRITE_TIMEOUT_MS
import com.fluxdown.app.ui.isLocalDirWritable
import com.fluxdown.app.ui.label
import com.fluxdown.app.ui.runFileIo
import com.fluxdown.app.ui.tileIcon
import com.fluxdown.core.format.Format
import com.fluxdown.core.model.BtFileFilter
import com.fluxdown.core.model.BtFileNode
import com.fluxdown.core.model.BtFolderNode
import com.fluxdown.core.model.BtFolderSelection
import com.fluxdown.core.model.BtSortColumn
import com.fluxdown.core.model.BtSortDirection
import com.fluxdown.core.model.Category
import com.fluxdown.core.model.CategoryIndex
import com.fluxdown.core.model.HostRef
import com.fluxdown.core.model.baseName
import com.fluxdown.core.model.btFolderSelection
import com.fluxdown.core.model.btSelectedBytes
import com.fluxdown.core.model.btSelectionOutcome
import com.fluxdown.core.model.btVisibleRows
import com.fluxdown.core.model.buildBtTree
import com.fluxdown.core.model.extension
import com.fluxdown.core.model.SelectionKind
import com.fluxdown.core.model.SelectionOutcome
import com.fluxdown.core.model.btNameOutcome
import com.fluxdown.fluxui.controls.ButtonSize
import com.fluxdown.fluxui.controls.ButtonVariant
import com.fluxdown.fluxui.controls.FluxButton
import com.fluxdown.fluxui.controls.FluxCheckbox
import com.fluxdown.fluxui.controls.FluxDivider
import com.fluxdown.fluxui.controls.FluxField
import com.fluxdown.fluxui.icons.FluxIcon
import com.fluxdown.fluxui.icons.FluxIcons
import com.fluxdown.fluxui.overlay.FluxSheet
import com.fluxdown.fluxui.overlay.FluxSheetDetent
import com.fluxdown.fluxui.overlay.FluxSheetHeader
import com.fluxdown.fluxui.overlay.FluxToastKind
import com.fluxdown.fluxui.overlay.LocalFluxOverlays
import com.fluxdown.fluxui.theme.FluxText
import com.fluxdown.fluxui.theme.FluxTheme
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlin.math.min

// ── X1 ───────────────────────────────────────────────────────────────────

// (threshold bytes, amount, unit power): thresholds stay binary; only the suffix follows the display preference.
private val btSizeChoices = listOf(Triple(0L, 0, 0), Triple(10L shl 20, 10, 2), Triple(100L shl 20, 100, 2), Triple(1L shl 30, 1, 3))

private val btOtherCategory = Category.BUILTIN.last { it.isOther }

/** Keep the host's original directory unless the user supplies a different non-blank path. */
internal fun btSelectionSaveDirOverride(initial: String, input: String): String? =
    input.trim().takeIf { it.isNotEmpty() && it != initial.trim() }

internal fun btSelectionSaveDirValid(destination: String?, isLocalHost: Boolean): Boolean =
    destination == null || if (isLocalHost) destination.startsWith('/') else isValidSaveDir(destination)

internal suspend fun btSelectionSaveDirWritable(scope: CoroutineScope, destination: String): Boolean =
    (runFileIo(scope, WRITE_TIMEOUT_MS) { isLocalDirWritable(destination) } as? IoOutcome.Done)?.value == true

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun BtFilters(
    query: String,
    onQuery: (String) -> Unit,
    rules: List<Category>,
    counts: Map<String, Int>,
    categories: Set<String>,
    toggleCategory: (String) -> Unit,
    minSize: Long,
    onSize: (Long) -> Unit,
) {
    FluxField(value = query, onValueChange = onQuery, label = str(R.string.webSelectionFilterPlaceholder))
    FlowRow(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        for (category in rules) {
            val id = category.id
            val count = counts[id] ?: continue
            FluxButton(
                "${category.label()} $count", { toggleCategory(id) },
                variant = if (id in categories) ButtonVariant.Primary else ButtonVariant.Ghost, size = ButtonSize.Xs,
            )
        }
    }
    FluxText(str(R.string.btFilterMinSize), style = FluxTheme.type.sm, color = FluxTheme.colors.inkMuted)
    FlowRow(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        val units = LocalAppearance.current.fileSizeUnits
        for ((size, amount, power) in btSizeChoices) {
            FluxButton(
                if (size == 0L) str(R.string.btFilterAnySize) else "$amount ${units.byteLabel(power)}", { onSize(size) },
                variant = if (size == minSize) ButtonVariant.Primary else ButtonVariant.Ghost, size = ButtonSize.Xs,
            )
        }
    }
}

/** X1：BT 文件选择（Full，可划走 = 取消；已改动选择后划走先确认）。 */
@Composable
internal fun BtSelectionSheet(ui: SelectionUi, kind: SelectionKind.Bt) {
    val request = ui.request
    val c = FluxTheme.colors
    val type = FluxTheme.type
    val context = LocalContext.current
    val container = LocalAppContainer.current
    val overlays = LocalFluxOverlays.current
    val haptics = FluxTheme.haptics
    val tree = remember(kind) { buildBtTree(kind.files) }
    val allIndices = remember(tree) { tree.indices.toSet() }
    // 只有清单里有目录时文件行才需要让出折叠箭头的位置；纯文件清单左对齐，不留空白。
    val chevronGutter = remember(tree) { if (tree.children.any { it is BtFolderNode }) CHEVRON_GUTTER else 0.dp }
    val initial = remember(request.requestId) {
        val indices = (request.defaultChoice as? SelectionOutcome.Bt)?.indices.orEmpty().filterTo(mutableSetOf()) { it in allIndices }
        indices.ifEmpty { allIndices }
    }
    val selected = remember(request.requestId) { mutableStateSetOf<Int>().also { it.addAll(initial) } }
    var expanded by remember(request.requestId) { mutableStateOf(false) }
    var query by remember(request.requestId) { mutableStateOf("") }
    var minSize by remember(request.requestId) { mutableStateOf(0L) }
    var filterCategories by remember(request.requestId) { mutableStateOf(emptySet<String>()) }
    var extension by remember(request.requestId) { mutableStateOf("") }
    var sortColumn by remember(request.requestId) { mutableStateOf(BtSortColumn.Name) }
    var sortDirection by remember(request.requestId) { mutableStateOf(BtSortDirection.Original) }
    val host = hostState()
    val categories by remember(host) { derivedStateOf { host.value.categories } }
    val categoryIndex = remember(categories) { CategoryIndex(categories.ifEmpty { Category.BUILTIN }) }
    val other = categoryIndex.ordered.firstOrNull { it.isOther } ?: btOtherCategory
    val rules = remember(categoryIndex, other) {
        val ordered = categoryIndex.ordered
        (if (ordered.any { it.isOther }) ordered else ordered + other).distinctBy { it.id }
    }
    val categoryByIndex = remember(kind, categoryIndex, other) {
        kind.files.associate { file -> file.index to (categoryIndex.categoryOfFileName(file.baseName()) ?: other) }
    }
    val counts = remember(categoryByIndex) { categoryByIndex.values.groupingBy { it.id }.eachCount() }
    val filter = remember(query, filterCategories, extension, minSize) { BtFileFilter(query, filterCategories, extension, minSize) }
    val filtering = expanded && filter.isActive
    val visibleTree = remember(tree, filtering, filter, categoryByIndex) {
        if (!filtering) tree else buildBtTree(kind.files.filter { filter.matches(it, categoryByIndex[it.index]?.id) })
    }
    val extensions = remember(kind) { kind.files.map { it.extension() }.filter { it.isNotEmpty() }.distinct().sorted() }
    // 清单超过 60 项：默认只展开第 1 层（深度 ≥ 1 的目录折叠）
    val collapsed = remember(request.requestId) {
        mutableStateSetOf<String>().also { set ->
            if (kind.files.size > 60) {
                fun walk(f: BtFolderNode) {
                    for (ch in f.children) if (ch is BtFolderNode) {
                        if (ch.depth >= 1) set += ch.path
                        walk(ch)
                    }
                }
                walk(tree)
            }
        }
    }
    val rows by remember(visibleTree, filtering, collapsed, sortColumn, sortDirection) {
        derivedStateOf { btVisibleRows(visibleTree, if (filtering) emptySet() else collapsed, sortColumn, sortDirection) }
    }
    val selectedBytes by remember(request.requestId) { derivedStateOf { btSelectedBytes(kind.files, selected) } }
    // 「名称」预填任务当前显示名；只有改过（去空白后非空且不同）才随确认下发 customName
    val task = ui.taskOf()
    val initialName = remember(request.requestId) { task?.fileName.orEmpty() }
    var name by remember(request.requestId) { mutableStateOf(initialName) }
    val initialSaveDir = remember(request.requestId) { kind.saveDir }
    var saveDir by remember(request.requestId) { mutableStateOf(initialSaveDir) }
    val destination by remember(request.requestId) {
        derivedStateOf { btSelectionSaveDirOverride(initialSaveDir, saveDir) }
    }
    val hostRef by container.host.collectAsStateWithLifecycle()
    val saveDirValid = btSelectionSaveDirValid(destination, hostRef is HostRef.Local)
    val dirty by remember(request.requestId) {
        derivedStateOf { selected.toSet() != initial || btNameOutcome(initialName, name) != null || saveDir.trim() != initialSaveDir.trim() }
    }

    val count = selected.size
    val sizeText = Format.bytes(selectedBytes).toString()
    val screenH = LocalConfiguration.current.screenHeightDp
    val listHeight = (screenH - 550).coerceIn(120, 600).dp

    val scope = rememberCoroutineScope()
    var confirmation by remember(request.requestId) { mutableStateOf<Job?>(null) }
    val close = {
        confirmation?.cancel()
        if (dirty) ui.resolver.confirmDiscard(request) else ui.resolver.cancel(request)
    }
    val title = str(R.string.btFileSelectTitle)
    val startedText = str(R.string.mobileDownloadStarted)

    FluxSheet(
        visible = ui.visible,
        onDismissRequest = close,
        detent = FluxSheetDetent.Full,
        title = title,
        header = {
            FluxSheetHeader(
                title = title,
                subtitle = if (kind.files.size == 1) str(R.string.btFileSelectDescSingle) else str(R.string.btFileSelectDesc, "count" to kind.files.size),
                onClose = close,
            )
        },
        footer = {
            SelectionFooter(ui.countdown) {
                FluxButton(
                    str(R.string.cancel),
                    {
                        confirmation?.cancel()
                        ui.resolver.cancelButton(request)
                    },
                    modifier = Modifier.weight(1f),
                )
                FluxButton(
                    str(R.string.btFileSelectConfirm, "count" to count, "size" to sizeText),
                    {
                        if (confirmation != null) return@FluxButton
                        val saveDirOverride = destination
                        val submittingHost = container.host.value
                        val isLocalHost = submittingHost is HostRef.Local
                        if (!btSelectionSaveDirValid(saveDirOverride, isLocalHost)) return@FluxButton
                        val outcome = btSelectionOutcome(selected, saveDirOverride, initialName, name) ?: return@FluxButton
                        if (!isLocalHost || saveDirOverride == null) {
                            ui.resolver.resolve(request, outcome, startedText, userInitiated = true)
                            return@FluxButton
                        }
                        confirmation = scope.launch(start = CoroutineStart.UNDISPATCHED) {
                            try {
                                val writable = btSelectionSaveDirWritable(scope, saveDirOverride)
                                if (container.host.value != submittingHost ||
                                    container.store.state.value.selections.none { it.requestId == request.requestId }
                                ) return@launch
                                if (writable) {
                                    ui.resolver.resolve(request, outcome, startedText, userInitiated = true)
                                } else {
                                    haptics.reject()
                                    overlays.toast(context.str(R.string.mobileSaveDirNotWritable, "dir" to saveDirOverride), FluxToastKind.Error)
                                }
                            } finally {
                                confirmation = null
                            }
                        }.takeIf { it.isActive }
                    },
                    modifier = Modifier.weight(2f),
                    variant = ButtonVariant.Primary,
                    enabled = count > 0 && saveDirValid && confirmation == null,
                )
            }
        },
    ) {
        SelectionTaskRow(task)

        FluxField(
            value = name,
            onValueChange = { if (confirmation == null) name = it },
            modifier = Modifier.padding(top = 8.dp),
            label = str(R.string.btFileColumnName),
            enabled = confirmation == null,
        )

        // Paths belong to the host; only a changed local destination is checked on the phone.
        FluxField(
            value = saveDir,
            onValueChange = { if (confirmation == null) saveDir = it },
            label = str(R.string.saveDir),
            enabled = confirmation == null,
            mono = true,
            singleLine = true,
            error = if (saveDirValid) null else str(R.string.mobileSaveDirInvalid),
            modifier = Modifier.padding(top = 8.dp),
        )

        if (kind.files.size > 1) {
            FluxButton(
                str(if (expanded) R.string.btFilterHide else R.string.btFilterShow),
                { expanded = !expanded }, variant = ButtonVariant.Ghost, size = ButtonSize.Xs,
            )
            BtSortControl(sortColumn, sortDirection) { column, direction ->
                sortColumn = column
                sortDirection = direction
            }
        }
        if (expanded) {
            BtFilters(query, { query = it }, rules, counts, filterCategories, { id ->
                filterCategories = if (id in filterCategories) filterCategories - id else filterCategories + id
            }, minSize, { minSize = it })
            BtExtensionFilter(extension, extensions) { extension = it }
        }
        // 工具条
        Row(
            Modifier.fillMaxWidth().padding(top = 8.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            val visibleIndices = visibleTree.indices
            FluxButton(
                str(if (filtering) R.string.btFilterSelectVisible else R.string.btFileSelectAll),
                { if (confirmation == null) selected.addAll(visibleIndices) }, modifier = Modifier.weight(1f), variant = ButtonVariant.Ghost, size = ButtonSize.Xs,
                enabled = visibleIndices.isNotEmpty() && confirmation == null,
            )
            FluxButton(
                str(if (filtering) R.string.btFilterClearVisible else R.string.deselectAll),
                {
                    if (confirmation == null) {
                        if (filtering) selected.removeAll(visibleIndices) else selected.clear()
                    }
                },
                modifier = Modifier.weight(1f), variant = ButtonVariant.Ghost, size = ButtonSize.Xs,
                enabled = visibleIndices.isNotEmpty() && confirmation == null,
            )
        }
        FluxText(
            str(R.string.selectedCount, "n" to count) + " · " + sizeText,
            style = type.sm,
            color = c.inkMuted,
            maxLines = 1,
            modifier = Modifier.fillMaxWidth().padding(bottom = 8.dp),
        )

        if (filtering && rows.isEmpty()) {
            FluxText(str(R.string.btFilterNoMatches), style = type.sm, color = c.inkMuted)
        }
        LazyColumn(
            Modifier
                .fillMaxWidth()
                .heightIn(max = listHeight)
                .clip(FluxTheme.shapes.card)
                .background(c.glass1),
        ) {
            items(rows, key = { n -> if (n is BtFolderNode) "d:${n.path}" else "f:${(n as BtFileNode).file.index}" }) { node ->
                when (node) {
                    is BtFolderNode -> FolderRow(
                        node = node,
                        state = folderState(node, selected),
                        collapsed = !filtering && node.path in collapsed,
                        onToggleSelect = {
                            if (confirmation != null) return@FolderRow
                            if (folderState(node, selected) == ToggleableState.On) selected.removeAll(node.indices)
                            else selected.addAll(node.indices)
                        },
                        onToggleCollapse = if (filtering) null else {
                            { if (!collapsed.add(node.path)) collapsed.remove(node.path) }
                        },
                        isLast = node === rows.lastOrNull(),
                    )
                    is BtFileNode -> FileRow(
                        node = node,
                        checked = node.file.index in selected,
                        icon = categoryByIndex[node.file.index].tileIcon(bt = false),
                        gutter = chevronGutter,
                        isLast = node === rows.lastOrNull(),
                        onToggle = { if (confirmation == null && !selected.add(node.file.index)) selected.remove(node.file.index) },
                    )
                }
            }
        }
    }
}

private fun folderState(node: BtFolderNode, selected: Set<Int>): ToggleableState =
    when (btFolderSelection(node, selected)) {
        BtFolderSelection.Off -> ToggleableState.Off
        BtFolderSelection.On -> ToggleableState.On
        BtFolderSelection.Mixed -> ToggleableState.Indeterminate
    }

private fun indent(depth: Int) = (16 + min(depth, 4) * 16).dp

/** 目录行折叠箭头命中槽（48dp）+ 行内间距（10dp）：文件行勾选框与同层目录的勾选框对齐。 */
private val CHEVRON_GUTTER = 58.dp

@Composable
private fun FolderRow(
    node: BtFolderNode,
    state: ToggleableState,
    collapsed: Boolean,
    onToggleSelect: () -> Unit,
    onToggleCollapse: (() -> Unit)?,
    isLast: Boolean,
) {
    val c = FluxTheme.colors
    val type = FluxTheme.type
    val haptics = FluxTheme.haptics
    val source = remember { MutableInteractionSource() }
    val expandLabel = if (collapsed) str(R.string.mobileExpand) else str(R.string.mobileCollapse)
    Column {
        Row(
            Modifier
                .fillMaxWidth()
                .height(50.dp)
                .triStateToggleable(state = state, interactionSource = source, indication = null, role = Role.Checkbox) {
                    haptics.tick()
                    onToggleSelect()
                }
                .padding(start = indent(node.depth), end = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                Modifier
                    .size(width = 48.dp, height = 50.dp)
                    .then(if (onToggleCollapse == null) Modifier else Modifier.clickable(
                        role = Role.Button, onClickLabel = expandLabel, onClick = onToggleCollapse,
                    )),
                contentAlignment = Alignment.Center,
            ) {
                FluxIcon(
                    FluxIcons.ChevronDown,
                    null,
                    modifier = Modifier.graphicsLayer { rotationZ = if (collapsed) -90f else 0f },
                    size = 18.dp,
                    tint = c.inkMuted,
                )
            }
            FluxCheckbox(state, onClick = null, modifier = Modifier.clearAndSetSemantics { })
            FluxIcon(FluxIcons.FolderOpen, null, size = 18.dp, tint = c.inkMuted)
            FluxText(node.name, style = type.body, color = c.ink, maxLines = 1, overflow = TextOverflow.MiddleEllipsis, modifier = Modifier.weight(1f))
            FluxText(Format.bytes(node.size).toString(), style = type.monoS, color = c.inkFaint, maxLines = 1)
        }
        if (!isLast) FluxDivider(startInset = indent(node.depth))
    }
}

@Composable
private fun FileRow(
    node: BtFileNode,
    checked: Boolean,
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    gutter: Dp,
    isLast: Boolean,
    onToggle: () -> Unit,
) {
    val c = FluxTheme.colors
    val type = FluxTheme.type
    val haptics = FluxTheme.haptics
    val source = remember { MutableInteractionSource() }
    Column {
        Row(
            Modifier
                .fillMaxWidth()
                .height(50.dp)
                .triStateToggleable(
                    state = if (checked) ToggleableState.On else ToggleableState.Off,
                    interactionSource = source,
                    indication = null,
                    role = Role.Checkbox,
                ) {
                    haptics.tick()
                    onToggle()
                }
                .padding(start = indent(node.depth) + gutter, end = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            FluxCheckbox(checked, onCheckedChange = null, modifier = Modifier.clearAndSetSemantics { })
            FluxIcon(icon, null, size = 18.dp, tint = c.inkMuted)
            FluxText(node.name, style = type.body, color = c.ink, maxLines = 1, overflow = TextOverflow.MiddleEllipsis, modifier = Modifier.weight(1f))
            FluxText(Format.bytes(node.file.size).toString(), style = type.monoS, color = c.inkFaint, maxLines = 1)
        }
        if (!isLast) FluxDivider(startInset = indent(node.depth) + gutter)
    }
}
