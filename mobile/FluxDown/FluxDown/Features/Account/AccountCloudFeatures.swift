import FluxDomain
import FluxUI
import SwiftUI

/// S2.6 云功能：配置同步（开关 / 状态 / 立即同步 / 同步范围树 / 待处理 / 覆盖与恢复 / 变更记录）+ 多设备协同（云连接状态、在线设备数、重连）。
/// 数据全部来自 `agent.sync` / `agent.sync.*` / `agent.cloudConnection` / `agent.session` 分区与快照里的云设备，无本地副本；
/// 旧主机没有 `agent.sync.scope` 时回退内置分组开关。
struct AccountCloudFeatures: View {
    @Environment(AppContainer.self) private var container
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let sections: AgentSections
    let session: AgentSessionDto?

    @State private var optimistic = OptimisticValues<String, Bool>()
    @State private var syncingNow = false
    @State private var reconnecting = false
    @State private var confirmingNewContent = false
    @State private var errorText: String?
    @State private var successCount = 0
    /// 范围树 / 待处理项与设置行云标记、订阅 / Webhook / 插件页共用一份。
    private var model: SyncScopeModel { container.syncScope }

    private static let syncKey = "sync"
    private static func scopeKey(_ group: SyncGroup) -> String { "scope.\(group.id.rawValue)" }

    /// 同步范围分组；store 构建不展示 P2P 三组（BT / BT 防吸血 / ED2K；主机上的取值不受影响）。
    private static var syncGroups: [SyncGroup] {
        #if FULL_FLAVOR
        return SyncRules.legacyGroups
        #else
        return SyncRules.legacyGroups.filter { $0.id != .bt && $0.id != .btGuard && $0.id != .ed2k }
        #endif
    }

    var body: some View {
        let state = container.store.state
        let readOnly = state.isReadOnly
        let loggedIn = session != nil
        let sync = sections.sync(state)
        let hasSync = state.has(HostCapability.agentSync)
        let active = loggedIn && sync.enabled

        if hasSync {
            Section {
                syncRow(sync: sync, loggedIn: loggedIn, readOnly: readOnly)
                if active {
                    syncNowRow(sync: sync, readOnly: readOnly)
                }
            } header: {
                Text(L("accountGroupCloudFeatures"))
            } footer: {
                VStack(alignment: .leading, spacing: 6) {
                    Text(L("accountCloudFeaturesDesc"))
                    if !container.host.isLocal {
                        // 控制远程主机时,同步页操作的是该主机的同步状态(不是本机)。
                        Text(L("syncHostLabel", ["name": container.host.localizedName]))
                            .lineLimit(2)
                            .truncationMode(.middle)
                    }
                    if let errorText { AccountErrorLabel(text: errorText) }
                }
            }
            if active {
                if model.legacy {
                    // 旧主机没有 `agent.sync.scope`：回退内置分组开关（设计 §2.8）。
                    if sync.pendingGeneration != nil {
                        newContentSection(readOnly: readOnly)
                    }
                    scopeSection(sync: sync, readOnly: readOnly)
                } else if model.tree != nil {
                    if !model.visiblePending.isEmpty {
                        pendingSection(readOnly: readOnly)
                    }
                    if sync.pendingGeneration != nil {
                        newContentSection(readOnly: readOnly)
                    }
                    scopeTreeSection(readOnly: readOnly)
                    bulkSection(readOnly: readOnly)
                } else if let loadError = model.loadErrorText {
                    scopeLoadFailedSection(loadError, readOnly: readOnly)
                }
            }
        }
        if state.has(HostCapability.agentRemoteTasks) {
            multiDeviceSection(state: state, loggedIn: loggedIn, readOnly: readOnly)
        }
    }

    // MARK: 配置同步

    private func syncRow(sync: SyncStatusDto, loggedIn: Bool, readOnly: Bool) -> some View {
        let phase = SyncRules.phase(sync)
        let status = loggedIn ? statusLine(sync: sync, phase: phase) : StatusLine(symbol: FluxSymbol.cloud, tone: .neutral, text: L("cloudSyncLoginRequired"))
        let binding = Binding(
            get: { optimistic.value(Self.syncKey, actual: sync.enabled) },
            set: { setSync($0) }
        )
        return Toggle(isOn: binding) {
            VStack(alignment: .leading, spacing: 4) {
                Text(L("cloudSyncTitle"))
                Label {
                    Text(status.text).fixedSize(horizontal: false, vertical: true)
                } icon: {
                    Image(systemName: status.symbol)
                        .symbolEffect(.pulse, isActive: phase == .syncing && !reduceMotion)
                }
                .font(.footnote)
                .foregroundStyle(status.tone.color)
            }
        }
        .disabled(readOnly || !loggedIn || optimistic.isPending(Self.syncKey))
        .onChange(of: sync.enabled) { optimistic.settle(Self.syncKey) }
    }

    private func syncNowRow(sync: SyncStatusDto, readOnly: Bool) -> some View {
        Button {
            syncNow()
        } label: {
            HStack(spacing: 8) {
                Text(L("cloudSyncNow"))
                Spacer(minLength: 8)
                if syncingNow { ProgressView() }
            }
            .contentShape(.rect)
        }
        .disabled(readOnly || sync.halted || syncingNow)
        .sensoryFeedback(.success, trigger: successCount)
    }

    /// 目录新增内容：确认前新项保持本机专属；确认后按各项默认范围加入同步，下方分组可再逐项调整。
    private func newContentSection(readOnly: Bool) -> some View {
        Section {
            VStack(alignment: .leading, spacing: 4) {
                Text(L("syncNewContentTitle")).font(.headline)
                Text(L("syncNewContentDesc"))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Button {
                confirmNewContent()
            } label: {
                HStack(spacing: 8) {
                    Text(L("syncNewContentConfirm"))
                    Spacer(minLength: 8)
                    if confirmingNewContent { ProgressView() }
                }
                .contentShape(.rect)
            }
            .disabled(readOnly || confirmingNewContent)
            .sensoryFeedback(.success, trigger: successCount)
        }
    }

    private func scopeSection(sync: SyncStatusDto, readOnly: Bool) -> some View {
        Section {
            ForEach(Self.syncGroups) { group in
                let state = group.state(localOnlyKeys: sync.localOnlyKeys)
                let key = Self.scopeKey(group)
                Toggle(
                    isOn: Binding(
                        get: { optimistic.value(key, actual: state == .sync) },
                        set: { _ in toggleScope(group, from: state) }
                    )
                ) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(L(group.labelKey))
                        if state == .mixed {
                            StatusBadge(text: L("syncScopeMixed"), tone: .warning)
                        }
                    }
                }
                .disabled(readOnly || optimistic.isPending(key))
                .accessibilityHint(state == .mixed ? L("syncScopeMixed") : "")
            }
        } header: {
            Text(L("syncScopeTitle"))
        } footer: {
            Text(L("syncScopeDesc"))
        }
        .onChange(of: sync.localOnlyKeys) {
            for group in Self.syncGroups { optimistic.settle(Self.scopeKey(group)) }
        }
    }

    // MARK: 同步范围树（v2）

    private func scopeTreeSection(readOnly: Bool) -> some View {
        Section {
            ForEach(model.groups) { group in
                groupRow(group, readOnly: readOnly)
            }
        } header: {
            Text(L("syncScopeTitle"))
        } footer: {
            VStack(alignment: .leading, spacing: 6) {
                Text(L("syncScopeDesc"))
                if let text = model.errorText { AccountErrorLabel(text: text) }
            }
        }
    }

    /// 分组行：整组开关 + 进入详情（逐项 / 集合策略 / 成员）。
    private func groupRow(_ group: SyncScopeGroupDto, readOnly: Bool) -> some View {
        let state = SyncScopeRules.groupState(group)
        let toggle = SyncScopeRules.groupToggle(group)
        let key = SyncScopeModel.groupKey(group)
        let title = SyncScopeRules.groupTitle(group.id).resolved
        let summary = SyncScopeRules.groupBadge(group)
        return HStack(spacing: 8) {
            Toggle(
                isOn: Binding(
                    get: { model.optimistic.value(key, actual: state == .sync) },
                    set: { _ in model.preferRequest = model.request(toggle, key: key, api: container.agent) }
                )
            ) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(title).lineLimit(2)
                    if state == .mixed || summary != nil {
                        HStack(spacing: 4) {
                            if state == .mixed { StatusBadge(text: L("syncScopeMixed"), tone: .warning) }
                            if let summary { StatusBadge(text: L(summary.labelKey), tone: summary.tone.badgeTone) }
                        }
                    }
                }
            }
            .disabled(readOnly || toggle == nil || model.optimistic.isPending(key))
            Button {
                model.detailGroup = group.id
            } label: {
                Image(systemName: "chevron.right")
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(.tertiary)
                    .frame(minWidth: 28, minHeight: 44)
                    .contentShape(.rect)
            }
            .buttonStyle(.borderless)
            .accessibilityLabel(title)
        }
    }

    /// 待处理项入口（补填凭据 / 新增内容确认 / 批量删除确认 …）。
    private func pendingSection(readOnly: Bool) -> some View {
        Section {
            Button {
                model.open(.pending)
            } label: {
                HStack(spacing: 8) {
                    Label {
                        Text(L("syncPendingTitle"))
                    } icon: {
                        Image(systemName: FluxSymbol.warning).foregroundStyle(Color.fdStatusWarningText)
                    }
                    Spacer(minLength: 8)
                    Text(model.visiblePending.count.formatted())
                        .font(.footnote)
                        .monospacedDigit()
                        .foregroundStyle(.secondary)
                    Image(systemName: "chevron.right")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(.tertiary)
                        .accessibilityHidden(true)
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .disabled(readOnly)
        }
    }

    /// 覆盖 / 恢复（先看清单再确认）与变更记录。
    private func bulkSection(readOnly: Bool) -> some View {
        Section {
            ForEach([SyncBulkKind.overwrite, .restore], id: \.self) { kind in
                Button {
                    model.planBulk(kind, api: container.agent)
                } label: {
                    HStack(spacing: 8) {
                        Text(L(kind.titleKey))
                        Spacer(minLength: 8)
                        if model.planning == kind { ProgressView() }
                    }
                    .contentShape(.rect)
                }
                .disabled(readOnly || model.planning != nil)
            }
            Button {
                model.open(.history)
            } label: {
                HStack(spacing: 8) {
                    Text(L("syncHistory"))
                    Spacer(minLength: 8)
                    Image(systemName: "chevron.right")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(.tertiary)
                        .accessibilityHidden(true)
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .disabled(readOnly)
        }
    }

    /// 范围树读取失败（不是旧主机）：给出原因与重试，而不是静默空白。
    private func scopeLoadFailedSection(_ text: String, readOnly: Bool) -> some View {
        Section {
            AccountErrorLabel(text: text)
            Button(L("mobileRetry")) {
                let api = container.agent
                Task { await model.load(api: api) }
            }
            .disabled(readOnly)
        }
    }

    // MARK: 多设备协同

    private func multiDeviceSection(state: HostState, loggedIn: Bool, readOnly: Bool) -> some View {
        let connection = sections.connection(state)
        let presenceKnown = CloudPresence.isKnown(connection, localReady: !readOnly)
        let online = state.cloudDevices.filter { !$0.isCurrent && $0.isOnline }.count
        return Section {
            Button {
                container.router.tab = .devices
            } label: {
                HStack(spacing: 12) {
                    SettingsTile(symbol: "network", color: .blue)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(L("multiDeviceTitle")).foregroundStyle(.primary)
                        Text(L("multiDeviceDesc"))
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: 8)
                    if loggedIn {
                        Text(presenceKnown ? L("devicesOnlineCount", ["count": online]) : L("devicePresenceUnknown"))
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .multilineTextAlignment(.trailing)
                    }
                    Image(systemName: "chevron.right")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(.tertiary)
                        .accessibilityHidden(true)
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityElement(children: .combine)

            if loggedIn {
                connectionRow(connection: connection, presenceKnown: presenceKnown, readOnly: readOnly)
            }
        } footer: {
            if loggedIn, !presenceKnown {
                Text(L("cloudConnectionStatusHint"))
            }
        }
    }

    private func connectionRow(connection: CloudConnectionDto?, presenceKnown: Bool, readOnly: Bool) -> some View {
        let labelKey = CloudPresence.labelKey(connection, localReady: !readOnly)
        let reasonText = connection?.lastErrorReason.flatMap { AccountRules.errorKey(forReason: $0) }.map { L($0) }
            ?? (connection?.lastError != nil ? L("accountErrorNetwork") : nil)
        return VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Image(systemName: presenceKnown ? FluxSymbol.success : FluxSymbol.cloud)
                    .foregroundStyle(presenceKnown ? Color.fdStatusSeedingText : Color.secondary)
                    .accessibilityHidden(true)
                Text(L(labelKey)).font(.subheadline)
                Spacer(minLength: 8)
                if !presenceKnown {
                    Button {
                        reconnect()
                    } label: {
                        HStack(spacing: 6) {
                            if reconnecting { ProgressView() }
                            Text(L("cloudConnectionRetry"))
                        }
                    }
                    .buttonStyle(.borderless)
                    .disabled(readOnly || reconnecting)
                }
            }
            if !readOnly, let reasonText { AccountErrorLabel(text: reasonText) }
        }
    }

    // MARK: 动作

    private func setSync(_ enabled: Bool) {
        let api = container.agent
        errorText = nil
        Task {
            let error = await optimistic.apply(Self.syncKey, enabled) { () async throws(HostError) in
                if enabled { try await api.syncEnable() } else { try await api.syncDisable() }
            }
            if let error { errorText = AccountText.error(error, context: .sync) }
        }
    }

    private func syncNow() {
        guard !syncingNow else { return }
        syncingNow = true
        errorText = nil
        let api = container.agent
        Task {
            defer { syncingNow = false }
            do throws(HostError) {
                try await api.syncNow()
                successCount += 1
            } catch {
                errorText = AccountText.error(error, context: .sync)
            }
        }
    }

    private func confirmNewContent() {
        guard !confirmingNewContent else { return }
        confirmingNewContent = true
        errorText = nil
        let api = container.agent
        Task {
            defer { confirmingNewContent = false }
            do throws(HostError) {
                try await api.syncAckGeneration()
                successCount += 1
            } catch {
                errorText = AccountText.error(error, context: .sync)
            }
        }
    }

    private func toggleScope(_ group: SyncGroup, from state: SyncGroup.State) {
        let params = group.toggleParams(from: state)
        let api = container.agent
        errorText = nil
        Task {
            let error = await optimistic.apply(Self.scopeKey(group), !params.localOnly) { () async throws(HostError) in
                try await api.syncSetLocalOnly(params)
            }
            if let error { errorText = AccountText.error(error, context: .sync) }
        }
    }

    /// 云连接未建立时重试：先请求立即重连，再刷新设备名册（同 Web `DevicesCard.refresh`）。
    private func reconnect() {
        guard !reconnecting else { return }
        reconnecting = true
        errorText = nil
        let api = container.agent
        Task {
            defer { reconnecting = false }
            do throws(HostError) {
                try await api.remoteReconnect()
                _ = try await api.deviceList()
                container.toasts.show(text: L("cloudConnectionRetryStarted"), tone: .success)
            } catch {
                container.toasts.show(text: AccountText.error(error), tone: .error)
            }
        }
    }

    // MARK: 状态行

    private struct StatusLine {
        nonisolated enum Tone {
            case neutral, accent, success, warning, failure

            var color: Color {
                switch self {
                case .neutral: .secondary
                case .accent: .accentColor
                case .success: .fdStatusSeedingText
                case .warning: .fdStatusWarningText
                case .failure: .fdStatusFailedText
                }
            }
        }

        let symbol: String
        let tone: Tone
        let text: String
    }

    private func statusLine(sync: SyncStatusDto, phase: SyncPhase) -> StatusLine {
        let reason = L(SyncRules.reasonKey(sync))
        switch phase {
        case .off:
            return StatusLine(
                symbol: FluxSymbol.cloud,
                tone: .neutral,
                text: L(BuildFlavor.key(full: "cloudSyncDesc", store: "cloudSyncDescGeneric"))
            )
        case .halted:
            return StatusLine(symbol: "pause.circle.fill", tone: .warning, text: L("cloudSyncStatusHalted", ["reason": reason]))
        case .error:
            return StatusLine(symbol: FluxSymbol.failure, tone: .failure, text: L("cloudSyncStatusError", ["reason": reason]))
        case .connecting:
            return StatusLine(symbol: FluxSymbol.cloud, tone: .neutral, text: L("cloudSyncStatusConnecting"))
        case .syncing:
            return StatusLine(symbol: FluxSymbol.syncing, tone: .accent, text: L("cloudSyncStatusSyncing"))
        case .synced:
            guard let at = sync.lastSyncedAtUnixMs else {
                return StatusLine(symbol: FluxSymbol.success, tone: .success, text: L("cloudSyncStatusSynced"))
            }
            let ago = SyncRules.ago(syncedAtMs: at, nowMs: AccountText.nowMs())
            return StatusLine(
                symbol: FluxSymbol.success,
                tone: .success,
                text: L("cloudSyncStatusSyncedAt", ["time": AccountText.syncAgo(ago)])
            )
        }
    }
}

// MARK: - 同步页的弹出与导航

extension View {
    /// 同步页的 sheet / 分组详情导航 / 取向询问。必须挂在账户页的 Form（非惰性）层：
    /// 挂在 Form 的某一行上，该行滚出屏幕后 SwiftUI 会丢掉这些修饰符。状态在 ``SyncScopeModel``。
    func syncPagePresentations() -> some View {
        modifier(SyncPagePresentations())
    }
}

private struct SyncPagePresentations: ViewModifier {
    @Environment(AppContainer.self) private var container

    func body(content: Content) -> some View {
        let model = container.syncScope
        content
            .sheet(item: Bindable(model).route) { route in
                SyncRouteSheet(route: route, model: model)
            }
            .navigationDestination(item: Bindable(model).detailGroup) { id in
                SyncScopeGroupPage(model: model, groupID: id)
            }
            .syncPreferDialog(Bindable(model).preferRequest) { request, prefer in
                model.apply(request.toggle, prefer: prefer, optimisticKey: request.optimisticKey, api: container.agent)
            }
    }
}
