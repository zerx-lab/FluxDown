package com.fluxdown.core.browser

import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.Failure
import com.fluxdown.core.capture.CaptureRequest
import com.fluxdown.core.capture.CaptureSource
import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.ExternalIntake

/** 用户在界面里选中的一项（契约 `browser.download`）。 */
data class BrowserLink(val url: String, val fileName: String?, val size: Long?)

/** 把网页里的一个地址变成新建下载的请求（契约 §3.7，`source` 为 `browser`）。 */
object BrowserDownload {
    private const val USER_AGENT = "User-Agent"
    private const val AUTHORIZATION = "Authorization"
    private const val ORIGIN = "Origin"
    private const val MAX_SUFFIX_LEN = 16

    /**
     * [cookies] 是 WebView 对这个地址会发送的 Cookie，[authorization] 见 [SiteLogins]。
     * [unprompted]：上次下载之后用户没有再碰过网页，不能让网页在免打扰时自己连续建任务。
     * [size] 不大于 0 时当作未知；播放清单的是清单自己的大小，不能当作内容的大小。
     */
    fun of(
        url: String,
        fileName: String?,
        kind: ResourceKind?,
        userAgent: String,
        cookies: String?,
        referer: String?,
        authorization: String? = null,
        unprompted: Boolean = false,
        size: Long? = null,
        form: PageReport.Form? = null,
    ): ExternalDownload {
        val login = cookies.orEmpty()
        val fits = login.length <= ExternalIntake.MAX_COOKIES_LEN
        return ExternalDownload(
            url = url,
            fileName = fileName.orEmpty(),
            cookies = if (fits) login else "",
            referrer = referer?.takeIf { it.length <= ExternalIntake.MAX_REFERRER_LEN }.orEmpty(),
            headers = buildMap {
                if (userAgent.isNotEmpty()) put(USER_AGENT, userAgent)
                if (authorization != null) put(AUTHORIZATION, authorization)
                // 网站常据此拒绝别处提交来的表单。
                if (form != null) put(ORIGIN, form.origin)
            },
            autoStart = false.takeIf { unprompted },
            hlsHint = kind == ResourceKind.Hls,
            // 缺了登录信息会下到错误的内容，由用户决定。
            hasUnusableRoutingContext = !fits,
            pageReferrerHint = true,
            fallbackUserAgentHint = true,
            size = size?.takeIf { it > 0 && kind?.isManifest != true },
            form = form?.body,
        )
    }

    /** 带着 Cookie 或网站账号。 */
    fun hasLogin(download: ExternalDownload): Boolean =
        download.cookies.isNotEmpty() || download.headers.keys.any { it.equals(AUTHORIZATION, ignoreCase = true) }

    /**
     * 由外壳自己写盘的文件（`blob:`、`data:` 等）叫什么。[names] 按可信程度排列，取第一个不为空的；没有扩展名时
     * 用 [extension]（由文件类型得出）补上。
     */
    fun pageFileName(names: List<String?>, extension: String?): String {
        val name = names.firstNotNullOfOrNull { chosenName(it, "") } ?: "download"
        val suffix = name.substringAfterLast('.', "")
        // `报表 2026.12` 里的数字不是扩展名。
        val complete = suffix.length <= MAX_SUFFIX_LEN && suffix.all(Char::isLetterOrDigit) && suffix.any(Char::isLetter)
        return if (complete || extension.isNullOrEmpty()) name else "$name.$extension"
    }

    /** 只有网页里才有的文件，等用户确认；[id] 也是取它用的凭据。[inAppFolder]：要提醒卸载时会一起删除。 */
    fun held(id: String, pageUrl: String?, name: String, size: Long, inAppFolder: Boolean): Map<String, Any?> =
        CaptureRequest(id, CaptureSource.Browser, emptyList()).toWire() +
            mapOf("referer" to pageUrl, "file" to mapOf("name" to name, "size" to size, "inAppFolder" to inAppFolder))

    /** 界面给出的名字，多半是网页标题：可能含路径分隔符，也可能没有扩展名。空白时为 null。 */
    fun chosenName(name: String?, url: String): String? {
        val clean = name.orEmpty().map { if (it == '/' || it == '\\' || it.isISOControl()) '_' else it }.joinToString("").trim()
        if (clean.isEmpty()) return null
        return ResourceKind.completeName(clean.take(ExternalIntake.MAX_NAME_LEN - MAX_SUFFIX_LEN), url)
    }

    /** 引擎取不到的内容：没有链接，只有原因 [text]；`referer` 是所在网页，供「用系统浏览器打开」。 */
    fun refused(id: String, pageUrl: String?, refusal: DownloadRefusal, text: String): Map<String, Any?> {
        val failure = Failure(BridgeException.Code.UNSUPPORTED, "the engine cannot fetch this content: $refusal", text)
        return CaptureRequest(id, CaptureSource.Browser, emptyList(), failure = failure).toWire() + ("referer" to pageUrl)
    }

    /** 浏览器默认的来源页规则：同源给完整地址，跨源只给来源，从 HTTPS 到 HTTP 不给。 */
    fun referer(target: String, page: String?): String? {
        val from = page?.let(BrowserLinks::originOf) ?: return null
        val to = BrowserLinks.originOf(target) ?: return null
        return when {
            from == to -> page.substringBefore('#')
            from.startsWith("https:") && to.startsWith("http:") -> null
            else -> "$from/"
        }
    }
}
