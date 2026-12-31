package com.fluxdown.app.browser

import android.annotation.SuppressLint
import android.os.SystemClock
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.webkit.WebView
import androidx.activity.ComponentActivity

/** 报告触摸与滚动的 WebView。 */
@SuppressLint("ViewConstructor")
internal class PageView(activity: ComponentActivity, private val incognito: Boolean) : WebView(activity) {
    var onAct: (() -> Unit)? = null
    var onScroll: ((y: Int, atEnd: Boolean, byUser: Boolean) -> Unit)? = null
    private var touching = false

    /** 最近一次由用户引起的滚动。松手后的惯性滚动接连不断，一旦断开，之后的就是网页自己滚的。 */
    private var userScrollAt = 0L

    /**
     * 菜单与提示条的玻璃底要取网页的画面。没有自己的图层时，网页会在同一帧里按另一种尺寸再画一次，画面随之整片闪没。
     * NSH 只给它自带的 `<WebView>` 临时加图层，认不出这里的。不常驻：多一层，滚动与动画的每一帧都更慢。
     */
    fun setUnderGlass(on: Boolean) = setLayerType(if (on) LAYER_TYPE_HARDWARE else LAYER_TYPE_NONE, null)

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                touching = true
                onAct?.invoke()
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> touching = false
        }
        return super.onTouchEvent(event)
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (event.actionMasked == MotionEvent.ACTION_SCROLL) userScrollAt = SystemClock.uptimeMillis()
        return super.onGenericMotionEvent(event)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.action == KeyEvent.ACTION_DOWN) {
            userScrollAt = SystemClock.uptimeMillis()
            onAct?.invoke()
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        val connection = super.onCreateInputConnection(outAttrs)
        if (incognito) outAttrs.imeOptions = outAttrs.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        return connection
    }

    override fun onScrollChanged(l: Int, t: Int, oldl: Int, oldt: Int) {
        super.onScrollChanged(l, t, oldl, oldt)
        val now = SystemClock.uptimeMillis()
        val byUser = touching || now - userScrollAt < SCROLL_GAP_MS
        if (byUser) userScrollAt = now
        onScroll?.invoke(t, t + height >= computeVerticalScrollRange() - 1, byUser)
    }

    private companion object {
        const val SCROLL_GAP_MS = 150L
    }
}
