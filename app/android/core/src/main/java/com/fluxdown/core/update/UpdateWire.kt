package com.fluxdown.core.update

import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.jsonObject

/** 枚举的协议拼写：首字母小写，与 `UpdateStatusDto` 一致。 */
val UpdateFailure.wire: String get() = lowerCamel(name)

/**
 * 契约 §3.9 的 `AppUpdateStatus`。
 *
 * @param channel 用户选定的渠道；首次检查之前以及切换渠道后检查失败时，状态里的还是旧值。
 * @param installerClosed 已交给安装程序、它的界面已关闭，而应用没有被替换。
 */
fun AppUpdateStatus.toWire(channel: String, installerClosed: Boolean): JsonValue.Obj = jsonObject(
    "phase" to lowerCamel(phase.name),
    "currentVersion" to currentVersion,
    "channel" to channel,
    "latestVersion" to latestVersion,
    "hasUpdate" to hasUpdate,
    "manualReason" to manualReason?.let { lowerCamel(it.name) },
    "assetName" to assetName,
    "assetSize" to assetSize,
    "downloadedBytes" to downloadedBytes,
    "installPending" to installPending,
    "downloadUrl" to downloadUrl,
    "releasePageUrl" to releasePageUrl,
    "notes" to notes.map { mapOf("version" to it.version, "publishedAt" to it.publishedAt, "body" to it.body) },
    "failure" to failure?.wire,
    "errorDetail" to errorDetail,
    "checkedAtMs" to checkedAtMs,
    "installerClosed" to installerClosed,
)

private fun lowerCamel(name: String): String = name.replaceFirstChar { it.lowercaseChar() }
