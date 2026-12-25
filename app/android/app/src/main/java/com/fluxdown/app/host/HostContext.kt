package com.fluxdown.app.host

import android.app.Application
import android.content.Context
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContract
import com.fluxdown.app.system.LocalNetworkAccess
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.notify.ExportActivity
import com.fluxdown.core.notify.LocalActivity
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostOccurrence
import com.fluxdown.core.store.HostState
import com.fluxdown.core.store.SavedHost
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.withTimeoutOrNull

/** 内嵌引擎的主机 id（契约 §3.2）。 */
const val LOCAL_HOST_ID = "local"

/** 各领域共用的依赖，进程内一份。 */
class HostContext(
    val app: Application,
    /** 应用级作用域，`Dispatchers.Main.immediate`；一个协程失败不影响其他协程。 */
    val scope: CoroutineScope,
    val prefs: DevicePrefs,
    val hosts: Hosts,
    val ui: AppUi,
    val localNetwork: LocalNetworkAccess,
) {
    /** 唤起或系统选择器交来、等待界面提交的种子文件。 */
    val torrents = TorrentStore()

    /** 正在进行的完成后复制；只由导出领域写入。 */
    val export = MutableStateFlow<ExportActivity?>(null)

    /** 本机引擎与导出的活动量，与当前主机无关。 */
    val localActivity: StateFlow<LocalActivity> =
        combine(hosts.local.state, export) { state, exporting -> LocalActivity.of(state, exporting) }
            .stateIn(scope, SharingStarted.Eagerly, LocalActivity.Idle)
}

/** 由 Application 实现；系统创建的组件（Service、Activity、磁贴）经 [host] 与 [domain] 取得依赖。 */
interface HostOwner {
    val host: HostContext
    val domains: List<HostDomain>
    val calls: CallRegistry
}

val Context.host: HostContext get() = (applicationContext as HostOwner).host

inline fun <reified T : HostDomain> Context.domain(): T =
    (applicationContext as HostOwner).domains.filterIsInstance<T>().single()

// ── 主机 ──

interface Hosts {
    /** 当前主机；正在连接或连接失败时也指向它。 */
    val current: StateFlow<HostLink>

    /** 本机主机：出现窗口或有人使用时启动，此后一直打开，与当前主机无关。 */
    val local: HostLink

    /** 本机与当前主机上发生的事，同一主机内有序。没有重放，在 [HostDomain.start] 里订阅。 */
    val notices: SharedFlow<HostNotice>

    /** 已保存的主机；没有这个 id 时为 null。 */
    fun saved(hostId: String): SavedHost?

    /** 界面持有的 `sessionId` 对应的主机；已关闭时抛 `unavailable`。 */
    fun link(sessionId: String): HostLink

    /** 已保存主机的访问密钥；主机不存在或密钥已不可读时为 null。不得写入日志。 */
    suspend fun accessKey(hostId: String): String?
}

/** 连接一台已保存主机要用的地址与密钥。主机不存在抛 `notFound`，密钥已不可读抛 `unauthorized`。不得写入日志。 */
internal suspend fun Hosts.credentials(hostId: String): Pair<String, String> {
    val endpoint = saved(hostId)?.endpoint ?: throw HostException(HostErrorCode.NotFound, message = "host not found")
    val key = accessKey(hostId) ?: throw HostException(HostErrorCode.Unauthorized, message = "access key is not readable")
    return endpoint to key
}

data class HostNotice(val hostId: String, val occurrence: HostOccurrence)

/** 一台主机的连接。断线重连、重新打开之后仍是同一个对象。 */
interface HostLink {
    val hostId: String

    /** 供通知与服务读取的精简状态，含活跃任务、主机设置与 `agent.preferences`。 */
    val state: StateFlow<HostState>

    /** 可以发送命令的会话；正在打开时等待，没有打开或已经结束时重新打开。失败时抛 [HostException]。 */
    suspend fun session(): HostSession

    /** 未完成或刚完成的任务；更早完成的为 null。 */
    suspend fun task(taskId: String): TaskInfo?
}

/** 等到主机可用；会话已经结束时重新打开，正在等待重连时立即再试。连接失败抛出原因，超时抛 `timeout`。 */
suspend fun HostLink.awaitLive(timeoutMillis: Long = 15_000): HostState {
    val settled = withTimeoutOrNull(timeoutMillis) {
        val session = session()
        if (state.value.connection == Connection.Stale) session.retryNow()
        state.first { it.connection == Connection.Live || it.connection is Connection.Failed }
    } ?: throw HostException(HostErrorCode.Timeout, retryable = true, message = "no response from host")
    (settled.connection as? Connection.Failed)?.let { throw it.error }
    return settled
}

// ── 本设备偏好 ──

/** 本设备偏好，键名与默认值沿用旧版本。界面与外壳读写同一份。 */
interface DevicePrefs {
    /** 全部偏好，进程启动时已经读入；值为 Boolean、String、Long 或 Double。 */
    val values: StateFlow<Map<String, Any>>

    /** 合并写入，null 删除该键。按调用顺序落盘后才返回，并向界面发送 `prefs.changed`。 */
    suspend fun set(changes: Map<String, Any?>)
}

fun DevicePrefs.bool(key: String, default: Boolean): Boolean = values.value[key] as? Boolean ?: default

fun DevicePrefs.string(key: String): String? = values.value[key] as? String

fun DevicePrefs.long(key: String): Long? = (values.value[key] as? Number)?.toLong()

// ── 界面 ──

/** 应用的前后台、当前 Activity 与全部界面。只在主线程使用。 */
interface AppUi {
    /** 有任一 Activity 可见。 */
    val foreground: StateFlow<Boolean>

    /** 主界面（`HomeActivity`）可见；不含外部下载确认窗与剪贴板窗口。 */
    val mainVisible: StateFlow<Boolean>

    /** 最近一个可见的 Activity，用来打开系统界面；应用在后台时为 null。 */
    val activity: ComponentActivity?

    /** 发给全部界面，用于状态类事件（`*.changed`）。还没加载完的界面稍后会收到。 */
    fun broadcast(event: String, data: Any?)

    /** 只发给可见并且就绪的主界面。@return 有没有这样的界面；没有时改用系统通知或 Toast。 */
    fun sendToVisible(event: String, data: Any?): Boolean

    /**
     * 打开系统选择器、权限请求等并等待结果。应用不在前台时抛 `unavailable`；
     * 等待期间 Activity 被销毁时抛 `cancelled`。同时发起的权限请求逐个询问。
     */
    suspend fun <I, O> launch(contract: ActivityResultContract<I, O>, input: I): O
}

/** 一个正在运行的 NSH 界面；销毁后失效。除 [send] 外只在主线程使用。 */
interface HostSurface {
    enum class Kind(val wire: String) {
        Main("main"),

        /** 外部下载确认窗。 */
        Capture("capture"),
    }

    val kind: Kind
    val activity: ComponentActivity

    /** 随界面销毁取消；界面引擎停机后重新载入时换成新的。 */
    val scope: CoroutineScope
    val visible: StateFlow<Boolean>

    /** 界面已经调用 `app.ready`。 */
    val ready: Boolean

    /** 只发给这个界面，任意线程可用。界面还没开始监听时由引擎保留。 */
    fun send(event: String, data: Any?)
}
