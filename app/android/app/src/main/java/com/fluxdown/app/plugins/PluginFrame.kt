package com.fluxdown.app.plugins

import android.content.Context
import android.os.Build
import android.view.View
import android.widget.FrameLayout
import android.window.OnBackInvokedCallback
import android.window.OnBackInvokedDispatcher
import androidx.annotation.RequiresApi

/**
 * 插件界面的容器：只让最上面那一页的插件引擎接系统返回。被别的页面盖住时它的视图仍在窗口里、仍算可见，
 * 而引擎自己会去接返回，所以由界面用 [active] 说明。
 */
internal class PluginFrame(context: Context) : FrameLayout(context) {
    @get:RequiresApi(Build.VERSION_CODES.TIRAMISU)
    @set:RequiresApi(Build.VERSION_CODES.TIRAMISU)
    private var gate: BackGate? = null
    private val hide = Runnable { setChildVisibility(View.INVISIBLE) }

    var active = true
        set(value) {
            if (field == value) return
            field = value
            when {
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU -> gate?.open = value
                value -> {
                    removeCallbacks(hide)
                    setChildVisibility(View.VISIBLE)
                }
                // 引擎按自己是否可见决定接不接返回；等新页面盖满再隐藏，转场里不露空白。
                else -> postDelayed(hide, COVERED_MS)
            }
        }

    /** Android 13 起引擎向窗口登记返回回调，经这里转交。 */
    @RequiresApi(Build.VERSION_CODES.TIRAMISU)
    override fun findOnBackInvokedDispatcherForChild(child: View, requester: View): OnBackInvokedDispatcher? {
        val window = super.findOnBackInvokedDispatcherForChild(child, requester) ?: return null
        // 换了窗口时，引擎已在离开旧窗口时注销。
        return gate?.takeIf { it.window === window } ?: BackGate(window, active).also { gate = it }
    }

    /** 已被盖住才载入完成的引擎，同样不能接返回。 */
    override fun onViewAdded(child: View) {
        super.onViewAdded(child)
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU && !active) child.visibility = View.INVISIBLE
    }

    private fun setChildVisibility(visibility: Int) {
        for (index in 0 until childCount) getChildAt(index).visibility = visibility
    }

    private companion object {
        const val COVERED_MS = 600L
    }
}

@RequiresApi(Build.VERSION_CODES.TIRAMISU)
private class BackGate(val window: OnBackInvokedDispatcher, open: Boolean) : OnBackInvokedDispatcher {
    private val callbacks = LinkedHashMap<OnBackInvokedCallback, Int>()

    var open = open
        set(value) {
            if (field == value) return
            field = value
            for ((callback, priority) in callbacks) {
                if (value) window.registerOnBackInvokedCallback(priority, callback)
                else window.unregisterOnBackInvokedCallback(callback)
            }
        }

    override fun registerOnBackInvokedCallback(priority: Int, callback: OnBackInvokedCallback) {
        callbacks[callback] = priority
        if (open) window.registerOnBackInvokedCallback(priority, callback)
    }

    override fun unregisterOnBackInvokedCallback(callback: OnBackInvokedCallback) {
        if (callbacks.remove(callback) != null && open) window.unregisterOnBackInvokedCallback(callback)
    }
}
