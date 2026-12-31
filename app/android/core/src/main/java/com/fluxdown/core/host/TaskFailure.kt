package com.fluxdown.core.host

/** 任务失败的原因；[key] 是显示它的词条键。 */
enum class FailureReason(val key: String) {
    // 引擎的固定消息，各有自己的词条。
    PostOnlyEndpoint("taskErrorPostOnlyEndpoint"),
    PostOnlyResume("taskErrorPostOnlyResume"),
    BrowserOnlyResume("taskErrorBrowserOnlyResume"),
    BrowserHandoffSourceMissing("taskErrorBrowserHandoffSourceMissing"),
    UnexpectedHtml("taskErrorUnexpectedHtml"),
    HtmlChanged("taskErrorHtmlChanged"),
    UnverifiedSource("taskErrorUnverifiedSource"),
    HlsReplacementInvalid("taskErrorHlsReplacementInvalid"),
    HlsReplacementTooLarge("taskErrorHlsReplacementTooLarge"),

    // 归类得出的原因。
    Refused("appFailRefused"),
    Login("appFailLogin"),
    Challenge("appFailChallenge"),
    Gone("appFailGone"),
    Busy("appFailBusy"),
    Server("appFailServer"),
    Space("appFailSpace"),
    Permission("appFailPermission"),
    Storage("appFailStorage"),
    Unrecorded("appFailUnrecorded"),
    Checksum("appFailChecksum"),
    Touched("appFailTouched"),
    Changed("appFailChanged"),
    NoSource("appFailNoSource"),
    Dns("appFailDns"),
    Tls("appFailTls"),
    Cut("appFailCut"),
    Stalled("appFailStalled"),
    Unreachable("appFailNetwork"),
    Unknown("appFailUnknown"),
}

/**
 * 任务的失败信息换成给人看的原因。规则与界面的 `app/src/features/task/failure.ts` 相同，
 * 三端的单测读同一份 `failure-cases.json`。
 *
 * 通知里没有「复制诊断信息」，所以认不出的错误只说原因不明，不显示主机的原文。
 */
sealed interface TaskFailure {
    /** [status] 是服务器答复的状态码，部分词条会写出来。 */
    data class Known(val reason: FailureReason, val status: Int? = null) : TaskFailure

    /** 插件自己写的说明，原样显示。 */
    data class PluginWords(val text: String) : TaskFailure

    companion object {
        fun of(errorMessage: String): TaskFailure {
            val raw = errorMessage.trim()
            // 主机附加的标签只供归类，不给人看。
            val message = NET_TAG.replaceFirst(raw, "").trim()
            fixedReason(message)?.let { return Known(it) }
            if (message.startsWith(PLUGIN_PREFIX)) {
                val line = message.removePrefix(PLUGIN_PREFIX).trim().lineSequence().first()
                PLUGIN_FETCH.find(line)?.let { match ->
                    diagnose(match.groupValues[1]).takeIf { it.reason != FailureReason.Unknown }?.let { return it }
                }
                val words = PLUGIN_WRAP.replaceFirst(line, "").trim().take(MAX_WORDS)
                return if (words.isEmpty()) Known(FailureReason.Unknown) else PluginWords(words)
            }
            return diagnose(raw)
        }

        /** HTML 诊断带动态详情，按前缀匹配；其余整串匹配。 */
        private fun fixedReason(message: String): FailureReason? =
            if (message.startsWith(UNEXPECTED_HTML_PREFIX)) FailureReason.UnexpectedHtml else FIXED[message]

        /** 依次看主机附加的 `[net:…]` 标签、服务器答复的状态码，都没有才按关键词判断。 */
        private fun diagnose(message: String): Known {
            if (message.startsWith(NOT_RECORDED)) return Known(FailureReason.Unrecorded)
            NET_TAG.find(message)?.let { return Known(NET_REASONS[it.groupValues[1]] ?: FailureReason.Unreachable) }
            // 网址里的数字与单词不是错误的一部分。
            val text = LINKS.replace(message, "")
            // 试过几种请求时，以最后一次的答复为准。
            HTTP_STATUS.findAll(text).lastOrNull()?.let { match ->
                val status = match.groupValues[1].toInt()
                return Known(if ("bot-challenge" in text) FailureReason.Challenge else ofHttp(status), status)
            }
            FTP_REPLY.find(text)?.let { match ->
                val reply = match.groupValues[1].toInt()
                FTP_REASONS[reply]?.let { return Known(it, reply) }
            }
            return Known(KEYWORDS.firstOrNull { (_, pattern) -> pattern.containsMatchIn(text) }?.first ?: FailureReason.Unknown)
        }

        private fun ofHttp(status: Int): FailureReason = when {
            status == 404 || status == 410 -> FailureReason.Gone
            status == 429 || status == 503 -> FailureReason.Busy
            // 407 来自代理，不是网站。
            status == 407 -> FailureReason.Unreachable
            status >= 500 || status == 408 -> FailureReason.Server
            else -> FailureReason.Refused
        }
    }
}

private const val PLUGIN_PREFIX = "[插件]"
private const val MAX_WORDS = 200

/** 引擎在插件的说明前面加的插件标识与错误类型，见 `resolve.rs` 与 `plugin/runtime.rs`。 */
private val PLUGIN_WRAP = Regex("""^(?:\S+@\S+: )?(?:(?:插件运行时错误|Error): )*""")

/** 插件替网页发的请求没有成功，冒号后面是主机写的原因（`plugin/bridge.rs`），不是插件作者的话。 */
private val PLUGIN_FETCH = Regex("""fetch 失败: (.*)""")

/** 字面量与引擎的 `http_exchange.rs`、`error.rs`、`downloader.rs`、`hls_downloader/root.rs` 和协议的 `daemon.rs` 一致。 */
private const val UNEXPECTED_HTML_PREFIX = "server returned HTML page (Content-Type: "

private val FIXED = mapOf(
    "This link only accepts POST requests (HTTP 405); start the download from the browser" to FailureReason.PostOnlyEndpoint,
    "This task was started by a browser POST request and cannot be resumed; start it again from the browser" to
        FailureReason.PostOnlyResume,
    "This task was started from a browser-only link (blob:/data:) and cannot be resumed; start it again from the browser" to
        FailureReason.BrowserOnlyResume,
    "The downloaded file was moved or deleted before archiving" to FailureReason.BrowserHandoffSourceMissing,
    "the server did not return a complete HTML page; nothing was saved" to FailureReason.HtmlChanged,
    "download address changed; the existing partial file was kept because the new source could not be verified" to
        FailureReason.UnverifiedSource,
    "replacement URL did not return an HLS playlist or a recognizable file" to FailureReason.HlsReplacementInvalid,
    "replacement HLS playlist exceeds 16 MiB" to FailureReason.HlsReplacementTooLarge,
)

/** 成品已经落盘，只是没写进主机的数据库；后面跟着数据库的错误，里面的「timed out」不是网络问题。 */
private const val NOT_RECORDED = "the finished download could not be recorded: "

/** 取值见 `native/engine/src/net_failure.rs`，只增不改；没有列出的都是连不上。 */
private val NET_REASONS = mapOf(
    "dns" to FailureReason.Dns,
    "tls" to FailureReason.Tls,
    "reset" to FailureReason.Cut,
    "interrupted" to FailureReason.Cut,
    "timeout" to FailureReason.Stalled,
    "stalled" to FailureReason.Stalled,
)

private val FTP_REASONS = mapOf(421 to FailureReason.Busy, 530 to FailureReason.Login, 550 to FailureReason.Gone)

/**
 * 与 JavaScript 含义相同的正则：`\b` 只认 ASCII 字母、数字与下划线。Android 的正则把汉字也算作单词字符，
 * 「DNS解析失败」里的 DNS 就不算一个词，而且单测用的 JVM 与它不同，测不出来。
 */
private fun pattern(source: String): Regex = Regex(source.replace("""\b""", WORD_BOUNDARY))

private const val WORD_BOUNDARY = "(?:(?<![A-Za-z0-9_])(?=[A-Za-z0-9_])|(?<=[A-Za-z0-9_])(?![A-Za-z0-9_]))"

private val NET_TAG = pattern("""\s*\[net:([^\]]*)\]""")
private val LINKS = pattern("""\S*://\S*""")

/** 响应写成「HTTP 403」「HTTP status client error (404 …)」，探测写成「ranged GET=403」，拒绝续传写成「: 403 Forbidden」。 */
private val HTTP_STATUS =
    pattern("""(?:\b(?:HTTP|http)\b[^0-9:]{0,40}|\bGET=|(?:^|: )(?=[0-9]{3} [A-Z][a-z]))([45][0-9]{2})\b""")
private val FTP_REPLY = pattern("""(?i)invalid response: \[([0-9]{3})\]""")

/** 旧主机没有标签，本机读写与内容错误也没有，只能看措辞。 */
private val KEYWORDS = listOf(
    FailureReason.Space to
        pattern("""(?i)no space left|disk (?:is )?full|insufficient disk space|not enough space|quota exceeded|os error (?:28|112)\b|磁盘空间不足"""),
    // 「os error 5」在 Windows 上是拒绝访问，在其他系统上是读写出错；安卓写作「I/O error」。
    FailureReason.Permission to
        pattern("""(?i)permission denied|operation not permitted|access is denied|read-only|os error (?:13|30)\b|(?<!(?:i/o|input/output) error \()os error 5\b"""),
    // 107 没有标签时是存储卡的文件系统断开，不是网络断开；启动 ffmpeg 失败的 2 是缺少程序，与保存位置无关。
    FailureReason.Storage to pattern("""(?is)^(?!.*failed to run ).*\bos error (?:2|5|19|107)\b"""),
    FailureReason.Checksum to pattern("""(?i)checksum mismatch"""),
    FailureReason.Touched to pattern("""(?i)changed while the file was being hashed"""),
    FailureReason.Changed to pattern("""(?i)file changed on server|larger true size"""),
    FailureReason.NoSource to pattern("""(?i)no sources found|no peers"""),
    FailureReason.Tls to pattern("""(?i)\btls\b|\bssl\b|peer certificate|certificate (?:has|verify)|handshake ?failure"""),
    FailureReason.Dns to pattern("""(?i)\bdns\b|failed to lookup|name resolution|resolve host"""),
    FailureReason.Stalled to pattern("""(?i)\bstalled\b|timed? ?out|took too long"""),
    FailureReason.Cut to
        pattern("""(?i)connection (?:was )?(?:reset|closed|aborted)|broken pipe|unexpected (?:eof|end of file)|incomplete ?message|\btruncated\b"""),
    FailureReason.Unreachable to pattern("""(?i)\bconnect|\bnetwork\b|unreachable|could be reached|error sending request"""),
)
