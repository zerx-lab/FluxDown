package com.fluxdown.core.export

import java.io.File
import java.io.FileNotFoundException
import java.io.IOException

/** 复制前记下的成品内容：一个文件，或一个文件夹及其全部下级。用来核对复制结果，并判断期间有没有被改动。 */
data class ExportSource(val root: File, val items: List<Item>) {
    /** [path] 相对 [root]，成品是单个文件时为空串；文件夹排在自己的下级之前。 */
    data class Item(val path: String, val isDirectory: Boolean, val length: Long, val modified: Long) {
        val name: String get() = path.substringAfterLast('/')

        /** 上级文件夹的相对路径；直接位于根下时为空串。 */
        val parent: String get() = path.substringBeforeLast('/', "")
    }

    val isDirectory: Boolean get() = items.first().isDirectory

    val total: Long get() = items.sumOf { it.length }

    fun file(item: Item): File = if (item.path.isEmpty()) root else File(root, item.path)

    /** 内容与记录时一致；读不到时为 false。 */
    fun unchanged(): Boolean = try {
        scan(root) == this
    } catch (_: IOException) {
        false
    }

    /**
     * 只删除记录过的内容；文件夹里后来出现的文件连同其上级保留。
     * @return 是否全部删除。
     */
    fun delete(): Boolean = items.asReversed().fold(true) { all, item -> file(item).delete() && all }

    companion object {
        /**
         * 成品已被删除；只剩空文件夹也算。[volume] 是它所在的可移除卷，此刻没有挂载时不能断定，为 false。
         */
        fun isDeleted(root: File, volume: File?): Boolean =
            (volume == null || volume.exists()) && root.walkTopDown().none { it.isFile }

        /** 成品不存在抛 [FileNotFoundException]；有读不了的文件夹时失败，不当作空文件夹。 */
        fun scan(root: File): ExportSource {
            if (!root.exists()) throw FileNotFoundException("export source is missing")
            val items = root.walkTopDown()
                .onFail { _, error -> throw error }
                .map { file ->
                    val directory = file.isDirectory
                    Item(
                        path = if (file == root) "" else file.relativeTo(root).invariantSeparatorsPath,
                        isDirectory = directory,
                        length = if (directory) 0 else file.length(),
                        // 文件夹的修改时间随读写变化，下级列表已能说明内容。
                        modified = if (directory) 0 else file.lastModified(),
                    )
                }
                // 列目录的顺序不固定；同时保证上级在前。
                .sortedBy { it.path }
                .toList()
            return ExportSource(root, items)
        }
    }
}
