import CryptoKit
import Foundation

// 云同步 v2 的行内标记规则:设置行云标记、订阅 / Webhook 的同步徽标与凭据草稿、插件等待授权置顶。
// 数据来自 `agent.sync.scope`(`SyncScopeDto`)与 `agent.sync.pending`(`SyncPendingDto`);
// 集合成员键镜像 `native/protocol/src/sync_collections.rs`。

/// 集合范围键与成员键(`<范围键>.<成员 id 的 SHA-256 前 24 位十六进制>`)。
public enum SyncCollections {
    public static let rssSources = "rss.sources"
    public static let webhookEndpoints = "webhooks.endpoints"
    public static let pluginsInstalled = "plugins.installed"
    public static let pluginSettings = "plugins.settings"

    public static let scopes = [rssSources, webhookEndpoints, pluginsInstalled, pluginSettings]

    /// 成员键段长度(十六进制字符数)。
    private static let segmentLength = 24

    /// 集合成员 id(RSS 订阅 id / Webhook 端点 id / 插件 identity)→ 同步键。
    public static func memberKey(scope: String, id: String) -> String {
        let digest = SHA256.hash(data: Data(id.utf8))
        let segment = digest.prefix(segmentLength / 2).map { String(format: "%02x", $0) }.joined()
        return "\(scope).\(segment)"
    }

    /// 同步键所属的集合范围键;不是集合成员键为 nil。
    public static func scope(ofMemberKey key: String) -> String? {
        scopes.first { scope in
            guard key.hasPrefix(scope + ".") else { return false }
            let segment = key.dropFirst(scope.count + 1)
            return segment.utf8.count == segmentLength
                && segment.utf8.allSatisfy { ($0 >= 0x30 && $0 <= 0x39) || ($0 >= 0x61 && $0 <= 0x66) }
        }
    }

    /// 成员 id 与键一致(同一 id 总映射到同一键)。
    public static func memberIdMatches(key: String, id: String) -> Bool {
        guard let scope = scope(ofMemberKey: key) else { return false }
        return memberKey(scope: scope, id: id) == key
    }
}

/// 同步范围树的查找索引:设置键 → 项、集合成员键 → 成员(仅集合范围本身在同步时)。
public struct SyncScopeIndex: Sendable, Hashable {
    /// 范围树已取到(旧主机 / 尚未取到为 false,此时设置行回退 `localOnlyKeys`)。
    public let loaded: Bool
    private let items: [String: SyncScopeItemDto]
    private let members: [String: SyncScopeItemDto]

    public static let empty = SyncScopeIndex(nil)

    public init(_ tree: SyncScopeDto?) {
        guard let tree else {
            loaded = false
            items = [:]
            members = [:]
            return
        }
        var items: [String: SyncScopeItemDto] = [:]
        var members: [String: SyncScopeItemDto] = [:]
        for group in tree.groups {
            for item in group.items {
                items[item.key] = item
                guard item.kind == .collection, item.synced else { continue }
                for child in item.children { members[child.key] = child }
            }
        }
        loaded = true
        self.items = items
        self.members = members
    }

    /// 设置项(同步目录键)。
    public func setting(_ key: String) -> SyncScopeItemDto? { items[key] }

    /// 集合成员:集合范围在同步且主机列出了该成员。
    public func member(scope: String, id: String) -> SyncScopeItemDto? {
        members[SyncCollections.memberKey(scope: scope, id: id)]
    }
}

/// 订阅 / Webhook 行上的「已同步」徽标。
public struct SyncMemberMark: Sendable, Hashable {
    /// 最近写入该成员的设备名(主机没有记录为 nil)。
    public let deviceName: String?
}

/// 设置行云标记:状态与点击后应发送的切换。
public struct SyncRowMark: Sendable, Hashable {
    public enum State: Sendable, Hashable {
        /// 所有键都在同步:点击改为本机专属。
        case synced
        /// 至少一个键是本机专属:点击恢复同步(需先选取向)。
        case local
    }

    public let state: State
    public let toggle: SyncScopeToggle

    /// 提示 / VoiceOver 文案键。
    public var tooltipKey: String { state == .synced ? "syncRowToggleOn" : "syncRowToggleOff" }
}

public extension SyncScopeRules {
    // MARK: 设置行云标记

    /// 一行(一个或几个同步目录键)的云标记。
    ///
    /// 范围树已取到时按树判定(主机没有该键 / 此设备不支持的键不显示标记);旧主机与树尚未到达时按
    /// `localOnlyKeys`。没有任何可切换键返回 nil。
    static func rowMark(syncKeys: [String], localOnlyKeys: Set<String>, index: SyncScopeIndex) -> SyncRowMark? {
        var synced: [String] = []
        var local: [String] = []
        for key in syncKeys {
            if index.loaded {
                guard let item = index.setting(key), isToggleable(item) else { continue }
                if item.synced { synced.append(key) } else { local.append(key) }
            } else if SettingsCatalog.generation2SyncKeys.contains(key) {
                // 旧主机 / 树未到达：目录只有第 1 代键，第 2 代键没有可切换的开关（旧主机会以 `UnknownKey` 拒绝）。
                continue
            } else if localOnlyKeys.contains(key) {
                local.append(key)
            } else {
                synced.append(key)
            }
        }
        if !local.isEmpty { return SyncRowMark(state: .local, toggle: SyncScopeToggle(keys: local, synced: true)) }
        if synced.isEmpty { return nil }
        return SyncRowMark(state: .synced, toggle: SyncScopeToggle(keys: synced, synced: false))
    }

    // MARK: 订阅 / Webhook

    /// 成员的「已同步」徽标:集合在同步、成员在同步且与云端一致或待上传;其余(本机专属 / 待处理 / 不支持)不标。
    static func memberMark(_ item: SyncScopeItemDto?) -> SyncMemberMark? {
        guard let item, item.synced else { return nil }
        switch item.state {
        case .synced, .dirty: break
        default: return nil
        }
        let device = item.lastDevice.flatMap { $0.isEmpty ? nil : $0 }
        return SyncMemberMark(deviceName: device)
    }

    /// 某集合下等待补填凭据的草稿(别的设备新增、本机还没创建的成员)。
    static func credentialDrafts(_ pending: [SyncPendingDto], scope: String) -> [SyncPendingDto] {
        pending.filter { $0.kind == .credentials && SyncCollections.scope(ofMemberKey: $0.key) == scope }
    }

    /// 补填表单预填:`fields`(共享字段,不含凭据)里与缺失字段同名(忽略大小写与 `_` / `-`)的字符串值。
    static func pendingPrefill(_ pending: SyncPendingDto) -> [String: String] {
        guard case let .object(shared) = pending.fields else { return [:] }
        var normalizedShared: [String: String] = [:]
        for (name, value) in shared {
            guard let text = value.stringValue, !text.isEmpty else { continue }
            normalizedShared[normalized(name)] = text
        }
        var result: [String: String] = [:]
        for name in pending.missingFields {
            if let text = normalizedShared[normalized(name)] { result[name] = text }
        }
        return result
    }

    // MARK: 插件

    /// 同步来的、等待本机授权的插件待处理项。
    static func consentPending(_ pending: [SyncPendingDto]) -> [SyncPendingDto] {
        pending.filter { $0.kind == .consent }
    }

    /// 插件列表:等待授权的置顶(两段内各自保持原顺序)。返回排序后的列表与置顶数。
    static func pinConsentPending(
        _ plugins: [PluginDto], pending: [SyncPendingDto]
    ) -> (plugins: [PluginDto], pinned: Int) {
        let keys = Set(consentPending(pending).map(\.key))
        if keys.isEmpty { return (plugins, 0) }
        let isPinned: (PluginDto) -> Bool = {
            keys.contains(SyncCollections.memberKey(scope: SyncCollections.pluginsInstalled, id: $0.identity))
        }
        let pinned = plugins.filter(isPinned)
        return (pinned + plugins.filter { !isPinned($0) }, pinned.count)
    }
}
