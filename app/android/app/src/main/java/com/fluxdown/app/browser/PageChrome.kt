package com.fluxdown.app.browser

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.net.Uri
import android.os.Message
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.webkit.ConsoleMessage
import android.webkit.GeolocationPermissions
import android.webkit.JsPromptResult
import android.webkit.JsResult
import android.webkit.PermissionRequest
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebView
import android.widget.FrameLayout
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.webkit.WebViewRenderProcess
import androidx.webkit.WebViewRenderProcessClient
import com.fluxdown.app.R
import com.fluxdown.app.i18n.str
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.browser.BrowserLinks
import kotlinx.coroutines.launch

/** 网页长时间没有响应时问用户要不要停掉它。 */
internal class HangWatch(private val page: BrowserPage) : WebViewRenderProcessClient() {
    override fun onRenderProcessUnresponsive(view: WebView, renderer: WebViewRenderProcess?) {
        // 停止之后由 [BrowserPage.rendererGone] 走崩溃恢复。
        if (renderer != null && page.isInteractive) page.prompts.unresponsive { renderer.terminate() }
    }

    override fun onRenderProcessResponsive(view: WebView, renderer: WebViewRenderProcess?) = page.prompts.responsive()
}

/** 网页要用到系统界面的部分：新窗口、全屏视频、选择文件、相机与位置。 */
internal class PageChrome(private val page: BrowserPage) : WebChromeClient() {
    private var fullscreen: Pair<View, CustomViewCallback>? = null
    private var permission: PermissionRequest? = null

    val isFullscreen: Boolean get() = fullscreen != null

    override fun onProgressChanged(view: WebView, newProgress: Int) = page.navigationChanged()

    override fun onReceivedTitle(view: WebView, title: String?) = page.navigationChanged()

    /** 控制台内容常带完整网址，不写进系统日志。 */
    override fun onConsoleMessage(message: ConsoleMessage): Boolean = true

    // ── 网页对话框：没有在显示的网页不能弹到别的界面上 ──

    override fun onJsAlert(view: WebView, url: String?, message: String?, result: JsResult): Boolean {
        script(url, message, cancelable = false, input = null, result) { result.confirm() }
        return true
    }

    override fun onJsConfirm(view: WebView, url: String?, message: String?, result: JsResult): Boolean {
        script(url, message, cancelable = true, input = null, result) { result.confirm() }
        return true
    }

    override fun onJsPrompt(view: WebView, url: String?, message: String?, defaultValue: String?, result: JsPromptResult): Boolean {
        script(url, message, cancelable = true, input = defaultValue.orEmpty(), result, result::confirm)
        return true
    }

    private fun script(
        url: String?, message: String?, cancelable: Boolean, input: String?, result: JsResult, accept: (String) -> Unit,
    ) {
        if (!page.isInteractive) {
            result.cancel()
            return
        }
        page.prompts.script(url?.let(BrowserLinks::hostOf), message, cancelable, input) { text ->
            if (text == null) result.cancel() else accept(text)
        }
    }

    /** 离开网页前的询问，不显示网页给的文字；用户不想再看这个网页的弹窗时直接离开。 */
    override fun onJsBeforeUnload(view: WebView, url: String?, message: String?, result: JsResult): Boolean {
        if (page.isInteractive && !page.prompts.guard.isMuted) {
            page.prompts.leave { leaves -> if (leaves) result.confirm() else result.cancel() }
        } else {
            result.confirm()
        }
        return true
    }

    // ── 新窗口 ──

    override fun onCreateWindow(view: WebView, isDialog: Boolean, isUserGesture: Boolean, resultMsg: Message): Boolean {
        if (!isUserGesture && !page.domain.allowsPopups) return false
        val transport = resultMsg.obj as? WebView.WebViewTransport ?: return false
        transport.webView = page.openWindow(isUserGesture).view
        resultMsg.sendToTarget()
        return true
    }

    override fun onCloseWindow(window: WebView) = page.closedByScript()

    // ── 全屏视频 ──

    override fun onShowCustomView(view: View, callback: CustomViewCallback) {
        if (fullscreen != null || !page.isInteractive) {
            callback.onCustomViewHidden()
            return
        }
        fullscreen = view to callback
        view.setBackgroundColor(Color.BLACK)
        view.keepScreenOn = true
        (page.activity.window.decorView as ViewGroup).addView(view, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        with(systemBars()) {
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsetsCompat.Type.systemBars())
        }
        page.fullscreenChanged(true)
    }

    override fun onHideCustomView() = exitFullscreen()

    fun exitFullscreen() {
        val (view, callback) = fullscreen ?: return
        fullscreen = null
        (view.parent as? ViewGroup)?.removeView(view)
        systemBars().show(WindowInsetsCompat.Type.systemBars())
        callback.onCustomViewHidden()
        page.fullscreenChanged(false)
    }

    private fun systemBars() = page.activity.window.let { WindowCompat.getInsetsController(it, it.decorView) }

    fun release() {
        exitFullscreen()
        permission = null
    }

    // ── 选择文件 ──

    override fun onShowFileChooser(view: WebView, callback: ValueCallback<Array<Uri>>, params: FileChooserParams): Boolean {
        val intent = params.createIntent()
        if (params.mode == FileChooserParams.MODE_OPEN_MULTIPLE) intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
        page.surface.scope.launch {
            // 不论结果如何都要回答，否则网页之后不能再选择文件。
            var picked = emptyList<Uri>()
            try {
                val result = page.domain.context.ui.launch(ActivityResultContracts.StartActivityForResult(), intent)
                if (result.resultCode == Activity.RESULT_OK) picked = result.data?.let(::pickedFiles).orEmpty()
            } catch (_: ActivityNotFoundException) {
                Toast.makeText(page.activity, page.activity.str(R.string.appBrowserNoPicker), Toast.LENGTH_LONG).show()
            } catch (_: BridgeException) {
                // 应用已不在前台：按没有选择处理。
            } finally {
                callback.onReceiveValue(picked.toTypedArray().ifEmpty { null })
            }
        }
        return true
    }

    /** 选择器可能是任意应用：只收别的应用提供的内容，不让它借网页上传本应用的私有文件。 */
    private fun pickedFiles(data: Intent): List<Uri> {
        val clip = data.clipData
        val uris = if (clip != null) (0 until clip.itemCount).mapNotNull { clip.getItemAt(it).uri } else listOfNotNull(data.data)
        return uris.filter { it.scheme == "content" && it.authority?.contains(page.activity.packageName) == false }
    }

    // ── 相机、麦克风、位置 ──

    override fun onPermissionRequest(request: PermissionRequest) {
        val camera = PermissionRequest.RESOURCE_VIDEO_CAPTURE in request.resources
        val microphone = PermissionRequest.RESOURCE_AUDIO_CAPTURE in request.resources
        if ((!camera && !microphone) || !page.isInteractive) {
            request.deny()
            return
        }
        val question = when {
            camera && microphone -> R.string.appBrowserAskCameraMicrophone
            camera -> R.string.appBrowserAskCamera
            else -> R.string.appBrowserAskMicrophone
        }
        val needed = listOfNotNull(
            Manifest.permission.CAMERA.takeIf { camera }, Manifest.permission.RECORD_AUDIO.takeIf { microphone },
        )
        permission = request
        ask(question, request.origin, needed) { granted ->
            // 网页已经撤回或离开。
            if (permission !== request) return@ask
            permission = null
            val resources = listOfNotNull(
                PermissionRequest.RESOURCE_VIDEO_CAPTURE.takeIf { Manifest.permission.CAMERA in granted },
                PermissionRequest.RESOURCE_AUDIO_CAPTURE.takeIf { Manifest.permission.RECORD_AUDIO in granted },
            )
            if (resources.isEmpty()) request.deny() else request.grant(resources.toTypedArray())
        }
    }

    override fun onPermissionRequestCanceled(request: PermissionRequest) {
        if (permission === request) permission = null
    }

    override fun onGeolocationPermissionsShowPrompt(origin: String, callback: GeolocationPermissions.Callback) {
        if (!page.isInteractive) {
            callback.invoke(origin, false, false)
            return
        }
        val needed = listOf(Manifest.permission.ACCESS_COARSE_LOCATION, Manifest.permission.ACCESS_FINE_LOCATION)
        ask(R.string.appBrowserAskLocation, Uri.parse(origin), needed) { granted ->
            // 只给大致位置也可以；不记住，下次再问。
            callback.invoke(origin, granted.isNotEmpty(), false)
        }
    }

    /**
     * 先问用户是否允许这个网站，再申请系统权限。[answer] 恰好调用一次，参数是得到的权限。
     * 用户拒绝过的，离开这个网站或自己刷新之前直接拒绝。
     */
    private fun ask(question: Int, origin: Uri, needed: List<String>, answer: (Set<String>) -> Unit) {
        val activity = page.activity
        val guard = page.prompts.guard
        val site = origin.toString()
        if (needed.any { guard.isDenied(site, it) }) {
            answer(emptySet())
            return
        }
        page.prompts.permission(activity.str(question, "site" to (origin.host ?: site))) { allowed ->
            if (!allowed) {
                needed.forEach { guard.deny(site, it) }
                answer(emptySet())
                return@permission
            }
            page.surface.scope.launch {
                var granted = emptySet<String>()
                var blocked = false
                try {
                    val missing = needed.filterNot(::isGranted)
                    // 询问前后系统都不要求解释，说明它没有再问用户。
                    val silent = missing.filterNot(activity::shouldShowRequestPermissionRationale)
                    if (missing.isNotEmpty()) {
                        page.domain.context.ui.launch(ActivityResultContracts.RequestMultiplePermissions(), missing.toTypedArray())
                    }
                    granted = needed.filter(::isGranted).toSet()
                    blocked = granted.isEmpty() && silent.any { !activity.shouldShowRequestPermissionRationale(it) }
                } catch (_: BridgeException) {
                    // 应用已不在前台，按拒绝处理。
                } finally {
                    answer(granted)
                }
                if (blocked && page.isInteractive) page.prompts.permissionBlocked()
            }
        }
    }

    private fun isGranted(name: String) =
        ContextCompat.checkSelfPermission(page.activity, name) == PackageManager.PERMISSION_GRANTED
}
