import FluxDomain
import Foundation
import Observation

nonisolated enum ThreadMode: Hashable { case auto, preset, custom }

/// 高级面板里已改动的分区（用于 N1 入口副标题与提示）。
nonisolated enum AdvancedItem: Hashable {
    case auth, proxy, userAgent, cookie, referrer, checksum, headers, tls
}

/// 一行自定义请求头；稳定 id 作为列表 key，输入不会因重排丢焦点。
nonisolated struct HeaderDraft: Identifiable, Hashable {
    let id: Int
    var key = ""
    var value = ""
}

/// N2：高级选项草稿。
@Observable
final class AdvancedState {
    var httpUser = ""
    var httpPassword = ""
    var saveSiteAuth = false
    var proxyChoice: ProxyChoice = .follow
    var proxyCustom = ""
    var uaPreset = taskUaDefault
    var userAgent = ""
    var cookie = ""
    var referrer = ""
    var checksumAlgo = defaultHashAlgorithm
    var checksumHex = ""
    var headers: [HeaderDraft] = []
    var ignoreTls = false
    @ObservationIgnored private var nextHeaderId = 0

    func addHeader() {
        headers.append(HeaderDraft(id: nextHeaderId))
        nextHeaderId += 1
    }

    /// 按“当前会被提交”的口径列出已改动分区；`single` = 本次只有一条链接（单条专属项才计入）。
    func modified(single: Bool, singleHttp: Bool) -> [AdvancedItem] {
        var items: [AdvancedItem] = []
        func blank(_ s: String) -> Bool { s.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        if singleHttp, !blank(httpUser) || !httpPassword.isEmpty { items.append(.auth) }
        if proxyChoice != .follow { items.append(.proxy) }
        if !blank(userAgent) { items.append(.userAgent) }
        if !blank(cookie) { items.append(.cookie) }
        if !blank(referrer) { items.append(.referrer) }
        if single, !blank(checksumHex) { items.append(.checksum) }
        if headers.contains(where: { !blank($0.key) }) { items.append(.headers) }
        if ignoreTls { items.append(.tls) }
        return items
    }

    func reset() {
        httpUser = ""
        httpPassword = ""
        saveSiteAuth = false
        proxyChoice = .follow
        proxyCustom = ""
        uaPreset = taskUaDefault
        userAgent = ""
        cookie = ""
        referrer = ""
        checksumAlgo = defaultHashAlgorithm
        checksumHex = ""
        headers = []
        ignoreTls = false
    }

    func headerMap() -> [String: String] {
        var map: [String: String] = [:]
        for h in headers {
            let key = h.key.trimmingCharacters(in: .whitespacesAndNewlines)
            if !key.isEmpty { map[key] = h.value.trimmingCharacters(in: .whitespacesAndNewlines) }
        }
        return map
    }
}

/// N1 表单状态。用 `init(prefill:state:)` 以主机配置作默认值；每次打开 Sheet 新建一份。
@Observable
final class NewDownloadForm {
    var urlText: String
    let allowsRecording: Bool
    private(set) var recordFlv = false

    var canChangeRecording: Bool {
        allowsRecording && targetId == nil && !submitting && probe == nil
            && urlText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && advanced.checksumHex.isEmpty
    }

    func setRecording(_ enabled: Bool) {
        guard canChangeRecording else { return }
        recordFlv = enabled
    }

    /// A recording bypasses URL deduplication. Never leave an unconfirmed request ready to resend.
    func consumeLostRecordingReceipt(_ error: HostError) -> Bool {
        guard recordFlv, error.reason == "rpcReplyLost" else { return false }
        urlText = ""
        return true
    }

    var saveDir: String
    // nil displays the suggestion. An empty draft stays editable until the field loses focus.
    private var renameDraft: String?
    var queueId: String
    var threadMode: ThreadMode
    var presetThreads: Int
    var customThreads: Int
    var submitting = false
    /// 点了提交但无有效链接：把空输入也标红。
    var showEmptyError = false
    /// 进行中的清单预解析（N5）：非 nil 时禁用提交，关闭 Sheet 时取消。
    var probe: ManifestProbe?
    /// 「下载到」所选远端目标的 ``DispatchTarget/id``；nil = 当前主机。
    var targetId: String?
    let confirmation: CaptureConfirmation?
    @ObservationIgnored private let capturedSources: [String: (capture: ExternalCapture, canDispatchManually: Bool)]
    var captureTargetEdited = false

    var captureUnreadableContext: Bool { confirmation?.unsupported == true }

    var inferredCaptureTarget: Bool { hasInferredCaptureTarget(entries) }

    private func hasInferredCaptureTarget(_ entries: [UrlEntry]) -> Bool {
        guard !captureTargetEdited, targetId != nil, targetId == confirmation?.targetId else { return false }
        return entries.contains { capturedSources[$0.url] != nil }
    }

    func mixesInferredTarget(with entries: [UrlEntry]) -> Bool {
        hasInferredCaptureTarget(entries) && entries.contains { capturedSources[$0.url] == nil }
    }

    func captureBlocksRemote(_ entries: [UrlEntry]) -> Bool {
        guard confirmation != nil else { return false }
        var containsCapturedSource = false
        for entry in entries {
            guard let source = capturedSources[entry.url] else { continue }
            if !source.canDispatchManually { return true }
            containsCapturedSource = true
        }
        return containsCapturedSource && (advanced.saveSiteAuth || entries.contains { !$0.checksum.isEmpty }
            || !advanced.modified(single: true, singleHttp: true).isEmpty)
    }

    static func blocksP2PSubmission(_ entries: [UrlEntry]) -> Bool {
        !P2PLink.supportsSubmission && entries.contains { P2PLink.isP2P($0.url) }
    }
    /// 远端保存目录（与 `saveDir` 各自保留，来回切换目标不互相覆盖）；空 = 目标设备默认目录。
    var remoteSaveDir = ""
    let advanced = AdvancedState()
    /// 「分类」选择器状态（自动 / 不分类 / 固定到某分类）；转移规则见 ``SaveDirCategoryState``。
    private(set) var categoryState: SaveDirCategoryState
    /// 第一条链接预测出的分类目录（nil = 未命中）；只用于触发器的「已匹配」文案。
    private(set) var predictedCategoryDir: String?
    private var captureCategoryOverride = false

    /// An explicit capture directory overrides routing for this form only.
    var categoryModeToRemember: SaveDirCategoryMode? {
        captureCategoryOverride ? nil : categoryState.mode
    }

    @ObservationIgnored private let initialSaveDir: String
    @ObservationIgnored private let initialQueueId: String

    init(prefill: String = "", state: HostState, confirmation: CaptureConfirmation? = nil) {
        self.confirmation = confirmation
        allowsRecording = confirmation == nil && prefill.isEmpty
        var sources: [String: (ExternalCapture, Bool)] = [:]
        if let confirmation {
            for capture in confirmation.captures {
                let canDispatch = capture.canDispatchManually
                for url in capture.sourceURLs { sources[url] = (capture, canDispatch) }
            }
        }
        capturedSources = sources
        targetId = confirmation?.targetId
        let cfg = state.config
        let queue = cfg["default_queue_id"].flatMap { id in state.queues.contains { $0.queueId == id } ? id : nil }
            ?? state.queues.first { $0.queueId == TaskQueue.main }?.queueId
            ?? state.queues.first?.queueId
            ?? ""
        let dir = (cfg["default_save_dir"] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let segments = Int(cfg["default_segments"] ?? "") ?? 0
        urlText = (confirmation?.prefill ?? prefill).trimmingCharacters(in: .whitespacesAndNewlines)
        saveDir = dir
        queueId = queue
        initialSaveDir = dir
        categoryState = SaveDirCategoryState(initialDir: dir)
        let options = SaveDirCategoryState.options(
            CustomCategoryDto.fromPreference(state.preferences[CustomCategoryDto.preferenceKey])
        )
        let mode = SaveDirCategoryMode.restored(from: state.preferences[SaveDirCategoryMode.preferenceKey], options: options)
        initialQueueId = queue
        threadMode = segments <= 0 ? .auto : (threadPresets.contains(segments) ? .preset : .custom)
        presetThreads = threadPresets.contains(segments) ? segments : 8
        customThreads = min(max(segments, 1), maxThreads)
        if let restoredDir = categoryState.select(mode, offered: dir, options: options, predicted: nil) {
            saveDir = restoredDir
        }
        if let confirmation, !confirmation.saveDir.isEmpty {
            captureCategoryOverride = true
            _ = categoryState.select(.noCategory, offered: dir, options: options, predicted: nil)
            saveDir = confirmation.saveDir
        }
    }

    var manualFilename: String? {
        guard let name = renameDraft?.trimmingCharacters(in: .whitespacesAndNewlines), !name.isEmpty else { return nil }
        return name
    }

    private func capturedFileName(for url: String) -> String? {
        guard let name = capturedSources[url]?.capture.fileName, !name.isEmpty else { return nil }
        return name
    }

    /// Mirror the engine's output name without changing the editable draft or request override.
    var recordingOutputName: String {
        guard let name = manualFilename else { return "live.flv" }
        return name.suffix(4).lowercased() == ".flv" ? name : name + ".flv"
    }

    func filenameText(for entry: UrlEntry) -> String {
        if recordFlv { return renameDraft ?? recordingOutputName }
        return renameDraft ?? capturedFileName(for: entry.url) ?? inferName(entry)
    }

    func editFilename(_ text: String, for entry: UrlEntry) {
        if text != filenameText(for: entry) { renameDraft = text }
    }

    func finishFilenameEditing() {
        if manualFilename == nil { renameDraft = nil }
    }

    var entries: [UrlEntry] {
        guard recordFlv else { return parseEntries(urlText).dedupe() }
        // Validate the whole input before any batch parsing or deduplication can discard extra lines.
        let raw = urlText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.contains(where: \.isWhitespace), let url = URLComponents(string: raw),
              let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https",
              url.host?.isEmpty == false, url.url != nil else { return [] }
        let direct = raw.hasPrefix(scheme) ? raw : scheme + raw.dropFirst(scheme.count)
        return [UrlEntry(url: direct)]
    }

    var segments: Int {
        switch threadMode {
        case .auto: 0
        case .preset: presetThreads
        case .custom: customThreads
        }
    }

    var saveDirValid: Bool { isValidSaveDir(saveDir) }

    /// 分类预测的输入签名（第一条链接的文件名 + 链接）；变化时重新预测并按「自动」规则跟随目录。
    var categoryPredictionKey: String {
        guard let first = entries.first else { return "" }
        return predictionName(for: first) + "\n" + first.url
    }

    private func predictionName(for entry: UrlEntry) -> String {
        if recordFlv { return recordingOutputName }
        return SaveDirCategoryState.predictionName(rename: renameDraft ?? "", entryFileName: capturedFileName(for: entry.url) ?? entry.fileName)
    }

    /// 预测第一条链接命中的分类目录（Rust `route_save_dir`，与建任务时同一套匹配）。
    private func predictCategoryDir(session: any HostSession) -> String? {
        guard let first = entries.first else { return nil }
        return session.categorySaveDir(fileName: predictionName(for: first), url: first.url)
    }

    /// 预测输入变化（含打开表单）：重算预测并按「自动」规则决定是否改写目录框。
    func followCategory(session: any HostSession) {
        let predicted = predictCategoryDir(session: session)
        predictedCategoryDir = predicted
        if let dir = categoryState.follow(dir: saveDir, offered: initialSaveDir, predicted: predicted) {
            saveDir = dir
        }
    }

    /// 用户在下拉里选了新模式：目录框立即改写（切回「自动」按当前输入重算）。
    func selectCategory(_ mode: SaveDirCategoryMode, options: [CustomCategoryDto], session: any HostSession) {
        let previousMode = categoryState.mode
        let predicted = predictCategoryDir(session: session)
        predictedCategoryDir = predicted
        if let dir = categoryState.select(mode, offered: initialSaveDir, options: options, predicted: predicted) {
            if categoryState.mode != previousMode { captureCategoryOverride = false }
            saveDir = dir
        }
    }

    /// 表单打开后分类被删除、隐藏或清空目录时，实际状态也回退自动，而非只改选择器文案。
    func reconcileCategory(options: [CustomCategoryDto], session: any HostSession) {
        if case let .category(id) = categoryState.mode, !options.contains(where: { $0.id == id }) {
            selectCategory(.auto, options: options, session: session)
        }
    }
    /// 保存目录文本框由用户编辑时调用；显式选择初始目录也必须关闭自动路由。
    func markSaveDirManual() {
        categoryState.markSaveDirManual()
    }

    /// 有未提交内容：关闭前需要确认。
    var isDirty: Bool {
        !urlText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || manualFilename != nil
            || saveDir != initialSaveDir
            || queueId != initialQueueId
            || targetId != nil
            || !remoteSaveDir.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || !advanced.modified(single: true, singleHttp: true).isEmpty
    }

    /// 当前选中的远端目标；目标已不在候选里（登出 / 解除配对）时回落到当前主机。
    func target(in targets: [DispatchTarget]) -> DispatchTarget? {
        guard let targetId else { return nil }
        if !captureTargetEdited, targetId == confirmation?.targetId, !inferredCaptureTarget { return nil }
        return DeviceRules.resolveTarget(id: targetId, in: targets)
    }

    /// 下发条目：单条链接时重命名优先于 `out=`；空名交给目标设备推断。
    /// 只带链接 / 文件名，线程、队列与高级选项只对当前主机有意义，不随下发。
    func dispatchItems() -> [DispatchItem] {
        guard !recordFlv else { return [] }
        let list = entries
        let renamed = list.count == 1 ? manualFilename : nil
        return list.map { entry in
            let name = renamed ?? capturedFileName(for: entry.url) ?? entry.fileName
            return DispatchItem(entry: entry, fileName: name.isEmpty ? nil : name)
        }
    }

    /// 只保留这些链接（下发部分失败时留下失败项以便重试，成功的不会被重复下发）。
    func retain(_ entries: [UrlEntry]) {
        urlText = entries.map { $0.toText() }.joined(separator: "\n")
    }

    /// 追加文本（粘贴 / 导入）；已有内容逐字保留。
    func appendText(_ text: String) {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !t.isEmpty else { return }
        if urlText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            urlText = t
        } else {
            var base = urlText
            while let last = base.last, last.isWhitespace { base.removeLast() }
            urlText = base + "\n" + t
        }
    }

    var recordingHeaderConflict: Bool {
        recordFlv && advanced.headers.contains { header in
            let key = header.key.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            return key == "range" || key == "if-range"
        }
    }

    /// 为每条链接构造请求。单条：重命名优先于 `out=`、面板校验值优先于 `checksum=`、附带 HTTP 认证。
    func buildRequests(startPaused: Bool, queue: String, manualProxy: String) -> [CreateTaskRequest] {
        guard !captureUnreadableContext else { return [] }
        let list = entries
        let single = list.count == 1
        let adv = advanced
        if recordFlv && (!single || targetId != nil || !adv.checksumHex.isEmpty || recordingHeaderConflict) { return [] }
        let proxy = adv.proxyChoice.wire(manualUrl: manualProxy, customUrl: adv.proxyCustom)
        let headers = adv.headerMap()
        let editedHeaderNames = confirmation != nil && !headers.isEmpty ? Set(headers.keys.map { $0.lowercased() }) : []
        let panelChecksum = single ? checksumSpec(algorithm: adv.checksumAlgo, hash: adv.checksumHex) : ""
        let authOk = single && Self.isHttpLike(list[0].url)
        let renamed = single ? manualFilename : nil
        let threadsOk = !recordFlv && Self.threadsApplicable(list)
        return list.map { e in
            let external = capturedSources[e.url]?.capture
            let effectiveHeaders: [String: String]
            if let external, !external.headers.isEmpty {
                if headers.isEmpty {
                    effectiveHeaders = external.headers
                } else {
                    var merged = headers
                    for (name, value) in external.headers where !editedHeaderNames.contains(name.lowercased()) {
                        merged[name] = value
                    }
                    effectiveHeaders = merged
                }
            } else {
                effectiveHeaders = headers
            }
            return CreateTaskRequest(
                url: e.url,
                fileName: renamed ?? capturedFileName(for: e.url) ?? e.fileName,
                saveDir: saveDir.trimmingCharacters(in: .whitespacesAndNewlines),
                segments: threadsOk ? Int32(segments) : 0,
                queueId: queue,
                startPaused: startPaused,
                cookies: adv.cookie.isEmpty ? external?.cookies ?? "" : adv.cookie.trimmingCharacters(in: .whitespacesAndNewlines),
                referrer: adv.referrer.isEmpty ? external?.referrer ?? "" : adv.referrer.trimmingCharacters(in: .whitespacesAndNewlines),
                userAgent: adv.userAgent.trimmingCharacters(in: .whitespacesAndNewlines),
                proxyUrl: proxy,
                checksum: panelChecksum.isEmpty ? e.checksum : panelChecksum,
                ignoreTlsErrors: adv.ignoreTls,
                headers: effectiveHeaders,
                httpUser: authOk ? adv.httpUser.trimmingCharacters(in: .whitespacesAndNewlines) : "",
                httpPassword: authOk ? adv.httpPassword : "",
                saveSiteAuth: authOk && adv.saveSiteAuth,
                offeredSaveDir: categoryState.offeredSaveDir(dir: saveDir, initial: initialSaveDir)
            )
        }
    }

    /// 放弃进行中的清单预解析（用户取消 / 关闭 Sheet）。
    func cancelProbe() {
        probe?.cancel()
        probe = nil
    }

    /// 已成功创建的链接从文本框移除（部分失败时保留失败项以便重试，避免重复创建）。
    func removeUrls(_ done: Set<String>) {
        guard !done.isEmpty else { return }
        urlText = entries.filter { !done.contains($0.url) }.map { $0.toText() }.joined(separator: "\n")
    }

    static func isHttpLike(_ url: String) -> Bool {
        let p = protocolOf(url)
        return p == .http || p == .hls
    }

    /// 全是磁力 / eD2K：线程数不适用。
    static func threadsApplicable(_ entries: [UrlEntry]) -> Bool {
        entries.isEmpty || entries.contains { e in
            let p = protocolOf(e.url)
            return p != .bt && p != .ed2k
        }
    }
}
