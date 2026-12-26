package com.fluxdown.app

import android.app.Application
import android.content.res.Configuration
import com.fluxdown.app.data.SavedHosts
import com.fluxdown.app.data.StoredPrefs
import com.fluxdown.app.data.appDataStore
import com.fluxdown.app.data.readAtStart
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.ActivityTracker
import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.HostLinks
import com.fluxdown.app.host.HostOwner
import com.fluxdown.app.host.PrefsDomain
import com.fluxdown.app.host.domain
import com.fluxdown.app.host.hostDomains
import com.fluxdown.app.i18n.AppLocale
import com.fluxdown.app.system.LocalNetworkAccess
import kotlinx.coroutines.CoroutineExceptionHandler
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

/** 进程内唯一的依赖装配点。下载、通知、导出与更新检查都从这里启动，不依赖界面是否存在。 */
class FluxApplication : Application(), HostOwner {
    override lateinit var host: HostContext
        private set
    override lateinit var domains: List<HostDomain>
        private set
    override val calls = CallRegistry()

    override fun onCreate() {
        super.onCreate()
        AppDiagnostics.install(this)
        val failures = CoroutineExceptionHandler { _, error -> AppDiagnostics.failure("background work failed", error) }
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate + failures)
        val ui = ActivityTracker()
        registerActivityLifecycleCallbacks(ui)

        val devicePrefs = getSharedPreferences(StoredPrefs.FILE, MODE_PRIVATE)
        AppLocale.restore(this, devicePrefs)
        val saved = appDataStore.readAtStart()
        val roster = SavedHosts(appDataStore, saved)
        val localNetwork = LocalNetworkAccess(this, scope, ui)
        val links = HostLinks(this, scope, roster, ui, localNetwork)
        host = HostContext(this, scope, StoredPrefs(this, devicePrefs, appDataStore, saved), links, ui, localNetwork)

        domains = hostDomains(host, links, roster)
        for (domain in domains) domain.register(calls)
        for (domain in domains) domain.start()
        links.start()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        host.scope.launch { domain<PrefsDomain>().syncLocale() }
    }
}
