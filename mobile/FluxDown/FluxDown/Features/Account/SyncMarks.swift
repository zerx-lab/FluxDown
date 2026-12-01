import FluxDomain
import FluxUI
import SwiftUI

// 云同步 v2 的行内标记（设计 §6）：设置行云标记、订阅 / Webhook 的「已同步」徽标与凭据草稿占位行、
// 插件等待授权提示。数据来自 `AppContainer.syncScope`（`agent.sync.scope` + `agent.sync.pending`），
// 由各页的 ``View/syncScopeFeed()`` 在同步状态推送时读取（事件驱动，不轮询）。

// MARK: - 共享状态

/// 云同步对当前视图是否生效及其状态快照。
struct SyncActivity {
    /// 主机支持 `agent.sync`。
    let hasSync: Bool
    let loggedIn: Bool
    let readOnly: Bool
    let status: SyncStatusDto

    /// 已登录且已启用同步：行内标记只在此时出现。
    var active: Bool { hasSync && loggedIn && status.enabled }
}

extension AppContainer {
    func syncActivity() -> SyncActivity {
        let state = store.state
        return SyncActivity(
            hasSync: state.has(HostCapability.agentSync),
            loggedIn: accountSections.session(state) != nil,
            readOnly: state.isReadOnly,
            status: accountSections.sync(state)
        )
    }
}

extension SyncScopeModel {
    /// 设置行云标记的乐观键：单键与同步页的项开关同源（范围树到达即放手），多键按键集合。
    static func rowKey(_ keys: [String]) -> String {
        keys.count == 1 ? "item.\(keys[0])" : "row.\(keys.joined(separator: ","))"
    }
}

// MARK: - 范围树读取

extension View {
    /// 页面出现与同步状态推送时读取共享的范围树 / 待处理项（同一状态不重复读取；同步未启用时清空）。
    /// 页内有同步标记（设置行云标记、订阅 / Webhook 徽标）的页面都要挂；空闲时不读取，只在状态推送时读取。
    func syncScopeFeed() -> some View {
        modifier(SyncScopeFeed())
    }
}

private struct SyncScopeFeed: ViewModifier {
    @Environment(AppContainer.self) private var container

    func body(content: Content) -> some View {
        let activity = container.syncActivity()
        let key = SyncScopeModel.LoadKey(
            host: container.host, active: activity.active, live: !activity.readOnly, status: activity.status
        )
        content
            .task(id: key) {
                await container.syncScope.refresh(key, api: container.agent)
            }
    }
}

// MARK: - 设置行云标记

/// 设置行标题后的云标记（同步页同源）：已同步 = 云图标，本机专属 = 带斜线的云；点击切换该行的同步目录键，
/// 恢复同步时先问「哪一侧为准」。云同步未生效（未登录 / 未启用 / 主机不支持）时回退静态 ☁︎（`defaultSynced`）。
struct SettingsRowSyncMark: View {
    @Environment(AppContainer.self) private var container
    let syncKeys: [String]
    let defaultSynced: Bool

    @State private var preferRequest: SyncPreferRequest?

    var body: some View {
        let activity = container.syncActivity()
        let model = container.syncScope
        if activity.active,
           let mark = SyncScopeRules.rowMark(
               syncKeys: syncKeys, localOnlyKeys: Set(activity.status.localOnlyKeys), index: model.index
           ) {
            let key = SyncScopeModel.rowKey(syncKeys)
            let synced = model.optimistic.value(key, actual: mark.state == .synced)
            let tooltip = L(synced ? "syncRowToggleOn" : "syncRowToggleOff")
            Button {
                tap(mark, key: key)
            } label: {
                Image(systemName: synced ? FluxSymbol.cloud : FluxSymbol.cloudOff)
                    .font(.caption)
                    .foregroundStyle(.tertiary)
                    // 12pt 图标放大到可点的命中区，且不撑开行高。
                    .padding(10)
                    .contentShape(Rectangle())
                    .padding(-10)
            }
            .buttonStyle(.borderless)
            .disabled(activity.readOnly || model.optimistic.isPending(key))
            // 范围树已取到时标记按树判定，以树更新放手（多键行的 `row.*` 键不在树的结算范围内）；
            // 旧主机 / 树未到达时按 `localOnlyKeys`。只在对应来源更新时放手，避免先弹回旧值再跳到新值。
            .onChange(of: model.index) { if model.index.loaded { model.optimistic.settle(key) } }
            .onChange(of: activity.status.localOnlyKeys) { if !model.index.loaded { model.optimistic.settle(key) } }
            .help(tooltip)
            .accessibilityLabel(tooltip)
            .syncPreferDialog($preferRequest) { request, prefer in
                apply(request.toggle, prefer: prefer, key: request.optimisticKey)
            }
        } else if defaultSynced {
            SettingsSyncMark()
        }
    }

    private func tap(_ mark: SyncRowMark, key: String) {
        if mark.toggle.needsPrefer {
            preferRequest = SyncPreferRequest(toggle: mark.toggle, optimisticKey: key)
        } else {
            apply(mark.toggle, prefer: nil, key: key)
        }
    }

    private func apply(_ toggle: SyncScopeToggle, prefer: SyncPrefer?, key: String) {
        let model = container.syncScope
        let api = container.agent
        let toasts = container.toasts
        Task {
            if let failure = await model.toggleRow(toggle, prefer: prefer, key: key, api: api) {
                toasts.show(text: AccountText.error(failure, context: .sync), tone: .error)
            }
        }
    }
}

// MARK: - 订阅 / Webhook：同步徽标

extension SyncMemberMark {
    /// 徽标提示：最近写入的设备（没有记录时只说明已同步）。
    var tooltip: String {
        deviceName.map { L("syncPendingFrom", ["device": $0]) } ?? L("syncBadgeSynced")
    }
}

/// 「已同步」徽标：提示（指针悬停 / VoiceOver）带最近写入的设备名。
struct SyncMemberBadge: View {
    let mark: SyncMemberMark

    var body: some View {
        StatusBadge(text: L("syncBadgeSynced"), tone: .neutral, systemImage: FluxSymbol.cloud)
            .fixedSize()
            .help(mark.tooltip)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(L("syncBadgeSynced"))
            .accessibilityValue(mark.deviceName.map { L("syncPendingFrom", ["device": $0]) } ?? "")
    }
}

// MARK: - 订阅 / Webhook：凭据草稿

/// 别的设备新增、本机待补填凭据的成员：占位行（名称 + 说明 + 「补填」按钮）。
struct SyncDraftRow: View {
    let draft: SyncPendingDto
    let readOnly: Bool
    let onFill: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(SyncScopeRules.text(key: draft.key, label: draft.label).resolved)
                .font(.headline)
                .lineLimit(2)
                .truncationMode(.tail)
            Text(L("syncDraftRowHint"))
                .font(.footnote)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if let device = draft.sourceDevice, !device.isEmpty {
                Text(L("syncPendingFrom", ["device": device]))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Button(L("syncPendingFill"), action: onFill)
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(readOnly)
        }
        .padding(.vertical, 2)
        .accessibilityElement(children: .contain)
    }
}

extension View {
    /// 凭据草稿的补填 sheet：复用同步页待处理的补填表单（按草稿的共享字段预填），提交走 `agent.sync.acceptPending`。
    func syncDraftFillSheet(_ filling: Binding<SyncPendingDto?>) -> some View {
        modifier(SyncDraftFillSheet(filling: filling))
    }
}

private struct SyncDraftFillSheet: ViewModifier {
    @Environment(AppContainer.self) private var container
    @Binding var filling: SyncPendingDto?

    func body(content: Content) -> some View {
        content.sheet(item: $filling) { draft in
            SyncDraftFillContent(model: container.syncScope, pending: draft)
        }
    }
}

private struct SyncDraftFillContent: View {
    @Environment(\.dismiss) private var dismiss
    let model: SyncScopeModel
    let pending: SyncPendingDto

    var body: some View {
        NavigationStack {
            SyncPendingFillForm(model: model, pending: pending)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button(L("cancel")) { dismiss() }
                    }
                }
        }
        .presentationDetents([.medium, .large])
    }
}
