package com.fluxdown.app.browser

import android.os.SystemClock
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.browser.BrowserDownload
import com.fluxdown.core.browser.BrowserLink
import com.fluxdown.core.browser.BrowserLinks
import com.fluxdown.core.browser.ClickedDownload
import com.fluxdown.core.browser.ContentDisposition
import com.fluxdown.core.browser.DownloadRefusal
import com.fluxdown.core.browser.PageReport
import com.fluxdown.core.browser.RecentByUrl
import com.fluxdown.core.browser.RecentPosts
import com.fluxdown.core.browser.ResourceKind
import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.capture.IntentContent
import com.fluxdown.core.capture.IntentIntake
import com.fluxdown.core.capture.IntentRequest

/** 一个网页的下载：网页发起的、网页里点的下载链接，和界面里选中的。只在主线程使用。 */
internal class PageDownloads(private val page: BrowserPage) {
    private val domain get() = page.domain
    private val posts = RecentPosts()

    /** 这个网页提交过的表单，与点过的下载链接上写的文件名。 */
    private val forms = RecentByUrl<PageReport.Form>(MAX_RECENT)
    private val names = RecentByUrl<String>(MAX_RECENT)
    private val clicked = ClickedDownload()

    fun requested(url: String, method: String) = posts.requested(url, method)

    fun submitted(form: PageReport.Form) {
        forms[form.url] = form
    }

    fun named(url: String, name: String) {
        names[url] = name
        clicked.clicked(url, name, SystemClock.elapsedRealtime())
    }

    /** 地址栏或网页要打开一个下载链接（`magnet:` 一类）。 */
    fun openLink(url: String) {
        val request = IntentIntake.parse(IntentContent(action = "android.intent.action.VIEW", data = url))
        val downloads = (request as? IntentRequest.Links)?.downloads ?: return
        val target = page.opener ?: page
        page.touch.use()
        domain.capture.offerBrowser(listOf(downloads), page::closeIfBlank) { target.emitDownload(it.toWire()) }
    }

    /** WebView 交来的下载。[navigating]：顶层网页有一个发到网络上、还没换上来的跳转。 */
    fun started(url: String, disposition: String?, mime: String?, size: Long, navigating: Boolean) {
        val opener = page.opener
        val target = opener?.downloads ?: this
        val fromPage = target.deliver(url, disposition, mime, size, posted = url in posts, navigating, page::closeIfBlank)
        // 界面还不知道的窗口不用等处理完；要向网页取内容时留到取到为止，内容可能就在它里面。
        if (opener != null && page.announcedUrl == null && !fromPage) domain.discard(page)
    }

    /**
     * [done] 在下载已建好或已交给界面之后调用。
     * @return 内容是否要向网页取。
     */
    private fun deliver(
        url: String, disposition: String?, mime: String?, size: Long, posted: Boolean, navigating: Boolean, done: () -> Unit,
    ): Boolean {
        // 上次下载之后用户没有碰过网页：不让网页自己连续下载。
        val unprompted = !page.touch.use()
        val form = if (posted) recentForm(url) else null
        val name = disposition?.let(ContentDisposition::fileName)
        // 刚点过的链接由这一个下载认领；链接没有重定向时按地址就查得到。
        val redirected = clicked.take(url, SystemClock.elapsedRealtime())
        val linkName = names[url] ?: redirected
        // 每个下载都要问，这个地址的请求记录随之用掉。
        val synthesized = domain.partition(page.incognito).workers
            .synthesized(url, domain.engine.watchesWorkers, navigating, posted, downloadLink = linkName != null)
        // 简单的表单由引擎照样提交一次，其余的只有网页自己拿得到。
        when (BrowserLinks.refusal(url, if (posted && form?.body == null) "POST" else "GET")) {
            null -> if (synthesized) {
                // 服务器上没有这个文件，只能向网页取。
                domain.files.offer(page, url, listOf(name), mime, form = null, prompted = !unprompted, done)
                return true
            }
            DownloadRefusal.PostOnly if form == null -> {
                if (!unprompted) page.refuse(DownloadRefusal.PostOnly)
                done()
                return false
            }
            else -> {
                domain.files.offer(page, url, listOf(name), mime, form, prompted = !unprompted, done)
                return true
            }
        }
        val kind = ResourceKind.of(url, mime?.substringBefore(';')?.trim()?.lowercase()?.ifEmpty { null })
        val download = BrowserDownload.of(
            url, name ?: BrowserDownload.chosenName(linkName?.ifEmpty { null }, url), kind,
            page.view.settings.userAgentString, page.cookies.getCookie(url), BrowserDownload.referer(url, page.pageUrl),
            page.logins.authorization(url), unprompted, size, form,
        )
        domain.capture.offerBrowser(listOf(listOf(download)), done) { page.emitDownload(it.toWire()) }
        return false
    }

    /** 表单可能由打开这个窗口的网页提交。 */
    private fun recentForm(url: String): PageReport.Form? =
        forms[url] ?: domain.pagesLike(page).firstNotNullOfOrNull { it.downloads.forms[url] }

    /** 用户在资源列表或长按菜单里点了「下载」，或插件脚本要求下载（契约 `browser.download`）。 */
    fun selected(items: List<BrowserLink>) {
        val resolved = items.map { it.copy(url = page.press.image.resolve(it.url)) }.distinctBy { it.url }
        val (inMemory, links) = resolved.partition { BrowserLinks.refusal(it.url, "GET") != null }
        if (items.size > ExternalIntake.MAX_URLS || links.any { BrowserLinks.saveable(it.url) == null }) {
            throw BridgeException.invalid("items cannot be downloaded")
        }
        for (link in inMemory) {
            domain.files.offer(page, link.url, listOf(link.fileName), mime = null, form = null, prompted = true) {}
        }
        if (links.isEmpty()) return
        val userAgent = page.view.settings.userAgentString
        val downloads = links.map { (url, name, size, referer, headers) ->
            val known = page.resources.find(url)
            BrowserDownload.of(
                url, BrowserDownload.chosenName(name, url) ?: BrowserDownload.chosenName(known?.name, url),
                known?.kind ?: ResourceKind.of(url, null), userAgent, page.cookies.getCookie(url),
                BrowserDownload.referer(url, known?.referer ?: page.pageUrl), page.logins.authorization(url),
                // 只取一段的地址也会找到同一个资源，但那是这一段的大小。
                size = size ?: known?.takeIf { it.url == url }?.size,
                audioUrl = page.resources.soundtrackOf(url), suppliedReferer = referer, suppliedHeaders = headers,
            )
        }
        domain.capture.offerBrowser(downloads.map(::listOf)) { page.emitDownload(it.toWire()) }
    }

    private companion object {
        const val MAX_RECENT = 16
    }
}
