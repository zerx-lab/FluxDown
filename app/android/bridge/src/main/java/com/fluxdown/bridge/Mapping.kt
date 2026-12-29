package com.fluxdown.bridge

import com.fluxdown.core.host.CloudDevice
import com.fluxdown.core.host.HlsFragmentProgress
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostEvent
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSignal
import com.fluxdown.core.host.HostSnapshot
import com.fluxdown.core.host.LinkDevice
import com.fluxdown.core.host.RuntimeStats
import com.fluxdown.core.host.SelectionRequest
import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.host.TaskStatus
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.bool
import com.fluxdown.core.json.strOrNull
import com.fluxdown.core.update.AppUpdateSignal
import com.fluxdown.core.update.AppUpdateStatus
import com.fluxdown.core.update.ReleaseNote
import com.fluxdown.core.update.UpdateFailure
import com.fluxdown.core.update.UpdateManualReason
import com.fluxdown.core.update.UpdatePhase
import kotlinx.coroutines.CancellationException
import com.fluxdown.core.update.AppUpdateConfig as CoreUpdateConfig

/*
 * 生成的 `*Dto` 与 `:core` 模型的边界转换。外壳只要通知、前台服务、唤起与导出用到的字段，
 * 界面的完整数据走 wire 流，不在这里转换。
 */

private const val SECTION_PREFERENCES = "agent.preferences"
private const val SECTION_CLOUD_CONNECTION = "agent.cloudConnection"

/** 把绑定层的异常统一为 [HostException]；原生库加载失败同样转成可以展示的失败。 */
internal inline fun <T> guarded(block: () -> T): T = try {
    block()
} catch (e: FluxException) {
    throw e.toHost()
} catch (e: InvokeException) {
    throw e.toHost()
} catch (e: CancellationException) {
    throw e
} catch (e: IllegalStateException) {
    // 生成的对象已经释放。CancellationException 是它的子类，必须先接住。
    throw closed(e)
} catch (e: LinkageError) {
    throw HostException(HostErrorCode.Internal, message = "native engine unavailable: ${e.message}", cause = e)
}

internal fun FluxException.toHost(): HostException = when (this) {
    is FluxException.Rpc -> HostException(code.toCore(), reason, retryable, detail, this)
    is FluxException.Transport -> HostException(HostErrorCode.Unavailable, null, true, detail, this)
    is FluxException.Closed -> closed(this)
}

internal fun InvokeException.toHost(): HostException = when (this) {
    is InvokeException.Failed -> {
        val error = Json.parse(data)
        HostException(code.toCore(), error.strOrNull("reason"), error.bool("retryable"), detail, this, error)
    }
}

/** 会话已关闭，请求没有发出。不能归为 `cancelled`：那是用户取消，界面不提示。 */
@PublishedApi
internal fun closed(cause: Throwable) =
    HostException(HostErrorCode.Unavailable, retryable = true, message = "session closed", cause = cause)

private fun HostErrorDto.toHost() = HostException(code.toCore(), reason, retryable, message)

private fun ErrorCodeDto.toCore(): HostErrorCode = when (this) {
    ErrorCodeDto.PROTOCOL_INCOMPATIBLE -> HostErrorCode.ProtocolIncompatible
    ErrorCodeDto.UNAUTHORIZED -> HostErrorCode.Unauthorized
    ErrorCodeDto.INVALID_ARGUMENT -> HostErrorCode.InvalidArgument
    ErrorCodeDto.NOT_FOUND -> HostErrorCode.NotFound
    ErrorCodeDto.CONFLICT -> HostErrorCode.Conflict
    ErrorCodeDto.UNAVAILABLE -> HostErrorCode.Unavailable
    ErrorCodeDto.TIMEOUT -> HostErrorCode.Timeout
    ErrorCodeDto.CANCELLED -> HostErrorCode.Cancelled
    ErrorCodeDto.UNSUPPORTED -> HostErrorCode.Unsupported
    ErrorCodeDto.INTERNAL -> HostErrorCode.Internal
}

// ── 信号 ──

internal fun HostSignalDto.toCore(): HostSignal = when (this) {
    is HostSignalDto.Snapshot -> HostSignal.Snapshot(snapshot.toCore())
    is HostSignalDto.Event -> HostSignal.Event(event.toCore())
    is HostSignalDto.Stale -> HostSignal.Stale
    is HostSignalDto.Fatal -> HostSignal.Fatal(error.toHost())
}

private fun HostSnapshotDto.toCore() = HostSnapshot(
    tasksLoading = tasksLoading,
    tasks = tasks.map { it.toCore() },
    fragments = buildMap {
        for (item in runtime) item.hlsFragments?.let { put(item.taskId, it.toCore()) }
    },
    stats = stats.toCore(),
    selections = pendingSelections.map { it.toCore() },
    config = config,
    queueIds = queues.map { it.queueId },
    cloudDevices = cloudDevices.map { it.toCore() },
    linkDevices = linkDevices.map { it.toCore() },
    preferences = sections[SECTION_PREFERENCES],
    cloudConnection = sections[SECTION_CLOUD_CONNECTION],
)

private fun HostEventDto.toCore(): HostEvent = when (this) {
    is HostEventDto.TaskChanged -> HostEvent.TaskChanged(task.toCore())
    is HostEventDto.TaskDeleted -> HostEvent.TaskDeleted(taskId)
    is HostEventDto.TaskProgress -> HostEvent.TaskProgress(
        taskId = taskId,
        status = status,
        downloadedBytes = downloadedBytes,
        totalBytes = totalBytes,
        speedBps = speed,
        fileName = fileName,
        errorMessage = errorMessage,
    )
    is HostEventDto.TaskRuntimeChanged -> HostEvent.FragmentsChanged(runtime.taskId, runtime.hlsFragments?.toCore())
    is HostEventDto.RuntimeStatsChanged -> HostEvent.StatsChanged(stats.toCore())
    is HostEventDto.DaemonConnectionChanged -> HostEvent.DaemonConnectionChanged(connected)
    is HostEventDto.SelectionPending -> HostEvent.SelectionPending(request.toCore())
    is HostEventDto.SelectionResolved -> HostEvent.SelectionResolved(requestId)
    is HostEventDto.ConfigChanged -> HostEvent.ConfigChanged(values)
    is HostEventDto.QueuesChanged -> HostEvent.QueuesChanged(queues.map { it.queueId })
    is HostEventDto.CloudDevicesChanged -> HostEvent.CloudDevicesChanged(devices.map { it.toCore() })
    is HostEventDto.LinkedDevicesChanged -> HostEvent.LinkDevicesChanged(devices.map { it.toCore() })
    is HostEventDto.SectionChanged -> when (name) {
        SECTION_PREFERENCES -> HostEvent.PreferencesChanged(json)
        SECTION_CLOUD_CONNECTION -> HostEvent.CloudConnectionChanged(json)
        else -> HostEvent.Ignored
    }
    else -> HostEvent.Ignored
}

private fun TaskDto.toCore() = TaskInfo(
    taskId = taskId,
    fileName = fileName,
    saveDir = saveDir,
    status = TaskStatus.of(status),
    downloadedBytes = downloadedBytes,
    totalBytes = totalBytes,
    errorMessage = errorMessage,
    createdAt = createdAt,
    completedAt = completedAt,
    sharesAfterCompletion = TaskInfo.sharesAfterCompletion(url, seedingStatus),
)

private fun HlsFragmentProgressDto.toCore() = HlsFragmentProgress(written.toLong(), total.toLong())

private fun RuntimeStatsDto.toCore() = RuntimeStats(
    activeTasks = activeTasks.toInt(),
    pendingTasks = pendingTasks.toInt(),
    retryPendingTasks = retryPendingTasks.toInt(),
    localWork = localWorkCount.toInt(),
    totalDownloadBps = totalDownloadBps,
    totalUploadBps = totalUploadBps,
)

private fun SelectionRequestDto.toCore() = SelectionRequest(
    requestId = requestId,
    taskId = taskId,
    kind = when (kind) {
        is SelectionKindDto.FileExists -> SelectionRequest.Kind.FileExists
        is SelectionKindDto.Variant, is SelectionKindDto.Plugin -> SelectionRequest.Kind.Plugin
        is SelectionKindDto.Hls, is SelectionKindDto.Bt -> SelectionRequest.Kind.Other
    },
)

private fun CloudDeviceDto.toCore() = CloudDevice(deviceId, name, isOnline, isCurrent)

private fun LinkDeviceDto.toCore() = LinkDevice(fingerprint, name, online, revoked)

// ── 应用更新 ──

internal fun CoreUpdateConfig.toDto() = AppUpdateConfig(
    dataDir = dataDir,
    currentVersion = currentVersion,
    supportedAbis = supportedAbis,
    manualReason = manualReason?.toDto(),
)

internal fun AppUpdateStatusDto.toCore() = AppUpdateStatus(
    phase = phase.toCore(),
    currentVersion = currentVersion,
    channel = channel,
    latestVersion = latestVersion,
    hasUpdate = hasUpdate,
    manualReason = manualReason?.toCore(),
    assetName = assetName,
    assetSize = assetSize.toLong(),
    downloadedBytes = downloadedBytes.toLong(),
    installPending = installPending,
    downloadUrl = downloadUrl,
    releasePageUrl = releasePageUrl,
    notes = notes.map { ReleaseNote(it.version, it.publishedAt, it.body) },
    failure = failure?.toCore(),
    errorDetail = errorDetail,
    checkedAtMs = checkedAtMs.toLong(),
)

internal fun AppUpdateSignalDto.toCore(): AppUpdateSignal = when (this) {
    is AppUpdateSignalDto.Status -> AppUpdateSignal.Status(status.toCore())
    is AppUpdateSignalDto.InstallRequested -> AppUpdateSignal.InstallRequested(packagePath, version)
}

private fun UpdatePhaseDto.toCore(): UpdatePhase = when (this) {
    UpdatePhaseDto.IDLE -> UpdatePhase.Idle
    UpdatePhaseDto.CHECKING -> UpdatePhase.Checking
    UpdatePhaseDto.UP_TO_DATE -> UpdatePhase.UpToDate
    UpdatePhaseDto.AVAILABLE -> UpdatePhase.Available
    UpdatePhaseDto.DOWNLOADING -> UpdatePhase.Downloading
    UpdatePhaseDto.READY -> UpdatePhase.Ready
    UpdatePhaseDto.INSTALLING -> UpdatePhase.Installing
    UpdatePhaseDto.FAILED -> UpdatePhase.Failed
}

private fun UpdateManualReason.toDto(): UpdateManualReasonDto = when (this) {
    UpdateManualReason.ManagedPackage -> UpdateManualReasonDto.MANAGED_PACKAGE
    UpdateManualReason.NotWritable -> UpdateManualReasonDto.NOT_WRITABLE
    UpdateManualReason.NoAsset -> UpdateManualReasonDto.NO_ASSET
    UpdateManualReason.ElevationUnavailable -> UpdateManualReasonDto.ELEVATION_UNAVAILABLE
    UpdateManualReason.ReadOnlyLocation -> UpdateManualReasonDto.READ_ONLY_LOCATION
    UpdateManualReason.UnofficialBuild -> UpdateManualReasonDto.UNOFFICIAL_BUILD
    UpdateManualReason.Unsupported -> UpdateManualReasonDto.UNSUPPORTED
    UpdateManualReason.Unknown -> UpdateManualReasonDto.UNKNOWN
}

private fun UpdateManualReasonDto.toCore(): UpdateManualReason = when (this) {
    UpdateManualReasonDto.MANAGED_PACKAGE -> UpdateManualReason.ManagedPackage
    UpdateManualReasonDto.NOT_WRITABLE -> UpdateManualReason.NotWritable
    UpdateManualReasonDto.NO_ASSET -> UpdateManualReason.NoAsset
    UpdateManualReasonDto.ELEVATION_UNAVAILABLE -> UpdateManualReason.ElevationUnavailable
    UpdateManualReasonDto.READ_ONLY_LOCATION -> UpdateManualReason.ReadOnlyLocation
    UpdateManualReasonDto.UNOFFICIAL_BUILD -> UpdateManualReason.UnofficialBuild
    UpdateManualReasonDto.UNSUPPORTED -> UpdateManualReason.Unsupported
    UpdateManualReasonDto.UNKNOWN -> UpdateManualReason.Unknown
}

internal fun UpdateFailure.toDto(): UpdateFailureDto = when (this) {
    UpdateFailure.Network -> UpdateFailureDto.NETWORK
    UpdateFailure.Verify -> UpdateFailureDto.VERIFY
    UpdateFailure.Storage -> UpdateFailureDto.STORAGE
    UpdateFailure.Install -> UpdateFailureDto.INSTALL
    UpdateFailure.ElevationCancelled -> UpdateFailureDto.ELEVATION_CANCELLED
    UpdateFailure.InstallIncomplete -> UpdateFailureDto.INSTALL_INCOMPLETE
    UpdateFailure.Unknown -> UpdateFailureDto.UNKNOWN
}

private fun UpdateFailureDto.toCore(): UpdateFailure = when (this) {
    UpdateFailureDto.NETWORK -> UpdateFailure.Network
    UpdateFailureDto.VERIFY -> UpdateFailure.Verify
    UpdateFailureDto.STORAGE -> UpdateFailure.Storage
    UpdateFailureDto.INSTALL -> UpdateFailure.Install
    UpdateFailureDto.ELEVATION_CANCELLED -> UpdateFailure.ElevationCancelled
    UpdateFailureDto.INSTALL_INCOMPLETE -> UpdateFailure.InstallIncomplete
    UpdateFailureDto.UNKNOWN -> UpdateFailure.Unknown
}
