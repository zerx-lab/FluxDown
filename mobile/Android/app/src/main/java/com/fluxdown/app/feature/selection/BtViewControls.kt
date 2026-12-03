package com.fluxdown.app.feature.selection

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.layout.boundsInRoot
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.unit.dp
import com.fluxdown.app.R
import com.fluxdown.app.i18n.str
import com.fluxdown.core.model.BtSortColumn
import com.fluxdown.core.model.BtSortDirection
import com.fluxdown.fluxui.controls.FluxSelect
import com.fluxdown.fluxui.overlay.FluxMenuItem
import com.fluxdown.fluxui.overlay.LocalFluxOverlays

@Composable
internal fun BtExtensionFilter(extension: String, extensions: List<String>, onExtension: (String) -> Unit) {
    val allExtensions = str(R.string.btFileExtensionAll)
    BtMenuField(
        value = if (extension.isEmpty()) allExtensions else ".$extension",
        items = listOf(FluxMenuItem.Action(allExtensions, { onExtension("") }, checked = extension.isEmpty(), radio = true)) +
            extensions.map { ext -> FluxMenuItem.Action(".$ext", { onExtension(ext) }, checked = extension == ext, radio = true) },
        modifier = Modifier.fillMaxWidth(),
    )
}

@Composable
internal fun BtSortControl(
    sortColumn: BtSortColumn,
    sortDirection: BtSortDirection,
    onSort: (BtSortColumn, BtSortDirection) -> Unit,
) {
    val columnLabels = mapOf(BtSortColumn.Name to str(R.string.btFileColumnName), BtSortColumn.Size to str(R.string.btFileColumnSize))
    val directionLabels = mapOf(
        BtSortDirection.Original to str(R.string.btFileSortOriginal),
        BtSortDirection.Ascending to str(R.string.btFileSortAscending),
        BtSortDirection.Descending to str(R.string.btFileSortDescending),
    )
    val original = directionLabels.getValue(BtSortDirection.Original)
    val sortItems = buildList {
        add(FluxMenuItem.Action(original, { onSort(sortColumn, BtSortDirection.Original) }, checked = sortDirection == BtSortDirection.Original, radio = true))
        for (column in BtSortColumn.entries) {
            add(FluxMenuItem.Header(columnLabels.getValue(column)))
            for (direction in listOf(BtSortDirection.Ascending, BtSortDirection.Descending)) {
                add(FluxMenuItem.Action(directionLabels.getValue(direction), { onSort(column, direction) }, checked = column == sortColumn && sortDirection == direction, radio = true))
            }
        }
    }
    BtMenuField(
        value = if (sortDirection == BtSortDirection.Original) original else "${columnLabels.getValue(sortColumn)} · ${directionLabels.getValue(sortDirection)}",
        items = sortItems,
        modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
    )
}

@Composable
private fun BtMenuField(value: String, items: List<FluxMenuItem>, modifier: Modifier) {
    val overlays = LocalFluxOverlays.current
    var bounds by remember { mutableStateOf(Rect.Zero) }
    FluxSelect(
        value = value,
        onClick = { overlays.showMenu(bounds, items) },
        modifier = modifier.onGloballyPositioned { bounds = it.boundsInRoot() },
    )
}
