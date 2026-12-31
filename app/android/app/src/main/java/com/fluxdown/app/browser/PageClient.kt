package com.fluxdown.app.browser

import android.graphics.Bitmap
import android.net.http.SslCertificate
import android.net.http.SslError
import android.os.Handler
import android.os.Looper
import android.os.Message
import android.webkit.HttpAuthHandler
import android.webkit.RenderProcessGoneDetail
import android.webkit.SslErrorHandler
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import com.fluxdown.core.browser.BrowserLinks
import com.fluxdown.core.browser.Observation
import com.fluxdown.core.browser.ResourceKind
import com.fluxdown.core.browser.SiteLogins
import java.security.MessageDigest

/** 请求头的名字不分大小写。 */
internal fun Map<String, String>.header(name: String): String? =
    entries.firstOrNull { it.key.equals(name, ignoreCase = true) }?.value

/** 把 WebView 的加载回调交给 [page]。除 [shouldInterceptRequest] 外都在主线程。 */
internal class PageClient(private val page: BrowserPage) : WebViewClient() {
    private val main = Handler(Looper.getMainLooper())
    private var errorStatus: Pair<String, Int>? = null

    /** 只旁观，恒返回 null，不改写流量。在后台线程调用，按请求顺序转到主线程。 */
    override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
        val url = request.url.toString()
        val headers = request.requestHeaders.orEmpty()
        // 在请求发出之前当场记下，下载回调到达时才一定看得到。
        page.domain.partition(page.incognito).workers.requested(url, request.method)
        val document = request.isForMainFrame
        // 提交到内嵌框架的表单也可能换来一个文件。
        if (document || headers.header("Accept")?.startsWith("text/html") == true) {
            main.post { page.navigationStarting(url, request.method, document) }
        } else {
            // 绝大多数请求与下载无关，不打扰主线程。
            val kind = ResourceKind.of(url, null)
            if (kind != null && BrowserLinks.isWebPage(url)) {
                val seen = Observation(url, kind, referer = headers.header("Referer"))
                main.post { page.requested(seen) }
            }
        }
        return null
    }

    override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
        val url = request.url.toString()
        val handled = page.openLink(url, request.hasGesture(), request.isForMainFrame)
        if (!handled && request.isForMainFrame) page.retarget(url)
        return handled
    }

    override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) = page.committed(url)

    override fun doUpdateVisitedHistory(view: WebView, url: String, isReload: Boolean) = page.navigationChanged()

    override fun onPageFinished(view: WebView, url: String) {
        page.finished()
        errorStatus?.let { (failed, status) -> page.failIfBlank(status, failed) }
        errorStatus = null
    }

    override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
        if (!request.isForMainFrame) return
        val code = when (error.errorCode) {
            ERROR_HOST_LOOKUP -> "dns"
            ERROR_TIMEOUT -> "timeout"
            ERROR_CONNECT, ERROR_IO, ERROR_PROXY_AUTHENTICATION, ERROR_FAILED_SSL_HANDSHAKE -> "connect"
            else -> "other"
        }
        page.fail(code, error.description?.toString().orEmpty(), request.url.toString())
    }

    override fun onReceivedHttpError(view: WebView, request: WebResourceRequest, response: WebResourceResponse) {
        if (request.isForMainFrame) errorStatus = request.url.toString() to response.statusCode
    }

    override fun onReceivedSslError(view: WebView, handler: SslErrorHandler, error: SslError) {
        val host = BrowserLinks.hostOf(error.url)
        val certificate = digestOf(error)
        if (host != null && page.certificates.accepts(host, certificate)) {
            handler.proceed()
            return
        }
        handler.cancel()
        // 网页里的图片、脚本证书有误时只是不加载它们。
        if (host != null && page.isTarget(error.url)) page.certificateRefused(host, certificate, reason(error), error.url)
    }

    private fun digestOf(error: SslError): String {
        val encoded = SslCertificate.saveState(error.certificate)?.getByteArray("x509-certificate") ?: ByteArray(0)
        return MessageDigest.getInstance("SHA-256").digest(encoded).joinToString("") { "%02x".format(it) }
    }

    private fun reason(error: SslError) = when (error.primaryError) {
        SslError.SSL_EXPIRED -> "expired"
        SslError.SSL_NOTYETVALID -> "notYetValid"
        SslError.SSL_IDMISMATCH -> "hostMismatch"
        SslError.SSL_UNTRUSTED -> "untrusted"
        SslError.SSL_DATE_INVALID -> "dateInvalid"
        else -> "invalid"
    }

    override fun onReceivedHttpAuthRequest(view: WebView, handler: HttpAuthHandler, host: String, realm: String?) {
        val proxy = page.domain.engine.proxyLogin(host)
        when {
            // 同一组账号被拒绝过就不再重试。
            proxy != null && handler.useHttpAuthUsernamePassword() -> handler.proceed(proxy.username, proxy.password)
            proxy != null || !page.isInteractive -> handler.cancel()
            else -> signIn(handler, host)
        }
    }

    private fun signIn(handler: HttpAuthHandler, host: String) {
        val origin = SiteLogins.originOf(host, page.loginAddresses)
        // 又来询问，说明之前填的不对。
        origin?.let(page.logins::forget)
        page.prompts.signIn(host) { login ->
            if (login == null) {
                handler.cancel()
                return@signIn
            }
            origin?.let { page.logins.remember(it, login.first, login.second) }
            handler.proceed(login.first, login.second)
        }
    }

    override fun onFormResubmission(view: WebView, dontResend: Message, resend: Message) {
        if (!page.isInteractive) {
            dontResend.sendToTarget()
            return
        }
        page.prompts.resubmit { again -> (if (again) resend else dontResend).sendToTarget() }
    }

    /** 必须返回 true：否则系统会结束整个应用进程，下载随之中断。 */
    override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
        page.rendererGone(detail.didCrash())
        return true
    }
}
