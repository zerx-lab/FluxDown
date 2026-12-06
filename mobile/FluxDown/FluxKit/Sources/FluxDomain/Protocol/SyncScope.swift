import Foundation

// 云同步 v2：同步范围树、集合策略、待处理、覆盖 / 恢复、变更记录（`agent.sync.scope|setCollectionPolicy|pending|
// acceptPending|dismissPending|overwriteCloud|restoreFromCloud|history|revert`）。
// 镜像 `native/protocol/src/agent.rs` 的 `SyncScope*Dto` / `SyncCollectionPolicy*` / `SyncPending*` / `SyncBulk*` /
// `SyncHistory*`（同 Android `Sync.kt`、Web `protocol/agent.ts`）。DTO 不含任何设置值（凭据 / 路径不经远端外流）。
//
// 取值会随主机版本增长的枚举一律宽松解码（`WireStringEnum`）；Rust `#[serde(default)]` / `skip_serializing_if`
// 字段在 `init(from:)` 里取默认值，旧 / 新主机互连都不会因缺字段让整棵范围树解码失败。

/// 宽松数组：单个元素解码失败（缺必填字段 / 类型不符）只丢弃该元素，不让整个 DTO 解码失败。
/// 取值会随主机版本增长的枚举已经落入 `unknown`；这里兜住新主机引入的结构性变化。
public struct LossyArray<Element: Decodable & Sendable>: Decodable, Sendable {
    public let elements: [Element]

    public init(elements: [Element]) {
        self.elements = elements
    }

    public init(from decoder: any Decoder) throws {
        var container = try decoder.unkeyedContainer()
        var elements: [Element] = []
        while !container.isAtEnd {
            if let element = try? container.decode(Element.self) {
                elements.append(element)
            } else {
                // 失败的 decode 不会前进游标：用一个什么都不读的类型吃掉这一项。
                _ = try container.decode(Skipped.self)
            }
        }
        self.elements = elements
    }

    private struct Skipped: Decodable {
        init(from decoder: any Decoder) throws {}
    }
}

// MARK: - 范围树

/// 范围项种类：设置键、集合范围键、集合成员。
public enum SyncScopeItemKind: WireStringEnum {
    case setting, collection, member
    case unknown(String)

    public init(wire: String) {
        switch wire {
        case "setting": self = .setting
        case "collection": self = .collection
        case "member": self = .member
        default: self = .unknown(wire)
        }
    }

    public var wire: String {
        switch self {
        case .setting: "setting"
        case .collection: "collection"
        case .member: "member"
        case let .unknown(raw): raw
        }
    }
}

/// 范围项状态。`pending` / `unsupported` / `unsyncable` 的细分原因见 ``SyncScopeItemDto/reason``。
public enum SyncScopeItemState: WireStringEnum {
    /// 与云端一致。
    case synced
    /// 本机有待推送的编辑。
    case dirty
    /// 不同步（本机专属）。
    case local
    /// 等待用户处理。
    case pending
    /// 此设备不支持（缺功能 / 需更新应用）。
    case unsupported
    /// 此项无法同步（本机安装包、开发模式）。
    case unsyncable
    /// 值超过同步上限，不推送。
    case tooLarge
    case unknown(String)

    public init(wire: String) {
        switch wire {
        case "synced": self = .synced
        case "dirty": self = .dirty
        case "local": self = .local
        case "pending": self = .pending
        case "unsupported": self = .unsupported
        case "unsyncable": self = .unsyncable
        case "tooLarge": self = .tooLarge
        default: self = .unknown(wire)
        }
    }

    public var wire: String {
        switch self {
        case .synced: "synced"
        case .dirty: "dirty"
        case .local: "local"
        case .pending: "pending"
        case .unsupported: "unsupported"
        case .unsyncable: "unsyncable"
        case .tooLarge: "tooLarge"
        case let .unknown(raw): raw
        }
    }
}

/// 集合入站策略。
public enum SyncIncoming: WireStringEnum {
    /// 云端新成员自动加入本机。
    case auto
    /// 云端新成员进入待处理，确认后加入。
    case ask
    case unknown(String)

    public init(wire: String) {
        switch wire {
        case "auto": self = .auto
        case "ask": self = .ask
        default: self = .unknown(wire)
        }
    }

    public var wire: String {
        switch self {
        case .auto: "auto"
        case .ask: "ask"
        case let .unknown(raw): raw
        }
    }
}

/// 集合删除策略。
public enum SyncDeletes: WireStringEnum {
    /// 其他设备删除后本机跟随删除。
    case follow
    /// 保留本机成员（改为本机专属）。
    case keep
    case unknown(String)

    public init(wire: String) {
        switch wire {
        case "follow": self = .follow
        case "keep": self = .keep
        default: self = .unknown(wire)
        }
    }

    public var wire: String {
        switch self {
        case .follow: "follow"
        case .keep: "keep"
        case let .unknown(raw): raw
        }
    }
}

/// 集合的入站 / 删除策略（设备本地）。`rssAutoDownload` 只对 `rss.sources` 有意义；`syncCredentials` 只对带凭据的集合有意义。
public struct SyncCollectionPolicyDto: Sendable, Hashable, Codable {
    public var incoming: SyncIncoming
    public var deletes: SyncDeletes
    /// 仅 RSS：同步来的订阅在此设备自动下载（关闭后 `autoDownload` 在本机恒为 false 且不回推）。
    public var rssAutoDownload: Bool
    /// 同时同步凭据（订阅地址令牌 / Cookie / 代理、Webhook 地址 / 请求头 / 签名密钥、插件密码）。缺省关闭。
    public var syncCredentials: Bool

    public init(
        incoming: SyncIncoming = .auto, deletes: SyncDeletes = .follow, rssAutoDownload: Bool = true,
        syncCredentials: Bool = false
    ) {
        self.incoming = incoming
        self.deletes = deletes
        self.rssAutoDownload = rssAutoDownload
        self.syncCredentials = syncCredentials
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        incoming = try c.decodeIfPresent(SyncIncoming.self, forKey: .incoming) ?? .auto
        deletes = try c.decodeIfPresent(SyncDeletes.self, forKey: .deletes) ?? .follow
        rssAutoDownload = try c.decodeIfPresent(Bool.self, forKey: .rssAutoDownload) ?? true
        syncCredentials = try c.decodeIfPresent(Bool.self, forKey: .syncCredentials) ?? false
    }

    /// 缺省策略（新成员自动加入、跟随删除、订阅自动下载、不同步凭据）。
    public static let `default` = SyncCollectionPolicyDto()
}

/// `agent.sync.setCollectionPolicy` 参数。
public struct SyncCollectionPolicyParams: Sendable, Hashable, Codable {
    /// 集合范围键（`rss.sources` / `webhooks.endpoints` / `plugins.installed` / `plugins.settings`）。
    public var collection: String
    public var policy: SyncCollectionPolicyDto

    public init(collection: String, policy: SyncCollectionPolicyDto) {
        self.collection = collection
        self.policy = policy
    }
}

/// 同步范围的一项：设置键、集合范围键，或集合成员。
public struct SyncScopeItemDto: Sendable, Hashable, Codable, Identifiable {
    /// 同步键（`setLocalOnly` 用它切换）。
    public var key: String
    public var kind: SyncScopeItemKind
    /// 设置项 = 同步键本身（客户端按键推导文案）；成员 = 显示名（订阅名 / 插件名）。
    public var label: String
    public var synced: Bool
    public var defaultSynced: Bool
    /// 用户显式选择过（不同于目录默认值）。
    public var overridden: Bool
    public var state: SyncScopeItemState
    /// 状态原因稳定码：`credentials` / `consent` / `needsPlugin` / `localPackage` / `devMode` / `featureMissing` /
    /// `needsAppUpdate`。
    public var reason: String?
    /// 值含不上云的凭据 / 设备字段。
    public var hasLocalFields: Bool
    public var lastDevice: String?
    public var editedAtUnixMs: Int64?
    public var children: [SyncScopeItemDto]
    /// 集合的入站 / 删除策略；只在 `kind == .collection` 时有值（缺省 = 默认策略）。
    public var policy: SyncCollectionPolicyDto?

    public var id: String { key }

    public init(
        key: String, kind: SyncScopeItemKind = .setting, label: String? = nil, synced: Bool = true,
        defaultSynced: Bool = true, overridden: Bool = false, state: SyncScopeItemState = .synced,
        reason: String? = nil, hasLocalFields: Bool = false, lastDevice: String? = nil,
        editedAtUnixMs: Int64? = nil, children: [SyncScopeItemDto] = [], policy: SyncCollectionPolicyDto? = nil
    ) {
        self.key = key
        self.kind = kind
        self.label = label ?? key
        self.synced = synced
        self.defaultSynced = defaultSynced
        self.overridden = overridden
        self.state = state
        self.reason = reason
        self.hasLocalFields = hasLocalFields
        self.lastDevice = lastDevice
        self.editedAtUnixMs = editedAtUnixMs
        self.children = children
        self.policy = policy
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = try c.decode(String.self, forKey: .key)
        kind = try c.decodeIfPresent(SyncScopeItemKind.self, forKey: .kind) ?? .setting
        label = try c.decodeIfPresent(String.self, forKey: .label) ?? key
        synced = try c.decodeIfPresent(Bool.self, forKey: .synced) ?? true
        defaultSynced = try c.decodeIfPresent(Bool.self, forKey: .defaultSynced) ?? true
        overridden = try c.decodeIfPresent(Bool.self, forKey: .overridden) ?? false
        state = try c.decodeIfPresent(SyncScopeItemState.self, forKey: .state) ?? .synced
        reason = try c.decodeIfPresent(String.self, forKey: .reason)
        hasLocalFields = try c.decodeIfPresent(Bool.self, forKey: .hasLocalFields) ?? false
        lastDevice = try c.decodeIfPresent(String.self, forKey: .lastDevice)
        editedAtUnixMs = try c.decodeIfPresent(Int64.self, forKey: .editedAtUnixMs)
        children = try c.decodeIfPresent(LossyArray<SyncScopeItemDto>.self, forKey: .children)?.elements ?? []
        policy = try c.decodeIfPresent(SyncCollectionPolicyDto.self, forKey: .policy)
    }
}

/// 范围树的一个分组（`appearance` / `rss` / `plugins` …）。
public struct SyncScopeGroupDto: Sendable, Hashable, Codable, Identifiable {
    public var id: String
    public var items: [SyncScopeItemDto]

    public init(id: String, items: [SyncScopeItemDto] = []) {
        self.id = id
        self.items = items
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        items = try c.decodeIfPresent(LossyArray<SyncScopeItemDto>.self, forKey: .items)?.elements ?? []
    }
}

/// `agent.sync.scope` 结果：按组列出同步项与集合成员。
public struct SyncScopeDto: Sendable, Hashable, Codable {
    public var groups: [SyncScopeGroupDto]

    public init(groups: [SyncScopeGroupDto] = []) {
        self.groups = groups
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        groups = try c.decodeIfPresent(LossyArray<SyncScopeGroupDto>.self, forKey: .groups)?.elements ?? []
    }
}

// MARK: - 待处理

public enum SyncPendingKind: WireStringEnum {
    /// 新成员缺凭据（订阅 Cookie / 地址 token、Webhook 地址 / 密钥），补填后创建。
    case credentials
    /// 自动安装的插件等待权限授权。
    case consent
    /// 订阅依赖本机没有的插件。
    case needsPlugin
    /// 云端新成员等待确认加入（入站策略 `ask`）。
    case incoming
    /// 批量删除闸门：一次删除过多成员，等待确认。
    case bulkDelete
    case unknown(String)

    public init(wire: String) {
        switch wire {
        case "credentials": self = .credentials
        case "consent": self = .consent
        case "needsPlugin": self = .needsPlugin
        case "incoming": self = .incoming
        case "bulkDelete": self = .bulkDelete
        default: self = .unknown(wire)
        }
    }

    public var wire: String {
        switch self {
        case .credentials: "credentials"
        case .consent: "consent"
        case .needsPlugin: "needsPlugin"
        case .incoming: "incoming"
        case .bulkDelete: "bulkDelete"
        case let .unknown(raw): raw
        }
    }
}

/// 待处理项。`fields` 只含共享字段（不含凭据），供「补填」表单预填。
public struct SyncPendingDto: Sendable, Hashable, Codable, Identifiable {
    public var id: String
    public var kind: SyncPendingKind
    /// 相关同步键（成员键或集合范围键）。
    public var key: String
    public var label: String
    /// 需要补填的字段名（`credentials` 时）。
    public var missingFields: [String]
    public var fields: JSONValue
    /// 批量删除闸门：将被删除的成员显示名。
    public var members: [String]
    public var sourceDevice: String?

    public init(
        id: String, kind: SyncPendingKind, key: String, label: String, missingFields: [String] = [],
        fields: JSONValue = .null, members: [String] = [], sourceDevice: String? = nil
    ) {
        self.id = id
        self.kind = kind
        self.key = key
        self.label = label
        self.missingFields = missingFields
        self.fields = fields
        self.members = members
        self.sourceDevice = sourceDevice
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        kind = try c.decodeIfPresent(SyncPendingKind.self, forKey: .kind) ?? .unknown("")
        key = try c.decodeIfPresent(String.self, forKey: .key) ?? ""
        label = try c.decodeIfPresent(String.self, forKey: .label) ?? key
        missingFields = try c.decodeIfPresent([String].self, forKey: .missingFields) ?? []
        fields = try c.decodeIfPresent(JSONValue.self, forKey: .fields) ?? .null
        members = try c.decodeIfPresent([String].self, forKey: .members) ?? []
        sourceDevice = try c.decodeIfPresent(String.self, forKey: .sourceDevice)
    }
}

/// `agent.sync.dismissPending` 参数。
public struct SyncPendingIdParams: Sendable, Hashable, Codable {
    public var id: String

    public init(id: String) {
        self.id = id
    }
}

/// 批量删除闸门的处理方式（`acceptPending.action`）。
public enum SyncBulkDeleteAction: String, Sendable, Hashable, CaseIterable {
    /// 跟随删除。
    case follow
    /// 保留在本机（改为本机专属）。
    case keep
    /// 撤销删除（重新推送）。
    case restore
}

/// `agent.sync.acceptPending` 参数：`values` = 补填的凭据字段；`BulkDelete` 时 `action` 取 ``SyncBulkDeleteAction`` 的 wire 名。
public struct SyncAcceptPendingParams: Sendable, Hashable, Codable {
    public var id: String
    public var values: [String: JSONValue]
    public var action: String?

    public init(id: String, values: [String: JSONValue] = [:], action: String? = nil) {
        self.id = id
        self.values = values
        self.action = action
    }

    public init(id: String, bulkDelete action: SyncBulkDeleteAction) {
        self.init(id: id, values: [:], action: action.rawValue)
    }

    /// RSS 凭据补填的「地址不含凭据」：随补填的 `values`（`url` 必填）一起提交，agent 用共享字段建订阅，
    /// 此后该订阅地址正常上云。
    public static func urlHasNoCredentials(id: String, values: [String: JSONValue]) -> SyncAcceptPendingParams {
        SyncAcceptPendingParams(id: id, values: values, action: "urlHasNoCredentials")
    }
}

// MARK: - 覆盖 / 恢复 / 变更记录

/// `agent.sync.overwriteCloud` / `restoreFromCloud` 参数：`dryRun` 只返回清单。
public struct SyncBulkParams: Sendable, Hashable, Codable {
    public var dryRun: Bool

    public init(dryRun: Bool) {
        self.dryRun = dryRun
    }
}

/// 覆盖 / 恢复清单里一项的动作。
public enum SyncBulkAction: WireStringEnum {
    /// 推送本机值。
    case upload
    /// 写入云端值。
    case apply
    /// 删除本机或云端成员。
    case delete
    case unknown(String)

    public init(wire: String) {
        switch wire {
        case "upload": self = .upload
        case "apply": self = .apply
        case "delete": self = .delete
        default: self = .unknown(wire)
        }
    }

    public var wire: String {
        switch self {
        case .upload: "upload"
        case .apply: "apply"
        case .delete: "delete"
        case let .unknown(raw): raw
        }
    }
}

public struct SyncBulkChangeDto: Sendable, Hashable, Codable, Identifiable {
    public var key: String
    public var label: String
    public var action: SyncBulkAction

    public var id: String { key }

    public init(key: String, label: String? = nil, action: SyncBulkAction) {
        self.key = key
        self.label = label ?? key
        self.action = action
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = try c.decode(String.self, forKey: .key)
        label = try c.decodeIfPresent(String.self, forKey: .label) ?? key
        action = try c.decodeIfPresent(SyncBulkAction.self, forKey: .action) ?? .unknown("")
    }
}

/// 覆盖 / 恢复的变更清单（`dryRun`）或执行结果。
public struct SyncBulkPlanDto: Sendable, Hashable, Codable {
    public var changes: [SyncBulkChangeDto]
    public var applied: Bool

    public init(changes: [SyncBulkChangeDto] = [], applied: Bool = false) {
        self.changes = changes
        self.applied = applied
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        changes = try c.decodeIfPresent(LossyArray<SyncBulkChangeDto>.self, forKey: .changes)?.elements ?? []
        applied = try c.decodeIfPresent(Bool.self, forKey: .applied) ?? false
    }
}

public enum SyncHistoryChange: WireStringEnum {
    case changed, added, removed
    case unknown(String)

    public init(wire: String) {
        switch wire {
        case "changed": self = .changed
        case "added": self = .added
        case "removed": self = .removed
        default: self = .unknown(wire)
        }
    }

    public var wire: String {
        switch self {
        case .changed: "changed"
        case .added: "added"
        case .removed: "removed"
        case let .unknown(raw): raw
        }
    }
}

/// 变更记录：应用到本机的一条云端变更（不含值）。
public struct SyncHistoryEntryDto: Sendable, Hashable, Codable, Identifiable {
    public var id: String
    public var key: String
    public var label: String
    public var change: SyncHistoryChange
    public var deviceName: String?
    public var atUnixMs: Int64
    public var revertible: Bool

    public init(
        id: String, key: String, label: String? = nil, change: SyncHistoryChange = .changed,
        deviceName: String? = nil, atUnixMs: Int64 = 0, revertible: Bool = false
    ) {
        self.id = id
        self.key = key
        self.label = label ?? key
        self.change = change
        self.deviceName = deviceName
        self.atUnixMs = atUnixMs
        self.revertible = revertible
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        key = try c.decodeIfPresent(String.self, forKey: .key) ?? ""
        label = try c.decodeIfPresent(String.self, forKey: .label) ?? key
        change = try c.decodeIfPresent(SyncHistoryChange.self, forKey: .change) ?? .changed
        deviceName = try c.decodeIfPresent(String.self, forKey: .deviceName)
        atUnixMs = try c.decodeIfPresent(Int64.self, forKey: .atUnixMs) ?? 0
        revertible = try c.decodeIfPresent(Bool.self, forKey: .revertible) ?? false
    }
}

/// `agent.sync.revert` 参数。
public struct SyncHistoryRevertParams: Sendable, Hashable, Codable {
    public var id: String

    public init(id: String) {
        self.id = id
    }
}

// MARK: - 呈现规则

/// 界面文案：i18n 键，或原样文本（成员显示名 / 由设置键推导的名称）。
public enum SyncText: Sendable, Hashable {
    case key(String)
    case literal(String)
}

/// 状态徽标：文案键 + 色调。
public struct SyncBadge: Sendable, Hashable {
    public enum Tone: Sendable, Hashable { case neutral, accent, warning }

    public let labelKey: String
    public let tone: Tone

    public init(labelKey: String, tone: Tone) {
        self.labelKey = labelKey
        self.tone = tone
    }
}

/// 分组 / 集合的聚合状态：全部参与同步 / 全部本机专属 / 混合。
public enum SyncScopeGroupState: Sendable, Hashable {
    case sync, local, mixed
}

/// 一次开关切换要发给 `agent.sync.setLocalOnly` 的键（`synced == true` ⇒ `localOnly: false`，需要先选取向）。
public struct SyncScopeToggle: Sendable, Hashable {
    public var keys: [String]
    public var synced: Bool

    public init(keys: [String], synced: Bool) {
        self.keys = keys
        self.synced = synced
    }

    /// 重新加入同步必须带取向（`prefer`）；关闭同步不需要。
    public var needsPrefer: Bool { synced && !keys.isEmpty }

    public func params(prefer: SyncPrefer?) -> SyncLocalOnlyParams {
        SyncLocalOnlyParams(keys: keys, localOnly: !synced, prefer: synced ? prefer : nil)
    }
}

/// 集合策略开关。
public enum SyncPolicyField: Sendable, Hashable, CaseIterable {
    /// 新成员先询问（`incoming == .ask`）。
    case incomingAsk
    /// 其他设备删除时保留本机（`deletes == .keep`）。
    case deletesKeep
    /// 同步来的订阅在此设备自动下载（仅 `rss.sources`）。
    case rssAutoDownload
    /// 同时同步凭据（`rss.sources` / `webhooks.endpoints` / `plugins.settings`）；开启前须确认风险。
    case syncCredentials

    public var labelKey: String {
        switch self {
        case .incomingAsk: "syncPolicyIncomingAsk"
        case .deletesKeep: "syncPolicyDeletesKeep"
        case .rssAutoDownload: "syncPolicyRssAutoDownload"
        case .syncCredentials: "syncPolicyCredentials"
        }
    }

    /// 开关下的说明文案键；没有说明的开关为 nil。
    public var descriptionKey: String? {
        switch self {
        case .syncCredentials: "syncPolicyCredentialsDesc"
        case .incomingAsk, .deletesKeep, .rssAutoDownload: nil
        }
    }

    /// 由关到开前需要用户确认风险。
    public var needsEnableConfirmation: Bool { self == .syncCredentials }
}

public extension SyncCollectionPolicyDto {
    func value(_ field: SyncPolicyField) -> Bool {
        switch field {
        case .incomingAsk: if case .ask = incoming { true } else { false }
        case .deletesKeep: if case .keep = deletes { true } else { false }
        case .rssAutoDownload: rssAutoDownload
        case .syncCredentials: syncCredentials
        }
    }

    func setting(_ field: SyncPolicyField, to enabled: Bool) -> SyncCollectionPolicyDto {
        var next = self
        switch field {
        case .incomingAsk: next.incoming = enabled ? .ask : .auto
        case .deletesKeep: next.deletes = enabled ? .keep : .follow
        case .rssAutoDownload: next.rssAutoDownload = enabled
        case .syncCredentials: next.syncCredentials = enabled
        }
        return next
    }
}

/// 待处理项上可执行的动作。
public enum SyncPendingAction: Sendable, Hashable {
    /// 打开补填表单（`credentials`）。
    case fill
    /// 接受（`incoming`）。
    case accept
    /// 忽略（成员改为本机专属）。
    case dismiss
    /// 批量删除闸门的三种处理。
    case bulk(SyncBulkDeleteAction)
}

/// 补填表单里一个字段。`name` 是 `missingFields` 的原名，提交时原样作为 `values` 的键。
public struct SyncPendingField: Sendable, Hashable, Identifiable {
    public enum Kind: Sendable, Hashable { case url, cookies, proxyUrl, providerConfig, other }

    public let name: String
    public let kind: Kind
    public let label: SyncText

    public var id: String { name }
    /// Cookie / 代理地址 / 供应商配置可能很长，用多行输入。
    public var isMultiline: Bool { kind == .cookies || kind == .providerConfig }
}

/// 补填表单校验失败。`messageKey` 是文案键。
public enum SyncPendingFormError: Error, Sendable, Hashable {
    case required(field: String)
    case invalidUrl(field: String)
    case invalidProviderConfig(field: String)

    public var field: String {
        switch self {
        case let .required(field), let .invalidUrl(field), let .invalidProviderConfig(field): field
        }
    }

    public var messageKey: String {
        switch self {
        case .required: "rssFeedRequired"
        case .invalidUrl: "webhookUrlInvalid"
        case .invalidProviderConfig: "rssProviderConfigInvalid"
        }
    }
}

public enum SyncScopeRules {
    // MARK: 分组与可见性

    /// 目录键 → 分组 wire id（镜像 `settings.rs::sync_group`；集合成员键按前缀归入各自集合分组）。
    public static func groupID(forKey key: String) -> String {
        if key == "download.notify_on_complete" || key == "desktop.notify_on_fail" || key.hasPrefix("desktop.sound.") {
            return "notify"
        }
        if key == "custom_categories" { return "categories" }
        if key.hasPrefix("bt.guard.") { return "btGuard" }
        switch key.split(separator: ".", omittingEmptySubsequences: false).first.map(String.init) ?? "" {
        case "appearance": return "appearance"
        case "ui": return "ui"
        case "download": return "download"
        case "proxy": return "proxy"
        case "bt": return "bt"
        case "ed2k": return "ed2k"
        case "rss": return "rss"
        case "webhooks": return "webhooks"
        case "plugins": return "plugins"
        default: return "general"
        }
    }

    /// 本构建不展示的分组：store 不含 P2P（BT / BT 防吸血 / ED2K）与插件（主机上的取值不受影响）；
    /// 移动端暂不支持 Webhook（`FeatureFlags.webhooks`）。
    public static func hiddenGroupIDs(full: Bool, webhooks: Bool) -> Set<String> {
        var hidden: Set<String> = []
        if !full { hidden.formUnion(["bt", "btGuard", "ed2k", "plugins"]) }
        if !webhooks { hidden.insert("webhooks") }
        return hidden
    }

    /// 可展示的分组（保持主机顺序，丢弃被隐藏与空的分组）。
    public static func visibleGroups(_ scope: SyncScopeDto, hidden: Set<String>) -> [SyncScopeGroupDto] {
        scope.groups.filter { !hidden.contains($0.id) && !$0.items.isEmpty }
    }

    /// 本构建可展示的待处理项：隐藏分组的键、以及 `consent` / `needsPlugin`（插件相关）在隐藏插件时不展示。
    public static func visiblePending(_ list: [SyncPendingDto], hidden: Set<String>) -> [SyncPendingDto] {
        list.filter { item in
            if hidden.contains(groupID(forKey: item.key)) { return false }
            if hidden.contains("plugins") {
                switch item.kind {
                case .consent, .needsPlugin: return false
                default: break
                }
            }
            return true
        }
    }

    /// 主机没有 `agent.sync.scope`（method-not-found 归一为 `unsupported`）：整页回退内置分组表与旧语义。
    public static func isScopeUnavailable(_ error: HostError) -> Bool {
        error.code == .unsupported
    }

    /// 覆盖 / 恢复清单里本构建可展示的变更（按键所属分组过滤，只影响展示；清单仍整体执行）。
    public static func visibleChanges(_ plan: SyncBulkPlanDto, hidden: Set<String>) -> SyncBulkPlanDto {
        SyncBulkPlanDto(changes: plan.changes.filter { !hidden.contains(groupID(forKey: $0.key)) }, applied: plan.applied)
    }

    /// 变更记录里本构建可展示的条目。
    public static func visibleHistory(_ entries: [SyncHistoryEntryDto], hidden: Set<String>) -> [SyncHistoryEntryDto] {
        entries.filter { !hidden.contains(groupID(forKey: $0.key)) }
    }

    /// 分组标题：已知分组用固定文案键；主机新增的分组（本构建不认识）用 id 推导的可读名，不丢弃、不显示原始 id。
    public static func groupTitle(_ id: String) -> SyncText {
        let key: String? = switch id {
        case "appearance": "syncScopeAppearance"
        case "general": "syncScopeGeneral"
        case "ui": "syncScopeUi"
        case "download": "syncScopeDownload"
        case "notify": "syncScopeNotify"
        case "proxy": "syncScopeProxy"
        case "bt": "syncScopeBt"
        case "btGuard": "syncScopeBtGuard"
        case "ed2k": "syncScopeEd2k"
        case "categories": "syncScopeCategories"
        case "rss": "syncScopeRss"
        case "webhooks": "syncScopeWebhooks"
        case "plugins": "syncScopePlugins"
        default: nil
        }
        if let key { return .key(key) }
        let name = humanizeIdentifier(id).trimmingCharacters(in: .whitespacesAndNewlines)
        return name.isEmpty ? .key("syncScopeOther") : .literal(name)
    }

    // MARK: 文案

    /// 集合范围键的标题文案键。
    static let collectionTitleKeys: [String: String] = [
        "rss.sources": "syncScopeRss",
        "webhooks.endpoints": "syncScopeWebhooks",
        "plugins.installed": "syncPluginSyncInstall",
        "plugins.settings": "syncPluginSyncSettings",
    ]

    /// 设置键推导的可读名：去掉分组前缀，`_` / `.` 换空格，首字母大写（`download.max_concurrent_tasks` → `Max concurrent tasks`）。
    public static func humanize(_ key: String) -> String {
        var parts = key.split(separator: ".").map(String.init)
        if parts.count > 1 { parts.removeFirst() }
        return humanizeIdentifier(parts.joined(separator: " "))
    }

    /// 标识符 → 可读词组：`_` 换空格，驼峰处断词，首字母大写（`signSecret` → `Sign secret`）。
    static func humanizeIdentifier(_ identifier: String) -> String {
        var words = ""
        var previousLower = false
        for character in identifier {
            if character == "_" || character == "-" {
                words.append(" ")
                previousLower = false
            } else if character.isUppercase, previousLower {
                words.append(" ")
                words.append(contentsOf: character.lowercased())
                previousLower = false
            } else {
                words.append(character)
                previousLower = character.isLowercase
            }
        }
        guard let first = words.first else { return identifier }
        return first.uppercased() + words.dropFirst()
    }

    /// 键 + 主机下发的 `label` → 展示文案。集合范围键用固定文案；设置项的 `label` 就是键本身，推导可读名；
    /// 成员显示名原样。
    public static func text(key: String, label: String) -> SyncText {
        if let titleKey = collectionTitleKeys[key] { return .key(titleKey) }
        if label.isEmpty || label == key { return .literal(humanize(key)) }
        return .literal(label)
    }

    public static func text(_ item: SyncScopeItemDto) -> SyncText { text(key: item.key, label: item.label) }

    /// 原因码 → 文案键（`pending` / `unsupported` / `unsyncable` 的说明）。
    static func reasonKey(_ reason: String?) -> String? {
        switch reason {
        case "credentials": "syncPendingCredentials"
        case "consent": "syncPendingConsent"
        case "needsPlugin": "syncPendingNeedsPlugin"
        case "localPackage": "syncReasonLocalPackage"
        case "devMode": "syncReasonDevMode"
        case "needsAppUpdate": "syncReasonNeedsAppUpdate"
        case "featureMissing": "syncStateUnsupported"
        default: nil
        }
    }

    /// 状态徽标；与云端一致（`synced`）不显示。
    public static func badge(_ item: SyncScopeItemDto) -> SyncBadge? {
        switch item.state {
        case .synced: nil
        case .dirty: SyncBadge(labelKey: "syncStateDirty", tone: .accent)
        case .local: SyncBadge(labelKey: "syncStateLocal", tone: .neutral)
        case .pending: SyncBadge(labelKey: reasonKey(item.reason) ?? "syncPendingTitle", tone: .warning)
        case .unsupported: SyncBadge(labelKey: reasonKey(item.reason) ?? "syncStateUnsupported", tone: .neutral)
        case .unsyncable: SyncBadge(labelKey: reasonKey(item.reason) ?? "syncStateUnsyncable", tone: .neutral)
        case .tooLarge: SyncBadge(labelKey: "syncStateTooLarge", tone: .warning)
        case .unknown: SyncBadge(labelKey: "syncStateUnsupported", tone: .neutral)
        }
    }

    /// 分组行的摘要徽标：任一项 / 成员待处理 > 超出大小上限 > 待上传；都没有为 nil。
    public static func groupBadge(_ group: SyncScopeGroupDto) -> SyncBadge? {
        func states(_ item: SyncScopeItemDto) -> [SyncScopeItemState] { [item.state] + item.children.flatMap(states) }
        let all = group.items.flatMap(states)
        if all.contains(.pending) { return SyncBadge(labelKey: "syncPendingTitle", tone: .warning) }
        if all.contains(.tooLarge) { return SyncBadge(labelKey: "syncStateTooLarge", tone: .warning) }
        if all.contains(.dirty) { return SyncBadge(labelKey: "syncStateDirty", tone: .accent) }
        return nil
    }

    // MARK: 开关

    /// 此设备能否切换该项：不支持 / 无法同步 / 未知状态的项没有开关。
    public static func isToggleable(_ item: SyncScopeItemDto) -> Bool {
        switch item.state {
        case .unsupported, .unsyncable, .unknown: false
        default: true
        }
    }

    /// 集合范围开启，但至少一个可切换成员保持本机专属。
    public static func isPartial(_ item: SyncScopeItemDto) -> Bool {
        item.kind == .collection && item.synced
            && item.children.contains { isToggleable($0) && !$0.synced }
    }

    /// 分组聚合状态；没有可切换的项（整组不支持）为 nil。
    ///
    /// 与旧分组表同一规则：默认同步的项是主体，默认本机专属的设备相关项不触发「混合」；
    /// 主体全部本机专属时还要求设备相关项也全部本机专属才算 `local`；全是设备相关项的分组按全部项判定。
    public static func groupState(_ group: SyncScopeGroupDto) -> SyncScopeGroupState? {
        let leaves = group.items.filter(isToggleable)
        guard !leaves.isEmpty else { return nil }
        if leaves.contains(where: isPartial) { return .mixed }
        let core = leaves.filter(\.defaultSynced)
        if core.isEmpty {
            let on = leaves.filter(\.synced).count
            if on == 0 { return .local }
            return on == leaves.count ? .sync : .mixed
        }
        let coreOn = core.filter(\.synced).count
        if coreOn == core.count { return .sync }
        if coreOn > 0 { return .mixed }
        return leaves.contains { !$0.defaultSynced && $0.synced } ? .mixed : .local
    }

    /// 点击分组开关后应发送的键：仅「全部参与同步」时整组切为本设备专属（只发当前同步中的项）；
    /// 其余（本设备专属 / 混合）恢复同步——有主体项的分组只恢复主体项（含集合里本机专属的成员），
    /// 设备相关项保持本机专属。没有可切换的项为 nil。
    public static func groupToggle(_ group: SyncScopeGroupDto) -> SyncScopeToggle? {
        guard let state = groupState(group) else { return nil }
        let leaves = group.items.filter(isToggleable)
        if state == .sync {
            let keys = leaves.filter(\.synced).map(\.key)
            return keys.isEmpty ? nil : SyncScopeToggle(keys: keys, synced: false)
        }
        let core = leaves.filter(\.defaultSynced)
        let target = core.isEmpty ? leaves : core
        var keys: [String] = []
        for leaf in target {
            if !leaf.synced { keys.append(leaf.key) }
            if isPartial(leaf) {
                keys += leaf.children.filter { isToggleable($0) && !$0.synced }.map(\.key)
            }
        }
        return keys.isEmpty ? nil : SyncScopeToggle(keys: keys, synced: true)
    }

    /// 单项（设置 / 集合 / 成员）开关：当前同步则关，否则开。
    public static func itemToggle(_ item: SyncScopeItemDto) -> SyncScopeToggle? {
        guard isToggleable(item) else { return nil }
        return SyncScopeToggle(keys: [item.key], synced: !item.synced)
    }

    // MARK: 集合策略

    /// 集合可设置的策略开关：全部集合有入站 / 删除策略；自动下载只属于订阅。
    public static func policyFields(forCollection key: String) -> [SyncPolicyField] {
        switch key {
        case "rss.sources": [.incomingAsk, .deletesKeep, .rssAutoDownload, .syncCredentials]
        case "webhooks.endpoints", "plugins.settings": [.incomingAsk, .deletesKeep, .syncCredentials]
        default: [.incomingAsk, .deletesKeep]
        }
    }

    public static func policy(of item: SyncScopeItemDto) -> SyncCollectionPolicyDto {
        item.policy ?? .default
    }

    // MARK: 待处理

    /// 待处理项可执行的动作（顺序 = 展示顺序）。`consent` / `needsPlugin` 需要在插件页处理，这里只能忽略；
    /// 授权从不跨设备继承，也就不提供「接受」。
    public static func actions(for pending: SyncPendingDto) -> [SyncPendingAction] {
        switch pending.kind {
        case .credentials: [.fill, .dismiss]
        case .incoming: [.accept, .dismiss]
        case .bulkDelete: SyncBulkDeleteAction.allCases.map(SyncPendingAction.bulk)
        case .consent, .needsPlugin, .unknown: [.dismiss]
        }
    }

    /// 补填表单是否提供「地址不含凭据」：仅订阅（`rss.sources.*`）的凭据待补填，且缺的字段含地址
    /// （agent 要求该提交带 `values.url`）。
    public static func offersUrlHasNoCredentials(_ pending: SyncPendingDto) -> Bool {
        pending.kind == .credentials && pending.key.hasPrefix("rss.sources.")
            && pendingFields(pending).contains { $0.kind == .url }
    }

    /// 待处理项的类型标题文案键。
    public static func titleKey(_ kind: SyncPendingKind) -> String {
        switch kind {
        case .credentials: "syncPendingCredentials"
        case .consent: "syncPendingConsent"
        case .needsPlugin: "syncPendingNeedsPlugin"
        case .incoming: "syncPendingIncoming"
        case .bulkDelete: "syncPendingBulkDelete"
        case .unknown: "syncPendingTitle"
        }
    }

    public static func actionKey(_ action: SyncPendingAction) -> String {
        switch action {
        case .fill: "syncPendingFill"
        case .accept: "syncPendingAccept"
        case .dismiss: "syncPendingDismiss"
        case .bulk(.follow): "syncBulkDeleteFollow"
        case .bulk(.keep): "syncBulkDeleteKeep"
        case .bulk(.restore): "syncBulkDeleteRestore"
        }
    }

    /// 补填字段名归一（忽略大小写与 `_` / `-`，兼容 `proxyUrl` / `proxy_url`）。
    static func normalized(_ name: String) -> String {
        name.lowercased().filter { $0 != "_" && $0 != "-" }
    }

    /// 补填表单字段（顺序同 `missingFields`）。
    public static func pendingFields(_ pending: SyncPendingDto) -> [SyncPendingField] {
        pending.missingFields.map { name in
            switch normalized(name) {
            case "url": SyncPendingField(name: name, kind: .url, label: .key("rssUrlLabel"))
            case "cookies", "cookie": SyncPendingField(name: name, kind: .cookies, label: .key("rssCookiesLabel"))
            case "proxyurl": SyncPendingField(name: name, kind: .proxyUrl, label: .key("rssProxyLabel"))
            case "providerconfig":
                SyncPendingField(name: name, kind: .providerConfig, label: .key("rssProviderConfigLabel"))
            default: SyncPendingField(name: name, kind: .other, label: .literal(humanizeIdentifier(name)))
            }
        }
    }

    /// 校验并整理补填表单：空白字段忽略；地址必填且须为 http(s)；供应商配置须为空或合法 JSON；
    /// 至少要有一个非空字段。返回的 `values` 以 `missingFields` 原名为键，值均为字符串。
    public static func pendingValues(
        _ pending: SyncPendingDto, inputs: [String: String]
    ) -> Result<[String: JSONValue], SyncPendingFormError> {
        var values: [String: JSONValue] = [:]
        let fields = pendingFields(pending)
        for field in fields {
            let text = (inputs[field.name] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if text.isEmpty {
                if field.kind == .url { return .failure(.required(field: field.name)) }
                continue
            }
            switch field.kind {
            case .url:
                let lower = text.lowercased()
                guard lower.hasPrefix("http://") || lower.hasPrefix("https://"), URL(string: text) != nil else {
                    return .failure(.invalidUrl(field: field.name))
                }
            case .providerConfig:
                guard (try? JSONSerialization.jsonObject(with: Data(text.utf8), options: [.fragmentsAllowed])) != nil else {
                    return .failure(.invalidProviderConfig(field: field.name))
                }
            default: break
            }
            values[field.name] = .string(text)
        }
        if values.isEmpty, let first = fields.first { return .failure(.required(field: first.name)) }
        return .success(values)
    }

    // MARK: 覆盖 / 恢复 / 变更记录

    public static func actionKey(_ action: SyncBulkAction) -> String {
        switch action {
        case .upload: "syncBulkActionUpload"
        case .apply: "syncBulkActionApply"
        case .delete, .unknown: "syncBulkActionDelete"
        }
    }

    /// 清单按动作分段（上传 → 写入 → 删除），段内保持主机顺序；未知动作按「删除」同等谨慎处理。
    public static func groupedChanges(_ plan: SyncBulkPlanDto) -> [(action: SyncBulkAction, changes: [SyncBulkChangeDto])] {
        let order: [SyncBulkAction] = [.upload, .apply, .delete]
        var result: [(action: SyncBulkAction, changes: [SyncBulkChangeDto])] = []
        for action in order {
            let list = plan.changes.filter { change in
                if case .unknown = change.action { return action == .delete }
                return change.action == action
            }
            if !list.isEmpty { result.append((action, list)) }
        }
        return result
    }

    /// 清单里是否有删除（确认按钮用破坏性样式）。
    public static func hasDeletes(_ plan: SyncBulkPlanDto) -> Bool {
        plan.changes.contains { change in
            switch change.action {
            case .delete, .unknown: true
            default: false
            }
        }
    }

    public static func changeKey(_ change: SyncHistoryChange) -> String {
        switch change {
        case .changed, .unknown: "syncHistoryChanged"
        case .added: "syncHistoryAdded"
        case .removed: "syncHistoryRemoved"
        }
    }

    /// 变更记录按时间倒序（最近的在前），同时间保持主机顺序。
    public static func sortedHistory(_ entries: [SyncHistoryEntryDto]) -> [SyncHistoryEntryDto] {
        entries.enumerated().sorted { lhs, rhs in
            lhs.element.atUnixMs != rhs.element.atUnixMs ? lhs.element.atUnixMs > rhs.element.atUnixMs : lhs.offset < rhs.offset
        }.map(\.element)
    }
}
