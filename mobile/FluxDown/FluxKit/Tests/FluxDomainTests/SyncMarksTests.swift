import FluxDomain
import Foundation
import Testing

/// 云同步 v2 行内标记规则：集合成员键、设置行云标记、订阅 / Webhook 徽标、凭据草稿预填、插件等待授权置顶。
struct SyncMarksTests {
    private static func decode<T: Decodable>(_ json: String, as type: T.Type = T.self) throws -> T {
        try ProtocolJSON.decode(T.self, from: Data(json.utf8), what: "test")
    }

    private static func memberKey(_ scope: String, _ id: String) -> String {
        SyncCollections.memberKey(scope: scope, id: id)
    }

    // MARK: 成员键

    @Test func memberKeysMirrorTheRustHashSegment() {
        // 与 `native/protocol/src/sync_collections.rs::member_key`(SHA-256 前 24 位十六进制)同一组向量。
        #expect(Self.memberKey(SyncCollections.pluginsInstalled, "alice@bili") == "plugins.installed.289a396bc2e2a53be05e6296")
        #expect(Self.memberKey(SyncCollections.rssSources, "") == "rss.sources.e3b0c44298fc1c149afbf4c8")
        for scope in SyncCollections.scopes {
            let key = Self.memberKey(scope, "alice@bili-x")
            #expect(SyncCollections.scope(ofMemberKey: key) == scope)
            #expect(SyncCollections.memberIdMatches(key: key, id: "alice@bili-x"))
            #expect(!SyncCollections.memberIdMatches(key: key, id: "mallory@bili"))
        }
        #expect(SyncCollections.scope(ofMemberKey: "rss.sources") == nil)
        #expect(SyncCollections.scope(ofMemberKey: "rss.sources.xyz") == nil)
        #expect(SyncCollections.scope(ofMemberKey: "download.default_segments") == nil)
        // 大写十六进制不是合法成员键段。
        #expect(SyncCollections.scope(ofMemberKey: "rss.sources.E3B0C44298FC1C149AFBF4C8") == nil)
    }

    // MARK: 设置行云标记

    private static func tree() -> SyncScopeDto {
        let rss = SyncCollections.rssSources
        return SyncScopeDto(groups: [
            SyncScopeGroupDto(id: "download", items: [
                SyncScopeItemDto(key: "download.a"),
                SyncScopeItemDto(key: "download.b", synced: false, state: .local),
                SyncScopeItemDto(key: "download.u", synced: false, state: .unsupported),
            ]),
            SyncScopeGroupDto(id: "rss", items: [
                SyncScopeItemDto(key: rss, kind: .collection, children: [
                    SyncScopeItemDto(key: memberKey(rss, "s1"), kind: .member, lastDevice: "Laptop"),
                    SyncScopeItemDto(key: memberKey(rss, "s2"), kind: .member, synced: false, state: .local),
                    SyncScopeItemDto(key: memberKey(rss, "s3"), kind: .member, state: .dirty, lastDevice: ""),
                    SyncScopeItemDto(key: memberKey(rss, "s4"), kind: .member, state: .pending),
                ]),
            ]),
            SyncScopeGroupDto(id: "webhooks", items: [
                SyncScopeItemDto(key: SyncCollections.webhookEndpoints, kind: .collection, synced: false, state: .local, children: [
                    SyncScopeItemDto(key: memberKey(SyncCollections.webhookEndpoints, "w1"), kind: .member),
                ]),
            ]),
        ])
    }

    @Test func rowMarkFollowsTheScopeTree() {
        let index = SyncScopeIndex(Self.tree())
        #expect(index.loaded)

        // 同步中:点击改为本机专属,不需要取向。
        let synced = SyncScopeRules.rowMark(syncKeys: ["download.a"], localOnlyKeys: [], index: index)
        #expect(synced?.state == .synced)
        #expect(synced?.toggle == SyncScopeToggle(keys: ["download.a"], synced: false))
        #expect(synced?.toggle.needsPrefer == false)
        #expect(synced?.tooltipKey == "syncRowToggleOn")

        // 本机专属:点击恢复同步,必须先选取向。
        let local = SyncScopeRules.rowMark(syncKeys: ["download.b"], localOnlyKeys: [], index: index)
        #expect(local?.state == .local)
        #expect(local?.toggle == SyncScopeToggle(keys: ["download.b"], synced: true))
        #expect(local?.toggle.needsPrefer == true)
        #expect(local?.tooltipKey == "syncRowToggleOff")

        // 一行多个键:任一键本机专属即为本机专属,切换只带这些键。
        let mixed = SyncScopeRules.rowMark(syncKeys: ["download.a", "download.b"], localOnlyKeys: [], index: index)
        #expect(mixed?.state == .local)
        #expect(mixed?.toggle.keys == ["download.b"])

        // 不支持 / 主机没有的键不显示标记。
        #expect(SyncScopeRules.rowMark(syncKeys: ["download.u"], localOnlyKeys: [], index: index) == nil)
        #expect(SyncScopeRules.rowMark(syncKeys: ["nope"], localOnlyKeys: [], index: index) == nil)
        #expect(SyncScopeRules.rowMark(syncKeys: [], localOnlyKeys: [], index: index) == nil)
    }

    @Test func rowMarkFallsBackToLocalOnlyKeysOnOldHosts() {
        let index = SyncScopeIndex.empty
        #expect(!index.loaded)
        #expect(SyncScopeRules.rowMark(syncKeys: ["x"], localOnlyKeys: ["x"], index: index)?.state == .local)
        #expect(SyncScopeRules.rowMark(syncKeys: ["x"], localOnlyKeys: [], index: index)?.state == .synced)
        #expect(SyncScopeIndex(nil).loaded == false)
    }

    @Test func rowMarkHidesGenerationTwoKeysWithoutTheScopeTree() {
        // 旧主机 / 树未到达：第 2 代键没有可切换的开关（旧主机会以 `UnknownKey` 拒绝）。
        #expect(SyncScopeRules.rowMark(syncKeys: ["proxy.mode"], localOnlyKeys: [], index: .empty) == nil)
        #expect(SyncScopeRules.rowMark(syncKeys: ["download.upload_limit_bytes"], localOnlyKeys: [], index: .empty) == nil)
        let mixed = SyncScopeRules.rowMark(
            syncKeys: ["download.max_concurrent_tasks", "download.upload_limit_bytes"], localOnlyKeys: [], index: .empty
        )
        #expect(mixed?.toggle.keys == ["download.max_concurrent_tasks"])
    }

    // MARK: 订阅 / Webhook 徽标

    @Test func memberMarkOnlyShowsForSyncedMembersOfSyncedCollections() {
        let index = SyncScopeIndex(Self.tree())
        let rss = SyncCollections.rssSources
        let mark = SyncScopeRules.memberMark(index.member(scope: rss, id: "s1"))
        #expect(mark?.deviceName == "Laptop")

        // 本机专属 / 待处理的成员、主机没有列出的成员不标。
        #expect(SyncScopeRules.memberMark(index.member(scope: rss, id: "s2")) == nil)
        #expect(SyncScopeRules.memberMark(index.member(scope: rss, id: "s4")) == nil)
        #expect(SyncScopeRules.memberMark(index.member(scope: rss, id: "zzz")) == nil)
        #expect(SyncScopeRules.memberMark(nil) == nil)

        // 待上传仍算已同步;空设备名按没有记录处理。
        let dirty = SyncScopeRules.memberMark(index.member(scope: rss, id: "s3"))
        #expect(dirty != nil && dirty?.deviceName == nil)

        // 集合范围本身没在同步:成员不进索引。
        #expect(index.member(scope: SyncCollections.webhookEndpoints, id: "w1") == nil)
    }

    // MARK: 凭据草稿与预填

    private static func pending() -> [SyncPendingDto] {
        [
            SyncPendingDto(id: "1", kind: .credentials, key: memberKey(SyncCollections.rssSources, "s9"), label: "A", missingFields: ["url"]),
            SyncPendingDto(id: "2", kind: .credentials, key: memberKey(SyncCollections.webhookEndpoints, "w"), label: "W"),
            SyncPendingDto(id: "3", kind: .incoming, key: memberKey(SyncCollections.rssSources, "s8"), label: "I"),
            SyncPendingDto(id: "4", kind: .consent, key: memberKey(SyncCollections.pluginsInstalled, "p2@x"), label: "P2"),
            SyncPendingDto(id: "5", kind: .consent, key: memberKey(SyncCollections.pluginsInstalled, "p3@x"), label: "P3"),
        ]
    }

    @Test func credentialDraftsAreScopedToTheirCollection() {
        let all = Self.pending()
        #expect(SyncScopeRules.credentialDrafts(all, scope: SyncCollections.rssSources).map(\.id) == ["1"])
        #expect(SyncScopeRules.credentialDrafts(all, scope: SyncCollections.webhookEndpoints).map(\.id) == ["2"])
        #expect(SyncScopeRules.credentialDrafts(all, scope: SyncCollections.pluginsInstalled).isEmpty)
    }

    @Test func prefillMatchesSharedFieldsByNormalizedName() throws {
        let pending: SyncPendingDto = try Self.decode(
            #"{"id":"p","kind":"credentials","key":"rss.sources.x","label":"A","missingFields":["proxyUrl","cookies","url"],"fields":{"proxy_url":"socks5://h:1","name":"n","cookies":""}}"#
        )
        // 只带缺失字段;空字符串与未共享的字段不预填。
        #expect(SyncScopeRules.pendingPrefill(pending) == ["proxyUrl": "socks5://h:1"])
        #expect(SyncScopeRules.pendingPrefill(SyncPendingDto(id: "p", kind: .credentials, key: "k", label: "A", missingFields: ["url"])).isEmpty)
    }

    // MARK: 插件等待授权

    @Test func consentPendingPinsPluginsWithoutReorderingTheRest() throws {
        let plugins: [PluginDto] = try Self.decode(
            #"[{"identity":"p1@x","name":"P1","version":"1","enabled":true},{"identity":"p2@x","name":"P2","version":"1","enabled":true},{"identity":"p3@x","name":"P3","version":"1","enabled":true},{"identity":"p4@x","name":"P4","version":"1","enabled":true}]"#
        )
        #expect(SyncScopeRules.consentPending(Self.pending()).map(\.id) == ["4", "5"])

        let pinned = SyncScopeRules.pinConsentPending(plugins, pending: Self.pending())
        #expect(pinned.pinned == 2)
        #expect(pinned.plugins.map(\.identity) == ["p2@x", "p3@x", "p1@x", "p4@x"])

        // 没有等待授权的项:原样返回。
        let none = SyncScopeRules.pinConsentPending(plugins, pending: [])
        #expect(none.pinned == 0 && none.plugins.map(\.identity) == plugins.map(\.identity))
    }

    // MARK: 设置键 -> 同步键

    @Test func settingKeysMapToTheirSyncKeys() {
        #expect(SettingsCatalog.syncKeys(for: "max_concurrent_tasks") == ["download.max_concurrent_tasks"])
        #expect(SettingsCatalog.syncKeys(for: "proxy_mode") == ["proxy.mode"])
        #expect(SettingsCatalog.syncKeys(for: "general.locale") == ["general.locale"])
        #expect(SettingsCatalog.syncKeys(for: "no.such.key").isEmpty)
    }
}
