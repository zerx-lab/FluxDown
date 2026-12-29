package com.fluxdown.app.plugins

import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.HostSurface
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.CallArgs
import com.fluxdown.core.plugins.PluginSpace
import com.fluxdown.core.plugins.PluginStore
import com.fluxdown.core.plugins.StagedFile
import com.longbridge.nsh.NshComponent
import com.longbridge.nsh.NshComponentContext
import java.io.File
import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** 插件界面（契约 §3.13）：插件包落盘、存储归属，以及原生组件 `fluxdown.plugin`。 */
internal class PluginDomain(private val context: HostContext) : HostDomain {
    private val store by lazy {
        PluginStore(File(context.app.cacheDir, DIRECTORY), File(context.app.filesDir, DIRECTORY))
    }

    /** 落盘与删除串行。 */
    private val io = Dispatchers.IO.limitedParallelism(1)

    private val components = LinkedHashSet<PluginComponent>()

    /** 本进程复制过的随包运行时（APK 更新会重启进程）。只在 [io] 上访问。 */
    private val installed = HashSet<String>()

    override fun register(calls: CallRegistry) {
        calls.on("plugins.stage") { args -> stage(args) }
        calls.on("plugins.staged") { args ->
            val key = args.string("key")
            mapOf("staged" to withContext(io) { store.staged(key) })
        }
        calls.on("plugins.forget") { args -> forget(args.strings("scopes")) }
    }

    override fun start() {
        context.scope.launch(io) { store.purge() }
    }

    fun component(component: NshComponentContext, surface: HostSurface): NshComponent =
        PluginComponent(component, surface, this).also { components += it }

    fun released(component: PluginComponent) {
        components -= component
    }

    /** 系统返回交给正在显示的插件界面，后出现的优先。@return 有没有界面处理了它。 */
    fun back(surface: HostSurface): Boolean =
        components.toList().asReversed().any { it.surface === surface && it.handleBack() }

    fun space(scope: String): PluginSpace = store.space(scope)

    /** 组件要载入的入口脚本（[app] 是 `portable` 或落盘包的 key），同时建好 [space]。 */
    suspend fun prepare(app: String, space: PluginSpace, scope: String): File = withContext(io) {
        val entry = if (app == PORTABLE) {
            runtime(PORTABLE)
        } else {
            store.entry(app) ?: throw BridgeException.notFound("plugin package")
        }
        store.create(space, scope)
        entry
    }

    fun release(space: PluginSpace) {
        if (space.temporary != null) context.scope.launch(io) { store.release(space) }
    }

    private suspend fun stage(args: CallArgs) {
        val key = args.string("key")
        val entry = args.string("entry")
        val base = args.stringOrNull("base")
        if (base != null && base != GPUI) throw BridgeException.invalid("unknown base")
        val files = args.objects("files").map { StagedFile(it.string("path"), it.string("encoding"), it.string("data")) }
        val inUse = components.mapNotNullTo(HashSet()) { it.app }
        withContext(io) {
            store.stage(key, entry, files, base?.let { runtime(it).parentFile }, inUse)
        }
    }

    private suspend fun forget(scopes: List<String>) {
        // 还开着的界面先停下，免得删完又写回来。
        components.toList().filter { it.belongsTo(scopes) }.forEach { it.remove() }
        withContext(io) { store.forget(scopes) }
    }

    /** 随包运行时 [name] 在缓存里的入口脚本：引擎只从文件读源码形式的包。 */
    private fun runtime(name: String): File {
        if (name in installed) store.runtime(name)?.let { return File(it, PluginStore.BUNDLE) }
        return store.installRuntime(name) { copyAssets("$ASSETS/$name", it) }.also { installed += name }
    }

    private fun copyAssets(path: String, target: File) {
        val assets = context.app.assets
        val children = assets.list(path).orEmpty()
        if (children.isEmpty()) {
            assets.open(path).use { input -> target.outputStream().use { input.copyTo(it) } }
            return
        }
        if (!target.mkdirs()) throw IOException("cannot create a plugin runtime directory")
        for (child in children) copyAssets("$path/$child", File(target, child))
    }

    companion object {
        const val COMPONENT = "fluxdown.plugin"

        /** 私有目录与缓存目录下的子目录名。 */
        private const val DIRECTORY = "plugins"

        /** 随包运行时在 APK 资产里的位置，由 `app/scripts/build-ui.ts` 产出。 */
        private const val ASSETS = "nsh/plugins"
        private const val PORTABLE = "portable"
        private const val GPUI = "gpui"
    }
}
