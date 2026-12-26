package com.fluxdown.core.notify

/** 任务的成品此刻在这部手机上的样子。 */
enum class LocalProduct {
    /** 普通文件，有应用能打开这种类型。 */
    Openable,

    /** 普通文件，没有应用认得这种类型，只能让用户从全部应用里选。 */
    Unrecognized,

    /** 普通文件，但所在目录不能授权给其他应用。 */
    Unshareable,

    /** 文件夹，包括多文件任务。 */
    Folder,

    /** 已删除或移走，或者存储不可用、没有权限。 */
    Unavailable,
}

/** 一条「下载完成」通知点开做什么、带哪些按钮。 */
data class CompletionNotice(val tap: Tap, val actions: List<Action>) {
    enum class Tap { OpenFile, ShowTask }

    enum class Action { ShowTask, OpenFile, Share }

    /** 点按时再查一次成品，按结果落到哪里：发出通知之后文件可能已经变了。 */
    enum class Landing { File, Task, TaskWithReason }

    companion object {
        /**
         * 只有本机的单个文件能直接打开，此时「打开」按钮让位给「查看任务」。
         *
         * @param movesAway 随后会被移到导出目录：现在的位置很快失效，不提供任何文件操作。
         * @param buttons 用户要不要按钮；不影响点正文的去向。
         * @param product 只在需要时查询，会读存储。
         */
        inline fun plan(isLocal: Boolean, movesAway: Boolean, buttons: Boolean, product: () -> LocalProduct): CompletionNotice {
            val notice = if (isLocal && !movesAway) of(product()) else TASK_ONLY
            return if (buttons) notice else notice.copy(actions = emptyList())
        }

        @PublishedApi
        internal val TASK_ONLY = CompletionNotice(Tap.ShowTask, emptyList())

        @PublishedApi
        internal fun of(product: LocalProduct): CompletionNotice = when (product) {
            LocalProduct.Openable -> CompletionNotice(Tap.OpenFile, listOf(Action.ShowTask, Action.Share))
            LocalProduct.Unrecognized -> CompletionNotice(Tap.ShowTask, listOf(Action.OpenFile, Action.Share))
            LocalProduct.Unshareable, LocalProduct.Folder, LocalProduct.Unavailable -> TASK_ONLY
        }

        /**
         * 任务记录被删后，它的完成通知还留不留。自动清理只删记录，那时用户可能还没看到通知；连文件一起删的才撤。
         *
         * @param source 成品在这部手机上的位置；null = 在别的主机上，或随后会被移走，无从判断，保留。
         * @param isDeleted 只在需要时查询，会读存储。
         */
        inline fun outlivesRecord(source: String?, isDeleted: (String) -> Boolean): Boolean =
            source == null || !isDeleted(source)

        fun landing(product: LocalProduct): Landing = when (product) {
            LocalProduct.Openable -> Landing.File
            LocalProduct.Folder -> Landing.Task
            LocalProduct.Unrecognized, LocalProduct.Unshareable, LocalProduct.Unavailable -> Landing.TaskWithReason
        }
    }
}
