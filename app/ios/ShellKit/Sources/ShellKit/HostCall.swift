/// CONTRACT §3 的全部调用名。外壳逐个登记到界面上；没有领域实现的统一回 `unsupported`。
public enum HostCall: String, CaseIterable, Sendable {
    // 3.2 会话
    case sessionOpen = "session.open"
    case sessionClose = "session.close"
    case sessionRetry = "session.retry"
    case coreInvoke = "core.invoke"
    case hostUpdateOpen = "hostUpdate.open"
    case hostUpdateCheck = "hostUpdate.check"
    case hostUpdateInstall = "hostUpdate.install"
    case hostUpdateCancel = "hostUpdate.cancel"
    case hostUpdateClose = "hostUpdate.close"

    // 3.3 主机名册
    case hostsList = "hosts.list"
    case hostsAdd = "hosts.add"
    case hostsUpdate = "hosts.update"
    case hostsRemove = "hosts.remove"
    case hostsSetCurrent = "hosts.setCurrent"

    // 3.4 本设备偏好
    case prefsSet = "prefs.set"
    case secureAuthenticate = "secure.authenticate"
    case localeSet = "locale.set"

    // 3.5 文件与目录
    case filesOpen = "files.open"
    case filesOpenFolder = "files.openFolder"
    case filesShare = "files.share"
    case filesCanOpen = "files.canOpen"
    case filesPickDirectory = "files.pickDirectory"
    case filesListDirectories = "files.listDirectories"
    case filesCreateDirectory = "files.createDirectory"
    case filesCheckDirectory = "files.checkDirectory"
    case filesStorage = "files.storage"
    case filesPickTorrents = "files.pickTorrents"
    case filesSubmitTorrents = "files.submitTorrents"
    case filesReadText = "files.readText"
    case filesExportText = "files.exportText"
    case exportPickTree = "export.pickTree"
    case exportClearTree = "export.clearTree"
    case exportRetry = "export.retry"

    // 3.6 权限与系统设置
    case permissionStatus = "permission.status"
    case permissionRequest = "permission.request"
    case systemOpenSettings = "system.openSettings"
    case systemOpenUrl = "system.openUrl"
    /// 仅 Android。
    case systemLeave = "system.leave"
    case systemKeepAwake = "system.keepAwake"
    case systemBackground = "system.background"
    case tileRequest = "tile.request"
    case clipboardRead = "clipboard.read"
    case clipboardWrite = "clipboard.write"

    // 3.7 唤起
    case appReady = "app.ready"
    case captureDone = "capture.done"

    // 3.8 通知
    case notifyTest = "notify.test"

    // 3.9 应用更新
    case updateStatus = "update.status"
    case updateCheck = "update.check"
    case updateDownload = "update.download"
    case updateCancel = "update.cancel"
    case updateInstall = "update.install"
    case updateSetChannel = "update.setChannel"
    case updateSkip = "update.skip"

    // 3.10 局域网、图片、诊断
    case lanBrowseStart = "lan.browse.start"
    case lanBrowseStop = "lan.browse.stop"
    case imagePickAvatar = "image.pickAvatar"
    case imageAvatarData = "image.avatarData"
    case qrEncode = "qr.encode"
    case qrShare = "qr.share"
    case diagnosticsCollect = "diagnostics.collect"
    case diagnosticsExportLogs = "diagnostics.exportLogs"
    case diagnosticsSharedLogs = "diagnostics.sharedLogs"
    case diagnosticsPickSharedLogs = "diagnostics.pickSharedLogs"
    case logWrite = "log.write"

    // 3.11 内置浏览器（仅 Android）
    case browserAvailable = "browser.available"
    case browserFeatures = "browser.features"
    case browserDownload = "browser.download"
    case browserLinks = "browser.links"
    case browserConfigure = "browser.configure"
    case browserSetScripts = "browser.setScripts"
    case browserCloseTab = "browser.closeTab"
    case browserClearData = "browser.clearData"
    case browserSaveFile = "browser.saveFile"
    case browserDiscardFile = "browser.discardFile"
    case browserEntry = "browser.entry"
    case browserRequestDefault = "browser.requestDefault"
    case browserSetIcon = "browser.setIcon"

    // 3.13 插件界面（仅完整版）
    case pluginsStage = "plugins.stage"
    case pluginsStaged = "plugins.staged"
    case pluginsForget = "plugins.forget"
}

/// CONTRACT §3 中 iOS 外壳会发出的事件名。`export.changed`、`update.changed` 是 Android 专有，这里不列。
public enum HostEvent: String, Sendable {
    case wire
    case wireEnd = "wire.end"
    case hostUpdateStatus = "hostUpdate.status"
    case hostUpdateClosed = "hostUpdate.closed"
    case hostsChanged = "hosts.changed"
    case prefsChanged = "prefs.changed"
    case captureSettled = "capture.settled"
    case capture
    case open
    case lifecycle
    case notifyCompleted = "notify.completed"
    case lanFound = "lan.found"
}
