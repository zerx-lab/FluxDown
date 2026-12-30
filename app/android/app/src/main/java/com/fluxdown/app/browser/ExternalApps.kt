package com.fluxdown.app.browser

import android.content.ActivityNotFoundException
import android.content.Intent
import android.widget.Toast
import com.fluxdown.app.R
import com.fluxdown.app.i18n.str
import com.fluxdown.core.browser.BrowserLinks
import java.net.URISyntaxException

/** 网页要打开其他应用：先交给界面询问，用户同意后才启动。一次只留一个，新的取代旧的。 */
internal class ExternalApps(private val page: BrowserPage) {
    private class Pending(val id: String, val intent: Intent, val fallback: String?)

    private var pending: Pending? = null

    /** [mainFrame]：由网页自己发起，不是内嵌的框架（多为广告）。[byUser]：这次跳转由点按引起。 */
    fun ask(url: String, mainFrame: Boolean, byUser: Boolean) {
        val parsed = parse(url) ?: return
        val fallback = parsed.getStringExtra(FALLBACK)?.takeIf(BrowserLinks::isWebPage)
        val intent = restricted(parsed) ?: return
        val request = Pending(page.newId(), intent, fallback)
        pending = request
        // Android 11 起看不到没有声明过的应用，名称可能取不到，启动仍然有效。
        val manager = page.activity.packageManager
        val label = intent.resolveActivity(manager)?.let { manager.getActivityInfo(it, 0).loadLabel(manager).toString() }
        page.askExternal(request.id, intent.dataString ?: url, label, mainFrame, byUser)
    }

    fun answer(id: String, allow: Boolean) {
        val request = pending?.takeIf { it.id == id } ?: return
        pending = null
        if (!allow) return
        try {
            page.activity.startActivity(request.intent)
        } catch (_: ActivityNotFoundException) {
            unopened(request)
        } catch (_: SecurityException) {
            // 目标没有对外开放。
            unopened(request)
        }
    }

    private fun unopened(request: Pending) {
        if (request.fallback != null) {
            page.load(request.fallback)
        } else {
            Toast.makeText(page.activity, page.activity.str(R.string.appBrowserNoApp), Toast.LENGTH_LONG).show()
        }
    }

    private fun parse(url: String): Intent? = try {
        Intent.parseUri(url, Intent.URI_INTENT_SCHEME or Intent.URI_ANDROID_APP_SCHEME)
    } catch (_: URISyntaxException) {
        null
    }

    /**
     * 网页能决定的只有动作、地址与目标应用。去掉组件名、选择器、附加数据与授权标志，并要求目标声明可由网页打开，
     * 网页就不能借本应用的身份启动别人的内部界面。
     */
    private fun restricted(parsed: Intent): Intent? {
        if (parsed.`package` == page.activity.packageName) return null
        val data = parsed.data
        if (data != null && data.scheme?.lowercase() in LOCAL_SCHEMES) return null
        return Intent(parsed.action ?: Intent.ACTION_VIEW)
            .setData(data)
            .setPackage(parsed.`package`)
            .addCategory(Intent.CATEGORY_BROWSABLE)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }

    private companion object {
        const val FALLBACK = "browser_fallback_url"
        val LOCAL_SCHEMES = setOf("file", "content", "javascript", "data", "android.resource")
    }
}
