package com.fluxdown.app.host

import android.content.res.Configuration
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

/**
 * 承载一个 NSH 界面的 Activity。尺寸、密度、折叠与小窗变化由 NshView 跟随：清单声明了全部 `configChanges`，
 * Activity 不重建，这里也不缓存任何尺寸。
 */
abstract class NshActivity(private val kind: HostSurface.Kind) : ComponentActivity() {
    internal var nsh: NshSurface? = null
        private set

    protected val surface: HostSurface? get() = nsh

    private val appearance by lazy { WindowAppearance(this, kind) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        applyAppearance()
        lifecycleScope.launch {
            host.prefs.values.map { it[WindowAppearance.MODE] }.distinctUntilChanged().collect { applyAppearance() }
        }
    }

    /** 创建并载入界面；已经有时什么也不做。 */
    protected fun showSurface() {
        if (nsh != null) return
        val created = NshSurface(kind, this)
        nsh = created
        setContentView(created.view)
        created.load()
        created.setVisible(lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED))
        // 更高版本由 NshView 自己接收返回。
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) forwardBack(created)
    }

    /** 界面声明就绪之后再发给它。 */
    protected fun sendWhenReady(event: String, data: Any?) {
        nsh?.sendWhenReady(event, data)
    }

    override fun onStart() {
        super.onStart()
        nsh?.setVisible(true)
    }

    override fun onStop() {
        nsh?.setVisible(false)
        super.onStop()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        applyAppearance()
    }

    override fun onDestroy() {
        nsh?.close()
        nsh = null
        super.onDestroy()
    }

    private fun applyAppearance() = appearance.apply(host.prefs.string(WindowAppearance.MODE))

    private fun forwardBack(surface: NshSurface) {
        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    if (surface.view.handleBack()) return
                    isEnabled = false
                    onBackPressedDispatcher.onBackPressed()
                    isEnabled = true
                }
            },
        )
    }
}
