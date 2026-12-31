package com.fluxdown.core.host

/**
 * 一台主机的会话端口（实现在 `:bridge`）。握手、游标、重同步与重连都在 Rust 里完成。
 * 失败抛 [HostException]。
 */
interface HostSession {
    /**
     * 等待下一个信号；null = 会话已经结束。会话存续期间必须一直有一个消费者，
     * 否则驱动会停在有界通道上。
     */
    suspend fun nextSignal(): HostSignal?

    /** 协议调用：参数与结果都是协议 JSON 文本，没有结果时是 `"null"`。 */
    suspend fun invoke(method: String, paramsJson: String? = null): String

    /** 新开一条界面事件流；同一会话可以有多条，互不影响。 */
    fun attachWire(): WireStream

    /** 断线等待重连时立即再试，并从最短间隔重新计时；其余时候没有作用。 */
    fun retryNow()

    /** 断开会话并释放句柄；[nextSignal] 随即返回 null。 */
    fun close()
}

/** 供 TSX 归约的事件流，每批是一个 JSON 数组文本。 */
interface WireStream {
    /** 等待下一批；null = 流已停止或会话已经结束。取消等待可能丢失一批，停止请用 [stop]。 */
    suspend fun nextBatch(): String?

    /** 停止并唤醒挂起中的 [nextBatch]；可重复调用。 */
    fun stop()

    /** 释放句柄；在 [nextBatch] 的循环退出之后调用。 */
    fun close()
}

/** 只能更新主机的连接：协议版本不同、打不开会话时使用。结果是 `UpdateStatusDto` 的 JSON 文本。 */
interface HostUpdateLink {
    val hostVersion: String

    /** 主机协议新于本应用：该更新的是应用。 */
    val hostIsNewer: Boolean

    /** 等待下一次状态；null = 连接已经结束。 */
    suspend fun nextStatus(): String?

    suspend fun check(channel: String?): String
    suspend fun install(): String
    suspend fun cancel(): String

    /** 断开并唤醒挂起中的 [nextStatus]。 */
    fun disconnect()

    /** 释放句柄；在 [nextStatus] 的循环退出之后调用。 */
    fun close()
}

/**
 * 由内置浏览器写盘的下载（实现在 `:bridge`）：引擎自己取不到这些内容，只登记任务、显示进度，写完后移进
 * 保存目录。只有本机主机支持。失败抛 [HostException]。
 */
interface PageFileHost {
    /** 登记任务并返回 id；[totalBytes] 未知时为 0。 */
    suspend fun start(url: String, fileName: String, referrer: String, totalBytes: Long): String

    /** @return 用户是否还要它；为 false 时停止写盘。 */
    suspend fun progress(taskId: String, downloadedBytes: Long, totalBytes: Long): Boolean

    /** 写完了：把 [sourcePath] 以 [fileName] 移进保存目录。失败时任务已记为失败，源文件由调用方清理。 */
    suspend fun complete(taskId: String, sourcePath: String, fileName: String)

    /** 写不完了：任务记为失败。 */
    suspend fun fail(taskId: String, error: String)
}

/** 免打扰唤起直接建任务时用到的 `CreateTaskRequest` 字段；空串 = 由引擎决定。 */
data class CreateTaskRequest(
    val url: String,
    val fileName: String = "",
    val saveDir: String = "",
    /** 0 = 自动。 */
    val segments: Int = 0,
    val queueId: String = "",
    val startPaused: Boolean = false,
    val cookies: String = "",
    val referrer: String = "",
    val headers: Map<String, String> = emptyMap(),
    /** null = 不按分类路由；非 null = 给出的默认目录，由 Rust 按分类规则决定是否改放。 */
    val offeredSaveDir: String? = null,
    /** 跳过 BT 文件、画质与变体的二次选择。 */
    val unattended: Boolean = false,
    /** 浏览器已识别为 HLS；false 沿用引擎的链接判断。 */
    val hlsHint: Boolean = false,
    /** 用 POST 提交的 urlencoded 请求体；null 是普通的 GET。 */
    val form: String? = null,
    /** 文件名只是建议，解析器可以替换。 */
    val nameIsHint: Boolean = false,
    /** 分开的音轨，引擎下完两个合成一个。 */
    val audioUrl: String? = null,
)
