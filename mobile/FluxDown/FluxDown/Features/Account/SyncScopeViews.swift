import FluxDomain
import FluxUI
import SwiftUI

// 云同步 v2 的界面构件：分组详情页（逐项 / 集合策略 / 成员）、取向询问、待处理 / 补填、覆盖 / 恢复确认、变更记录。
// 状态与动作见 `SyncScopeModel`；纯规则与文案键见 FluxDomain `SyncScopeRules`。
// 项名 / 订阅名 / 设备名都是用户数据：一律限行截断，不撑开行。

// MARK: - 取向询问

extension View {
    /// 「哪一侧为准？」：从本机专属恢复同步时先选取向（用本机 / 用云端 / 取消）。
    func syncPreferDialog(
        _ request: Binding<SyncPreferRequest?>,
        onChoose: @escaping (SyncPreferRequest, SyncPrefer) -> Void
    ) -> some View {
        confirmationDialog(
            L("syncPreferTitle"),
            isPresented: Binding(
                get: { request.wrappedValue != nil },
                set: { if !$0 { request.wrappedValue = nil } }
            ),
            titleVisibility: .visible,
            presenting: request.wrappedValue
        ) { value in
            Button(L("syncPreferLocal")) { onChoose(value, .local) }
            Button(L("syncPreferCloud")) { onChoose(value, .cloud) }
            Button(L("cancel"), role: .cancel) {}
        } message: { _ in
            Text(L("syncPreferDesc"))
        }
    }
}

// MARK: - 状态徽标与项行

/// 项名（限两行）+ 可选状态徽标。
private struct SyncItemTitle: View {
    let title: String
    let badge: SyncBadge?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title)
                .lineLimit(2)
                .truncationMode(.tail)
            if let badge {
                StatusBadge(text: L(badge.labelKey), tone: badge.tone.badgeTone)
            }
        }
    }
}

/// 设置项 / 集合范围 / 集合成员的开关行。
private struct SyncItemRow: View {
    @Environment(AppContainer.self) private var container
    let model: SyncScopeModel
    let item: SyncScopeItemDto
    let readOnly: Bool
    @Binding var preferRequest: SyncPreferRequest?

    var body: some View {
        let key = SyncScopeModel.itemKey(item)
        Toggle(
            isOn: Binding(
                get: { model.optimistic.value(key, actual: item.synced) },
                set: { _ in preferRequest = model.request(SyncScopeRules.itemToggle(item), key: key, api: container.agent) }
            )
        ) {
            SyncItemTitle(title: SyncScopeRules.text(item).resolved, badge: SyncScopeRules.badge(item))
        }
        .disabled(readOnly || !SyncScopeRules.isToggleable(item) || model.optimistic.isPending(key))
    }
}

// MARK: - 分组详情页

struct SyncScopeGroupPage: View {
    @Environment(AppContainer.self) private var container
    let model: SyncScopeModel
    let groupID: String

    @State private var preferRequest: SyncPreferRequest?
    /// 待确认开启「同时同步凭据」的集合与开关（确认后才写入）。
    @State private var enableRequest: PolicyEnableRequest?

    private var readOnly: Bool { container.store.state.isReadOnly }

    var body: some View {
        Form {
            if let group = model.group(groupID) {
                if showsGroupToggle(group) { groupToggleSection(group) }
                let settings = group.items.filter { $0.kind != .collection }
                if !settings.isEmpty {
                    Section {
                        ForEach(settings) { item in
                            SyncItemRow(model: model, item: item, readOnly: readOnly, preferRequest: $preferRequest)
                        }
                    }
                }
                ForEach(group.items.filter { $0.kind == .collection }) { collection in
                    collectionSections(collection)
                }
            }
            if let errorText = model.errorText {
                Section { AccountErrorLabel(text: errorText) }
            }
        }
        .navigationTitle(SyncScopeRules.groupTitle(groupID).resolved)
        .navigationBarTitleDisplayMode(.inline)
        .syncPreferDialog($preferRequest) { request, prefer in
            model.apply(request.toggle, prefer: prefer, optimisticKey: request.optimisticKey, api: container.agent)
        }
        .alert(
            L("syncCredentialsConfirmTitle"),
            isPresented: Binding(
                get: { enableRequest != nil },
                set: { if !$0 { enableRequest = nil } }
            ),
            presenting: enableRequest
        ) { request in
            Button(L("syncCredentialsConfirmAction"), role: .destructive) {
                model.setPolicy(request.collection, field: request.field, value: true, api: container.agent)
            }
            Button(L("cancel"), role: .cancel) {}
        } message: { _ in
            Text(L("syncCredentialsConfirmBody"))
        }
        .onDisappear { model.clearError() }
    }

    /// 只有一个集合范围的分组（订阅 / Webhook），分组开关与集合开关是同一件事，不重复展示。
    private func showsGroupToggle(_ group: SyncScopeGroupDto) -> Bool {
        group.items.count > 1 || group.items.first?.kind != .collection
    }

    private func groupToggleSection(_ group: SyncScopeGroupDto) -> some View {
        let state = SyncScopeRules.groupState(group)
        let key = SyncScopeModel.groupKey(group)
        return Section {
            Toggle(
                isOn: Binding(
                    get: { model.optimistic.value(key, actual: state == .sync) },
                    set: { _ in preferRequest = model.request(SyncScopeRules.groupToggle(group), key: key, api: container.agent) }
                )
            ) {
                SyncItemTitle(
                    title: SyncScopeRules.groupTitle(group.id).resolved,
                    badge: state == .mixed ? SyncBadge(labelKey: "syncScopeMixed", tone: .warning) : nil
                )
            }
            .disabled(readOnly || SyncScopeRules.groupToggle(group) == nil || model.optimistic.isPending(key))
        }
    }

    @ViewBuilder
    private func collectionSections(_ collection: SyncScopeItemDto) -> some View {
        Section {
            SyncItemRow(model: model, item: collection, readOnly: readOnly, preferRequest: $preferRequest)
            if collection.synced, SyncScopeRules.isToggleable(collection) {
                ForEach(SyncScopeRules.policyFields(forCollection: collection.key), id: \.self) { field in
                    policyRow(collection, field)
                }
            }
        }
        if !collection.children.isEmpty {
            Section {
                ForEach(collection.children) { member in
                    SyncItemRow(model: model, item: member, readOnly: readOnly || !collection.synced, preferRequest: $preferRequest)
                }
            }
        }
    }

    private func policyRow(_ collection: SyncScopeItemDto, _ field: SyncPolicyField) -> some View {
        let key = SyncScopeModel.policyKey(collection, field)
        let actual = SyncScopeRules.policy(of: collection).value(field)
        return Toggle(
            isOn: Binding(
                get: { model.optimistic.value(key, actual: actual) },
                set: { value in
                    if value, field.needsEnableConfirmation {
                        enableRequest = PolicyEnableRequest(collection: collection, field: field)
                    } else {
                        model.setPolicy(collection, field: field, value: value, api: container.agent)
                    }
                }
            )
        ) {
            VStack(alignment: .leading, spacing: 2) {
                Text(L(field.labelKey))
                    .font(.subheadline)
                    .fixedSize(horizontal: false, vertical: true)
                if let descriptionKey = field.descriptionKey {
                    Text(L(descriptionKey))
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        .disabled(readOnly || model.optimistic.isPending(key))
    }
}

/// 待确认的「由关到开」策略开关。
private struct PolicyEnableRequest {
    let collection: SyncScopeItemDto
    let field: SyncPolicyField
}

// MARK: - sheet 路由

struct SyncRouteSheet: View {
    let route: SyncRoute
    let model: SyncScopeModel

    var body: some View {
        switch route.sheet {
        case .pending: SyncPendingSheet(model: model)
        case .history: SyncHistorySheet(model: model)
        case let .bulk(kind, plan): SyncBulkSheet(model: model, kind: kind, plan: plan)
        }
    }
}

// MARK: - 待处理

private struct SyncPendingSheet: View {
    @Environment(AppContainer.self) private var container
    @Environment(\.dismiss) private var dismiss
    let model: SyncScopeModel

    @State private var busyID: String?
    @State private var errorText: String?
    @State private var filling: SyncPendingDto?
    @State private var successCount = 0

    var body: some View {
        NavigationStack {
            List {
                ForEach(model.visiblePending) { item in
                    row(item)
                }
                if let errorText {
                    Section { AccountErrorLabel(text: errorText) }
                }
            }
            .navigationTitle(L("syncPendingTitle"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(L("close")) { dismiss() }
                }
            }
            .navigationDestination(item: $filling) { item in
                SyncPendingFillForm(model: model, pending: item)
            }
            .onChange(of: model.visiblePending.isEmpty) { _, empty in
                if empty { dismiss() }
            }
        }
        .presentationDetents([.medium, .large])
        .sensoryFeedback(.success, trigger: successCount)
    }

    private func row(_ item: SyncPendingDto) -> some View {
        let busy = busyID == item.id
        return VStack(alignment: .leading, spacing: 6) {
            Text(SyncScopeRules.text(key: item.key, label: item.label).resolved)
                .font(.headline)
                .lineLimit(2)
            Text(L(SyncScopeRules.titleKey(item.kind)))
                .font(.subheadline)
                .foregroundStyle(.secondary)
            if let device = item.sourceDevice, !device.isEmpty {
                Text(device)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            if !item.members.isEmpty {
                Text(item.members.joined(separator: " · "))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(4)
            }
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) { actionButtons(item, busy: busy) }
                VStack(alignment: .leading, spacing: 8) { actionButtons(item, busy: busy) }
            }
            .padding(.top, 2)
        }
        .padding(.vertical, 2)
    }

    @ViewBuilder
    private func actionButtons(_ item: SyncPendingDto, busy: Bool) -> some View {
        ForEach(SyncScopeRules.actions(for: item), id: \.self) { action in
            Button(role: action == .bulk(.follow) ? .destructive : nil) {
                perform(item, action)
            } label: {
                Text(L(SyncScopeRules.actionKey(action))).fixedSize(horizontal: false, vertical: true)
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .disabled(busyID != nil)
        }
        if busy { ProgressView() }
    }

    private func perform(_ item: SyncPendingDto, _ action: SyncPendingAction) {
        let api = container.agent
        let id = item.id
        switch action {
        case .fill: filling = item
        case .accept: run(item) { () async throws(HostError) in try await api.syncAcceptPending(SyncAcceptPendingParams(id: id)) }
        case .dismiss: run(item) { () async throws(HostError) in try await api.syncDismissPending(id: id) }
        case let .bulk(kind):
            run(item) { () async throws(HostError) in
                try await api.syncAcceptPending(SyncAcceptPendingParams(id: id, bulkDelete: kind))
            }
        }
    }

    private func run(_ item: SyncPendingDto, work: @escaping @Sendable () async throws(HostError) -> Void) {
        guard busyID == nil else { return }
        busyID = item.id
        errorText = nil
        let api = container.agent
        Task {
            defer { busyID = nil }
            if let failure = await model.run(api: api, work) {
                errorText = AccountText.error(failure, context: .sync)
            } else {
                successCount += 1
            }
        }
    }
}

/// 补填凭据：只列 `missingFields`（按待处理项的共享字段预填）；地址必填且须为 http(s)，其余空白字段忽略。
/// 同步页的待处理 sheet 与订阅 / Webhook 页的草稿 sheet 共用。
struct SyncPendingFillForm: View {
    @Environment(AppContainer.self) private var container
    @Environment(\.dismiss) private var dismiss
    let model: SyncScopeModel
    let pending: SyncPendingDto

    @State private var inputs: [String: String]
    @State private var busy = false
    @State private var errorText: String?
    @State private var successCount = 0

    init(model: SyncScopeModel, pending: SyncPendingDto) {
        self.model = model
        self.pending = pending
        _inputs = State(initialValue: SyncScopeRules.pendingPrefill(pending))
    }

    var body: some View {
        Form {
            Section {
                VStack(alignment: .leading, spacing: 4) {
                    Text(SyncScopeRules.text(key: pending.key, label: pending.label).resolved)
                        .font(.headline)
                        .lineLimit(2)
                    Text(L(SyncScopeRules.titleKey(pending.kind)))
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                    if let device = pending.sourceDevice, !device.isEmpty {
                        Text(device)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
            }
            Section {
                ForEach(SyncScopeRules.pendingFields(pending)) { field in
                    fieldRow(field)
                }
            } footer: {
                if let errorText { AccountErrorLabel(text: errorText) }
            }
            if SyncScopeRules.offersUrlHasNoCredentials(pending) {
                Section {
                    Button(L("syncPendingUrlNoCredentials")) { save(urlHasNoCredentials: true) }
                        .disabled(busy)
                }
            }
        }
        .navigationTitle(L("syncPendingFill"))
        .navigationBarTitleDisplayMode(.inline)
        .interactiveDismissDisabled(busy)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                if busy {
                    ProgressView()
                } else {
                    Button(L("confirm")) { save() }
                }
            }
        }
        .sensoryFeedback(.success, trigger: successCount)
    }

    private func fieldRow(_ field: SyncPendingField) -> some View {
        let binding = Binding(
            get: { inputs[field.name] ?? "" },
            set: {
                inputs[field.name] = $0
                errorText = nil
            }
        )
        let title = field.label.resolved
        return VStack(alignment: .leading, spacing: 4) {
            Text(title)
                .font(.footnote)
                .foregroundStyle(.secondary)
            Group {
                if field.isMultiline {
                    TextField(placeholder(field), text: binding, axis: .vertical)
                        .lineLimit(3...8)
                        .font(field.kind == .providerConfig ? .body.monospaced() : .body)
                } else {
                    TextField(placeholder(field), text: binding)
                        .keyboardType(field.kind == .url || field.kind == .proxyUrl ? .URL : .default)
                }
            }
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .privacySensitive()
            .disabled(busy)
            .accessibilityLabel(title)
        }
    }

    private func placeholder(_ field: SyncPendingField) -> String {
        switch field.kind {
        case .url: L("rssUrlHint")
        case .proxyUrl: L("proxyRuleProxyUrlPlaceholder")
        case .providerConfig: L("rssProviderConfigPlaceholder")
        case .cookies, .other: ""
        }
    }

    /// `urlHasNoCredentials`：同样提交补填的字段（地址必填），并声明该地址不含凭据，agent 随后让地址正常上云。
    private func save(urlHasNoCredentials: Bool = false) {
        guard !busy else { return }
        switch SyncScopeRules.pendingValues(pending, inputs: inputs) {
        case let .failure(error):
            errorText = L(error.messageKey)
        case let .success(values):
            busy = true
            errorText = nil
            let api = container.agent
            let params = urlHasNoCredentials
                ? SyncAcceptPendingParams.urlHasNoCredentials(id: pending.id, values: values)
                : SyncAcceptPendingParams(id: pending.id, values: values)
            Task {
                defer { busy = false }
                let failure = await model.run(api: api) { () async throws(HostError) in
                    try await api.syncAcceptPending(params)
                }
                if let failure {
                    errorText = AccountText.error(failure, context: .sync)
                } else {
                    successCount += 1
                    dismiss()
                }
            }
        }
    }
}

// MARK: - 覆盖 / 恢复确认

private struct SyncBulkSheet: View {
    @Environment(AppContainer.self) private var container
    @Environment(\.dismiss) private var dismiss
    let model: SyncScopeModel
    let kind: SyncBulkKind
    let plan: SyncBulkPlanDto

    @State private var busy = false
    @State private var errorText: String?
    @State private var successCount = 0

    /// 本构建可展示的清单（隐藏分组的键只影响展示）。
    private var visible: SyncBulkPlanDto { SyncScopeRules.visibleChanges(plan, hidden: SyncScopeModel.hiddenGroups) }

    var body: some View {
        let groups = SyncScopeRules.groupedChanges(visible)
        NavigationStack {
            Form {
                if groups.isEmpty {
                    Section { Text(L("syncBulkEmpty")).foregroundStyle(.secondary) }
                } else {
                    Section {
                        Text(L("syncBulkConfirmTitle")).font(.headline)
                    }
                    ForEach(groups, id: \.action) { group in
                        Section {
                            ForEach(group.changes) { change in
                                Text(SyncScopeRules.text(key: change.key, label: change.label).resolved)
                                    .lineLimit(2)
                                    .truncationMode(.tail)
                            }
                        } header: {
                            Text(L(SyncScopeRules.actionKey(group.action)))
                                .foregroundStyle(group.action == .delete ? Color.fdStatusFailedText : Color.secondary)
                        }
                    }
                }
                if let errorText {
                    Section { AccountErrorLabel(text: errorText) }
                }
            }
            .accountSheetToolbar(
                title: L(kind.titleKey),
                confirmTitle: L("syncBulkConfirm"),
                canConfirm: !visible.changes.isEmpty,
                busy: busy,
                onCancel: { dismiss() },
                onConfirm: apply
            )
        }
        .presentationDetents([.medium, .large])
        .sensoryFeedback(.success, trigger: successCount)
    }

    private func apply() {
        guard !busy else { return }
        busy = true
        errorText = nil
        let api = container.agent
        Task {
            defer { busy = false }
            if let failure = await model.applyBulk(kind, api: api) {
                errorText = AccountText.error(failure, context: .sync)
            } else {
                successCount += 1
                dismiss()
            }
        }
    }
}

// MARK: - 变更记录

private struct SyncHistorySheet: View {
    @Environment(AppContainer.self) private var container
    @Environment(\.dismiss) private var dismiss
    let model: SyncScopeModel

    @State private var entries: [SyncHistoryEntryDto]?
    @State private var busyID: String?
    @State private var errorText: String?
    @State private var successCount = 0

    var body: some View {
        NavigationStack {
            List {
                if let entries {
                    if entries.isEmpty {
                        Text(L("syncHistoryEmpty")).foregroundStyle(.secondary)
                    } else {
                        ForEach(entries) { entry in
                            row(entry)
                        }
                    }
                } else if errorText == nil {
                    HStack {
                        Spacer()
                        ProgressView()
                        Spacer()
                    }
                }
                if let errorText {
                    Section { AccountErrorLabel(text: errorText) }
                }
            }
            .navigationTitle(L("syncHistory"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(L("close")) { dismiss() }
                }
            }
            .task { await reload() }
        }
        .presentationDetents([.medium, .large])
        .sensoryFeedback(.success, trigger: successCount)
    }

    private func row(_ entry: SyncHistoryEntryDto) -> some View {
        let busy = busyID == entry.id
        return LeadingTrailingRow {
            VStack(alignment: .leading, spacing: 4) {
                Text(SyncScopeRules.text(key: entry.key, label: entry.label).resolved)
                    .lineLimit(2)
                    .truncationMode(.tail)
                Text(subtitle(entry))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
        } trailing: {
            if busy {
                ProgressView()
            } else if entry.revertible {
                Button(L("syncHistoryRevert")) { revert(entry) }
                    .buttonStyle(.borderless)
                    .disabled(busyID != nil)
            }
        }
    }

    /// 变更类型 · 设备 · 多久前。
    private func subtitle(_ entry: SyncHistoryEntryDto) -> String {
        var parts = [L(SyncScopeRules.changeKey(entry.change))]
        if let device = entry.deviceName, !device.isEmpty { parts.append(device) }
        parts.append(AccountText.syncAgo(SyncRules.ago(syncedAtMs: entry.atUnixMs, nowMs: AccountText.nowMs())))
        return parts.joined(separator: " · ")
    }

    private func reload() async {
        do throws(HostError) {
            let list = try await container.agent.syncHistory()
            let visible = SyncScopeRules.visibleHistory(list, hidden: SyncScopeModel.hiddenGroups)
            entries = SyncScopeRules.sortedHistory(visible)
        } catch {
            if error.code != .cancelled { errorText = AccountText.error(error, context: .sync) }
        }
    }

    private func revert(_ entry: SyncHistoryEntryDto) {
        guard busyID == nil else { return }
        busyID = entry.id
        errorText = nil
        let api = container.agent
        let id = entry.id
        Task {
            defer { busyID = nil }
            let failure = await model.run(api: api) { () async throws(HostError) in try await api.syncRevert(id: id) }
            if let failure {
                errorText = AccountText.error(failure, context: .sync)
            } else {
                successCount += 1
            }
            await reload()
        }
    }
}
