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
    /** 文件名只是建议，解析器可以替换。 */
    val nameIsHint: Boolean = false,
)
