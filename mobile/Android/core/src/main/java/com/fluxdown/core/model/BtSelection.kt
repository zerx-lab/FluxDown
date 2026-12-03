package com.fluxdown.core.model

import java.util.Locale

sealed interface BtNode {
    val name: String
    val depth: Int
    val sortName: String
}

class BtFolderNode(override val name: String, val path: String, override val depth: Int) : BtNode {
    override val sortName = name.lowercase(Locale.ROOT)
    val children = ArrayList<BtNode>()
    val indices = ArrayList<Int>()
    var size = 0L
    internal val folders = LinkedHashMap<String, BtFolderNode>()
}

class BtFileNode(override val name: String, override val depth: Int, val file: BtFile) : BtNode {
    override val sortName = name.lowercase(Locale.ROOT)
}

enum class BtSortColumn { Name, Size }
enum class BtSortDirection { Original, Ascending, Descending }
enum class BtFolderSelection { Off, On, Mixed }

fun BtFile.baseName(): String = path.substring(maxOf(path.lastIndexOf('/'), path.lastIndexOf('\\')) + 1)

fun BtFile.extension(): String = baseName().substringAfterLast('.', "").lowercase(Locale.ROOT)

class BtFileFilter(
    query: String = "",
    private val categoryIds: Set<String> = emptySet(),
    extension: String = "",
    private val minimumSize: Long = 0,
) {
    private val needle = query.trim()
    private val extension = extension.removePrefix(".").lowercase(Locale.ROOT)

    val isActive: Boolean get() = needle.isNotEmpty() || categoryIds.isNotEmpty() || extension.isNotEmpty() || minimumSize > 0

    fun matches(file: BtFile, categoryId: String?): Boolean =
        (minimumSize == 0L || file.size >= minimumSize) &&
            (categoryIds.isEmpty() || (categoryId != null && categoryId in categoryIds)) &&
            (needle.isEmpty() || file.path.contains(needle, ignoreCase = true)) &&
            (extension.isEmpty() || file.extension() == extension)
}

/** Untrusted sizes cannot make totals negative or wrap the signed platform byte range. */
private fun addBtBytes(total: Long, bytes: Long): Long {
    val nonnegative = bytes.coerceAtLeast(0L)
    return if (nonnegative > Long.MAX_VALUE - total) Long.MAX_VALUE else total + nonnegative
}

/** The tree retains original torrent indices and insertion order, independent of its displayed view. */
fun buildBtTree(files: List<BtFile>): BtFolderNode {
    val root = BtFolderNode("", "", -1)
    for (file in files) {
        val parts = file.path.split('/').filter { it.isNotEmpty() }.ifEmpty { listOf(file.path) }
        var folder = root
        folder.indices += file.index
        folder.size = addBtBytes(folder.size, file.size)
        for (segment in parts.dropLast(1)) {
            folder = folder.folders.getOrPut(segment) {
                BtFolderNode(segment, if (folder.path.isEmpty()) segment else "${folder.path}/$segment", folder.depth + 1)
                    .also { folder.children += it }
            }
            folder.indices += file.index
            folder.size = addBtBytes(folder.size, file.size)
        }
        folder.children += BtFileNode(parts.last(), folder.depth + 1, file)
    }
    fun orderFoldersFirst(folder: BtFolderNode) {
        folder.children.sortWith(compareBy { if (it is BtFolderNode) 0 else 1 })
        folder.folders.values.forEach(::orderFoldersFirst)
    }
    orderFoldersFirst(root)
    return root
}

/** Sorts siblings in the supplied tree; its membership and the task's selection never change. */
fun btVisibleRows(
    root: BtFolderNode,
    collapsed: Set<String>,
    column: BtSortColumn = BtSortColumn.Name,
    direction: BtSortDirection = BtSortDirection.Original,
): List<BtNode> {
    val rows = ArrayList<BtNode>()
    fun visit(folder: BtFolderNode) {
        val children = if (direction == BtSortDirection.Original) folder.children else {
            val comparator = Comparator<BtNode> { a, b ->
                if (a is BtFolderNode && b is BtFileNode) return@Comparator -1
                if (a is BtFileNode && b is BtFolderNode) return@Comparator 1
                val result = when (column) {
                    BtSortColumn.Name -> a.sortName.compareTo(b.sortName)
                    BtSortColumn.Size -> {
                        fun size(node: BtNode): Long = when (node) {
                            is BtFolderNode -> node.size
                            is BtFileNode -> node.file.size.coerceAtLeast(0L)
                        }
                        size(a).compareTo(size(b))
                    }
                }
                if (direction == BtSortDirection.Descending) -result else result
            }
            folder.children.sortedWith(comparator)
        }
        for (child in children) {
            rows += child
            if (child is BtFolderNode && child.path !in collapsed) visit(child)
        }
    }
    visit(root)
    return rows
}

fun btFolderSelection(node: BtFolderNode, selected: Set<Int>): BtFolderSelection {
    val count = node.indices.count { it in selected }
    return when {
        count == 0 -> BtFolderSelection.Off
        count == node.indices.size -> BtFolderSelection.On
        else -> BtFolderSelection.Mixed
    }
}

fun btSelectedBytes(files: List<BtFile>, selected: Set<Int>): Long {
    var total = 0L
    for (file in files) {
        if (file.index in selected) total = addBtBytes(total, file.size)
    }
    return total
}

/** Paths belong to the selected host; keep separators/case intact and never substitute a phone path. */
fun btSelectionOutcome(selected: Set<Int>, saveDir: String, initialName: String, name: String): SelectionOutcome.Bt? =
    if (selected.isEmpty()) null
    else SelectionOutcome.Bt(selected.sorted(), saveDir.trim().ifEmpty { null }, btNameOutcome(initialName, name))
