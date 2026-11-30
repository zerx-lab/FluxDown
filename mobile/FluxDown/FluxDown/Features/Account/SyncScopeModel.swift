import FluxDomain
import FluxUI
import Observation
import SwiftUI

// 云同步 v2 的页面状态与动作：`agent.sync.scope` 范围树、集合策略、待处理、覆盖 / 恢复、变更记录。
// 范围树只在主机支持 `agent.sync.scope` 时存在；旧主机（method-not-found 归一为 `unsupported`）整页回退内置分组表
// 与 `setLocalOnly`（设计 §2.8），此时本类的写动作都不会被界面触发。

/// 覆盖 / 恢复的方向。
nonisolated enum SyncBulkKind: Hashable, Sendable {
    case overwrite, restore

    var titleKey: String {
        switch self {
        case .overwrite: "syncOverwriteCloud"
        case .restore: "syncRestoreFromCloud"
        }
    }
}

/// 同步页上的 sheet 内容；每次打开都是新的路由实例（`id` 唯一），表单状态不会残留。
enum SyncSheet {
    case pending
    case history
    case bulk(SyncBulkKind, SyncBulkPlanDto)
}

struct SyncRoute: Identifiable {
    let id: Int
    let sheet: SyncSheet
}

/// 「哪一侧为准」选择：从本机专属恢复同步时，云端是否有不同值客户端读不到，所以每次都问。
struct SyncPreferRequest: Identifiable {
    let id = UUID()
    let toggle: SyncScopeToggle
    let optimisticKey: String
}

@MainActor
@Observable
final class SyncScopeModel {
    /// 当前主机的同步范围树；旧主机 / 尚未取到为 nil。
    private(set) var tree: SyncScopeDto?
    /// 范围树的查找索引（设置行云标记、订阅 / Webhook 同步徽标用）；与 ``tree`` 同步更新。
    private(set) var index = SyncScopeIndex.empty
    /// 范围树读取失败（不是旧主机）且尚无树：页面给出原因与重试。
    private(set) var loadErrorText: String?
    /// 主机没有 `agent.sync.scope`：整页回退内置分组表。
    private(set) var legacy = false
    /// 待处理项（含本构建不展示的；展示用 ``visiblePending``）。
    private(set) var pending: [SyncPendingDto] = []
    private(set) var errorText: String?
    /// 覆盖 / 恢复的 `dryRun` 正在进行。
    private(set) var planning: SyncBulkKind?
    var route: SyncRoute?
    /// 同步页当前推入的分组详情（分组 id）。导航与取向询问挂在账户页（非惰性）层，状态放在模型里，
    /// 触发它们的分组行滚出屏幕也不会丢。
    var detailGroup: String?
    /// 待选取向的恢复同步请求（分组行 / 项开关触发）。
    var preferRequest: SyncPreferRequest?

    /// 开关的乐观值：键见 ``groupKey(_:)`` / ``itemKey(_:)`` / ``policyKey(_:_:)``；范围树到达即放手。
    let optimistic = OptimisticValues<String, Bool>()

    /// 每次写动作 / 切换主机自增：落后于它的读取结果作废（写动作之后总有一次新的读取）。
    @ObservationIgnored private var epoch = 0
    @ObservationIgnored private var nextRouteID = 0
    /// 最近一次完整读取对应的触发键：同一键不重复读取（订阅 / 设置 / 插件页与同步页共用本模型）。
    @ObservationIgnored private var loadedKey: LoadKey?
    /// 主机同步目录代次的探测结果（见 ``isLegacyCatalog(host:api:)``）。
    @ObservationIgnored private var probe: (host: HostRef, legacy: Bool)?

    /// 本构建不展示的分组：store 不含 P2P 与插件（编译期决定），移动端暂不支持 Webhook。
    static let hiddenGroups: Set<String> = {
        #if FULL_FLAVOR
        return SyncScopeRules.hiddenGroupIDs(full: true, webhooks: FeatureFlags.webhooks)
        #else
        return SyncScopeRules.hiddenGroupIDs(full: false, webhooks: FeatureFlags.webhooks)
        #endif
    }()

    static func groupKey(_ group: SyncScopeGroupDto) -> String { "group.\(group.id)" }
    static func itemKey(_ item: SyncScopeItemDto) -> String { "item.\(item.key)" }
    static func policyKey(_ collection: SyncScopeItemDto, _ field: SyncPolicyField) -> String {
        "policy.\(collection.key).\(field.labelKey)"
    }

    var groups: [SyncScopeGroupDto] {
        tree.map { SyncScopeRules.visibleGroups($0, hidden: Self.hiddenGroups) } ?? []
    }

    func group(_ id: String) -> SyncScopeGroupDto? { groups.first { $0.id == id } }

    var visiblePending: [SyncPendingDto] { SyncScopeRules.visiblePending(pending, hidden: Self.hiddenGroups) }

    /// 某集合下等待补填凭据的草稿（隐藏分组的草稿不出现）。
    func credentialDrafts(scope: String) -> [SyncPendingDto] {
        SyncScopeRules.credentialDrafts(visiblePending, scope: scope)
    }

    /// 同步来的、等待本机授权的插件待处理项。
    var consentPending: [SyncPendingDto] { SyncScopeRules.consentPending(pending) }

    /// 切换主机 / 同步关闭：清空一切旧主机的数据与路由。
    func reset() {
        epoch += 1
        tree = nil
        index = .empty
        loadedKey = nil
        legacy = false
        loadErrorText = nil
        pending = []
        errorText = nil
        planning = nil
        route = nil
        detailGroup = nil
        preferRequest = nil
    }

    // MARK: 主机同步目录代次

    /// 主机的同步目录是否停在第 1 代（不支持 `agent.sync.scope`）。与同步是否启用无关：设置写入的路由需要它——
    /// 第 2 代 daemon 键不在旧主机的目录里，`agent.preferences.patch` 会把它们存成本机偏好而不写 daemon。
    /// 已读到范围树 / 旧主机标记时直接用；否则探测一次并按主机缓存。只缓存确定的结果：探测失败（断连 / 取消）
    /// 按旧主机处理——`daemon.config.patch` 对两种主机都安全（新主机的 agent 会观察到 daemon 的直接修改）。
    func isLegacyCatalog(host: HostRef, api: AgentAPI) async -> Bool {
        if loadedKey?.host == host {
            if tree != nil { return false }
            if legacy { return true }
        }
        if let probe, probe.host == host { return probe.legacy }
        do throws(HostError) {
            _ = try await api.syncScope()
            probe = (host, false)
            return false
        } catch {
            guard SyncScopeRules.isScopeUnavailable(error) else { return true }
            probe = (host, true)
            return true
        }
    }

    // MARK: 读取

    /// 读取范围树与待处理项。不抛错：旧主机 → ``legacy``；其他失败记入 ``loadErrorText``（已有树时保留旧数据，
    /// 下一次状态推送会重试）。
    func load(api: AgentAPI) async {
        let mark = epoch
        do throws(HostError) {
            let value = try await api.syncScope()
            guard mark == epoch else { return }
            tree = value
            index = SyncScopeIndex(value)
            legacy = false
            loadErrorText = nil
            settle(value)
        } catch {
            guard mark == epoch, error.code != .cancelled else { return }
            if SyncScopeRules.isScopeUnavailable(error) {
                tree = nil
                index = .empty
                pending = []
                legacy = true
                loadErrorText = nil
            } else {
                loadErrorText = AccountText.error(error, context: .sync)
            }
            return
        }
        // 待处理列表读取失败不影响范围树：保留上一份，下一次状态推送会重试。
        if let list = try? await api.syncPending(), mark == epoch { pending = list }
    }

    /// 读取范围树触发键：主机、可用性与同步状态推送里会让范围发生变化的字段。
    struct LoadKey: Hashable {
        let host: HostRef
        let active: Bool
        let live: Bool
        let revision: UInt64
        let pendingCount: UInt32
        let dirtyKeys: [String]
        let localOnlyKeys: [String]
        let lastSyncedAt: Int64?

        init(host: HostRef, active: Bool, live: Bool, status: SyncStatusDto) {
            self.host = host
            self.active = active
            self.live = live
            revision = status.revision
            pendingCount = status.pendingCount
            dirtyKeys = status.dirtyKeys
            localOnlyKeys = status.localOnlyKeys
            lastSyncedAt = status.lastSyncedAtUnixMs
        }
    }

    /// 按触发键读取：同步未启用清空；换主机先清掉旧主机的数据；同一键且已有结果（范围树或旧主机标记）不重复读取。
    /// 读取被取消（页面消失）不记录触发键，下次出现会重读。
    func refresh(_ key: LoadKey, api: AgentAPI) async {
        guard key.active else {
            reset()
            return
        }
        if let loaded = loadedKey, loaded.host != key.host { reset() }
        if key == loadedKey, tree != nil || legacy { return }
        await load(api: api)
        if !Task.isCancelled { loadedKey = key }
    }

    // MARK: 设置行云标记

    /// 设置行云标记的切换：直接写调用，失败原样返回给调用方（行内用 toast 展示，不占用同步页的错误位）。
    /// 乐观键与同步页同源（`item.<同步键>`），状态推送到达时放手。
    func toggleRow(_ toggle: SyncScopeToggle, prefer: SyncPrefer?, key: String, api: AgentAPI) async -> HostError? {
        guard !toggle.keys.isEmpty else { return nil }
        let params = toggle.params(prefer: prefer)
        return await optimistic.apply(key, toggle.synced) { () async throws(HostError) in
            try await api.syncSetLocalOnly(params)
        }
    }

    private func settle(_ tree: SyncScopeDto) {
        for group in tree.groups {
            optimistic.settle(Self.groupKey(group))
            group.items.forEach(settleItem)
        }
    }

    private func settleItem(_ item: SyncScopeItemDto) {
        optimistic.settle(Self.itemKey(item))
        for field in SyncPolicyField.allCases { optimistic.settle(Self.policyKey(item, field)) }
        item.children.forEach(settleItem)
    }

    // MARK: 开关

    /// 开关点按：关闭同步直接发送；恢复同步需要先选取向，返回询问请求由页面弹出。
    func request(_ toggle: SyncScopeToggle?, key: String, api: AgentAPI) -> SyncPreferRequest? {
        guard let toggle, !toggle.keys.isEmpty else { return nil }
        errorText = nil
        if toggle.needsPrefer { return SyncPreferRequest(toggle: toggle, optimisticKey: key) }
        apply(toggle, prefer: nil, optimisticKey: key, api: api)
        return nil
    }

    /// 应用一次开关切换（取向已定）。
    func apply(_ toggle: SyncScopeToggle, prefer: SyncPrefer?, optimisticKey: String, api: AgentAPI) {
        guard !toggle.keys.isEmpty else { return }
        let params = toggle.params(prefer: prefer)
        mutate(optimisticKey, toggle.synced, api: api) { () async throws(HostError) in
            try await api.syncSetLocalOnly(params)
        }
    }

    func setPolicy(_ collection: SyncScopeItemDto, field: SyncPolicyField, value: Bool, api: AgentAPI) {
        let params = SyncCollectionPolicyParams(
            collection: collection.key,
            policy: SyncScopeRules.policy(of: collection).setting(field, to: value)
        )
        mutate(Self.policyKey(collection, field), value, api: api) { () async throws(HostError) in
            try await api.syncSetCollectionPolicy(params)
        }
    }

    private func mutate(
        _ key: String, _ value: Bool, api: AgentAPI, work: @escaping @Sendable () async throws(HostError) -> Void
    ) {
        errorText = nil
        epoch += 1
        Task {
            let failure = await optimistic.apply(key, value) { () async throws(HostError) in
                try await work()
                await load(api: api)
            }
            if let failure { errorText = AccountText.error(failure, context: .sync) }
        }
    }

    func clearError() { errorText = nil }

    // MARK: sheet 路由

    func open(_ sheet: SyncSheet) {
        nextRouteID += 1
        route = SyncRoute(id: nextRouteID, sheet: sheet)
    }

    // MARK: 覆盖 / 恢复

    /// 先 `dryRun` 取清单，再打开确认 sheet；执行见 ``applyBulk(_:api:)``。
    func planBulk(_ kind: SyncBulkKind, api: AgentAPI) {
        guard planning == nil else { return }
        planning = kind
        errorText = nil
        Task {
            defer { planning = nil }
            do throws(HostError) {
                let plan: SyncBulkPlanDto
                switch kind {
                case .overwrite: plan = try await api.syncOverwriteCloud(dryRun: true)
                case .restore: plan = try await api.syncRestoreFromCloud(dryRun: true)
                }
                open(.bulk(kind, plan))
            } catch {
                errorText = AccountText.error(error, context: .sync)
            }
        }
    }

    func applyBulk(_ kind: SyncBulkKind, api: AgentAPI) async -> HostError? {
        await run(api: api) { () async throws(HostError) in
            switch kind {
            case .overwrite: _ = try await api.syncOverwriteCloud(dryRun: false)
            case .restore: _ = try await api.syncRestoreFromCloud(dryRun: false)
            }
        }
    }

    // MARK: 待处理 / 变更记录（sheet 调用，错误由 sheet 自己展示）

    /// 在当前会话上执行一次写调用，随后刷新范围树与待处理项。
    /// - Returns: 失败时的错误；成功为 nil。
    func run(api: AgentAPI, _ work: () async throws(HostError) -> Void) async -> HostError? {
        epoch += 1
        do throws(HostError) {
            try await work()
        } catch {
            return error
        }
        await load(api: api)
        return nil
    }
}

extension SyncText {
    /// 文案键 → 本地化；字面量原样。
    var resolved: String {
        switch self {
        case let .key(key): L(key)
        case let .literal(text): text
        }
    }
}

extension SyncBadge.Tone {
    var badgeTone: BadgeTone {
        switch self {
        case .neutral: .neutral
        case .accent: .accent
        case .warning: .warning
        }
    }
}
