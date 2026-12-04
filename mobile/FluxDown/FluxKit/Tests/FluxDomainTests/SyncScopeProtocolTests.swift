import FluxDomain
import Foundation
import Testing

/// 云同步 v2：范围树 / 集合策略 / 待处理 / 覆盖与恢复 / 变更记录的 DTO 解码（真实 serde 形状）与呈现规则。
struct SyncScopeProtocolTests {
    private static func decode<T: Decodable>(_ json: String, as type: T.Type = T.self) throws -> T {
        try ProtocolJSON.decode(T.self, from: Data(json.utf8), what: "test")
    }

    private static func encode(_ value: some Encodable) throws -> String {
        String(decoding: try ProtocolJSON.encode(value, what: "test"), as: UTF8.self)
    }

    // MARK: 状态与方法名

    @Test func statusCarriesPendingCountAndDefaultsToZero() throws {
        let status = try Self.decode(
            #"{"enabled":true,"revision":3,"dirtyKeys":[],"localOnlyKeys":[],"pendingCount":4}"#, as: SyncStatusDto.self
        )
        #expect(status.pendingCount == 4)
        // 旧 agent 不下发。
        #expect(try Self.decode(#"{"enabled":true,"revision":3,"dirtyKeys":[]}"#, as: SyncStatusDto.self).pendingCount == 0)
        #expect(SyncStatusDto(pendingCount: 2).pendingCount == 2)
    }

    @Test func oldHostsAreDetectedByUnsupported() {
        #expect(SyncScopeRules.isScopeUnavailable(HostError(.unsupported, message: "method not found")))
        #expect(!SyncScopeRules.isScopeUnavailable(HostError(.unavailable, retryable: true, message: "offline")))
        #expect(!SyncScopeRules.isScopeUnavailable(HostError(.internal, message: "boom")))
        #expect(!SyncScopeRules.isScopeUnavailable(HostError(.notFound, message: "")))
    }

    @Test func storeFiltersPlanAndHistoryOfHiddenGroups() {
        let plan = SyncBulkPlanDto(changes: [
            SyncBulkChangeDto(key: "bt.enabled", action: .upload),
            SyncBulkChangeDto(key: "plugins.installed", action: .delete),
            SyncBulkChangeDto(key: "rss.sources.abc", label: "Movies", action: .apply),
            SyncBulkChangeDto(key: "download.max_concurrent_tasks", action: .upload),
        ], applied: true)
        let store = SyncScopeRules.hiddenGroupIDs(full: false, webhooks: false)
        let visible = SyncScopeRules.visibleChanges(plan, hidden: store)
        #expect(visible.changes.map(\.key) == ["rss.sources.abc", "download.max_concurrent_tasks"] && visible.applied)
        #expect(!SyncScopeRules.hasDeletes(visible))
        #expect(SyncScopeRules.visibleChanges(plan, hidden: []).changes.count == 4)

        let entries = [
            SyncHistoryEntryDto(id: "1", key: "bt.guard.enabled", atUnixMs: 1),
            SyncHistoryEntryDto(id: "2", key: "proxy.mode", atUnixMs: 2),
            SyncHistoryEntryDto(id: "3", key: "webhooks.endpoints.x", atUnixMs: 3),
        ]
        #expect(SyncScopeRules.visibleHistory(entries, hidden: store).map(\.id) == ["2"])
        #expect(SyncScopeRules.visibleHistory(entries, hidden: []).count == 3)
    }

    @Test func groupBadgeSummarisesItemsAndMembers() {
        func group(_ items: [SyncScopeItemDto]) -> SyncScopeGroupDto { SyncScopeGroupDto(id: "rss", items: items) }
        let clean = Self.item("a")
        #expect(SyncScopeRules.groupBadge(group([clean])) == nil)
        #expect(SyncScopeRules.groupBadge(group([Self.item("a", state: .dirty)])) == SyncBadge(labelKey: "syncStateDirty", tone: .accent))
        let pendingMember = Self.item("rss.sources.a", state: .pending, kind: .member)
        let collection = Self.item("rss.sources", state: .dirty, kind: .collection, children: [pendingMember])
        #expect(SyncScopeRules.groupBadge(group([collection])) == SyncBadge(labelKey: "syncPendingTitle", tone: .warning))
        #expect(SyncScopeRules.groupBadge(group([Self.item("a", state: .tooLarge), Self.item("b", state: .dirty)]))
            == SyncBadge(labelKey: "syncStateTooLarge", tone: .warning))
        // 本机专属 / 不支持不算需要关注。
        #expect(SyncScopeRules.groupBadge(group([Self.item("a", synced: false), Self.item("b", state: .unsupported)])) == nil)
    }

    @Test func methodNamesMatchTheProtocol() {
        #expect(HostMethod.agentSyncScope == "agent.sync.scope")
        #expect(HostMethod.agentSyncSetCollectionPolicy == "agent.sync.setCollectionPolicy")
        #expect(HostMethod.agentSyncPending == "agent.sync.pending")
        #expect(HostMethod.agentSyncAcceptPending == "agent.sync.acceptPending")
        #expect(HostMethod.agentSyncDismissPending == "agent.sync.dismissPending")
        #expect(HostMethod.agentSyncOverwriteCloud == "agent.sync.overwriteCloud")
        #expect(HostMethod.agentSyncRestoreFromCloud == "agent.sync.restoreFromCloud")
        #expect(HostMethod.agentSyncHistory == "agent.sync.history")
        #expect(HostMethod.agentSyncRevert == "agent.sync.revert")
    }

    // MARK: DTO 解码

    private static let scopeJSON = """
    {"groups":[
      {"id":"download","items":[
        {"key":"download.max_concurrent_tasks","kind":"setting","label":"download.max_concurrent_tasks",
         "synced":true,"defaultSynced":true,"overridden":false,"state":"synced","hasLocalFields":false},
        {"key":"download.upload_limit_bytes","kind":"setting","label":"download.upload_limit_bytes",
         "synced":false,"defaultSynced":true,"overridden":true,"state":"local","hasLocalFields":false,
         "lastDevice":"NAS","editedAtUnixMs":1760000000000}]},
      {"id":"rss","items":[
        {"key":"rss.sources","kind":"collection","label":"rss.sources","synced":true,"defaultSynced":true,
         "overridden":false,"state":"synced","hasLocalFields":false,
         "policy":{"incoming":"ask","deletes":"keep","rssAutoDownload":false},
         "children":[
           {"key":"rss.sources.aaaa","kind":"member","label":"Movies","synced":true,"defaultSynced":true,
            "overridden":false,"state":"pending","reason":"credentials","hasLocalFields":true},
           {"key":"rss.sources.bbbb","kind":"member","label":"Anime","synced":false,"defaultSynced":true,
            "overridden":true,"state":"local","hasLocalFields":false}]}]},
      {"id":"future","items":[
        {"key":"x","kind":"hologram","label":"x","synced":true,"defaultSynced":true,"overridden":false,
         "state":"quantum","futureField":1}]}
    ]}
    """

    @Test func scopeTreeDecodesSerdeShapeAndToleratesUnknownValues() throws {
        let scope = try Self.decode(Self.scopeJSON, as: SyncScopeDto.self)
        #expect(scope.groups.map(\.id) == ["download", "rss", "future"])
        let download = scope.groups[0].items
        #expect(download[0].kind == .setting && download[0].state == .synced)
        #expect(download[1].state == .local && !download[1].synced && download[1].overridden)
        #expect(download[1].lastDevice == "NAS" && download[1].editedAtUnixMs == 1_760_000_000_000)
        #expect(download[0].children.isEmpty && download[0].policy == nil && download[0].reason == nil)

        let rss = scope.groups[1].items[0]
        #expect(rss.kind == .collection)
        #expect(rss.policy == SyncCollectionPolicyDto(incoming: .ask, deletes: .keep, rssAutoDownload: false))
        #expect(rss.children.map(\.key) == ["rss.sources.aaaa", "rss.sources.bbbb"])
        #expect(rss.children[0].state == .pending && rss.children[0].reason == "credentials" && rss.children[0].hasLocalFields)
        #expect(rss.children[0].label == "Movies")

        // 未知 kind / state 落入 unknown，不让整棵树解码失败。
        let future = scope.groups[2].items[0]
        #expect(future.kind == .unknown("hologram"))
        #expect(future.state == .unknown("quantum"))
    }

    @Test func scopeItemDefaultsWhenOptionalFieldsAreOmitted() throws {
        let item = try Self.decode(#"{"key":"a.b"}"#, as: SyncScopeItemDto.self)
        #expect(item.kind == .setting && item.label == "a.b" && item.synced && item.defaultSynced)
        #expect(item.state == .synced && !item.overridden && !item.hasLocalFields && item.children.isEmpty)
        #expect(try Self.decode("{}", as: SyncScopeDto.self).groups.isEmpty)
    }

    @Test func collectionPolicyDefaultsAndRoundTrips() throws {
        #expect(try Self.decode("{}", as: SyncCollectionPolicyDto.self) == .default)
        #expect(SyncCollectionPolicyDto.default == SyncCollectionPolicyDto(incoming: .auto, deletes: .follow, rssAutoDownload: true))
        #expect(!SyncCollectionPolicyDto.default.syncCredentials)
        let params = SyncCollectionPolicyParams(
            collection: "rss.sources", policy: SyncCollectionPolicyDto(incoming: .ask, deletes: .follow, rssAutoDownload: false)
        )
        #expect(try Self.encode(params)
            == #"{"collection":"rss.sources","policy":{"deletes":"follow","incoming":"ask","rssAutoDownload":false,"syncCredentials":false}}"#)
        // 缺省 = false；显式 true 解码与编码往返。
        #expect(try !Self.decode(#"{"incoming":"ask"}"#, as: SyncCollectionPolicyDto.self).syncCredentials)
        let creds = try Self.decode(#"{"syncCredentials":true}"#, as: SyncCollectionPolicyDto.self)
        #expect(creds.syncCredentials && creds.incoming == .auto && creds.rssAutoDownload)
        let sent = SyncCollectionPolicyParams(collection: "webhooks.endpoints", policy: creds)
        #expect(try Self.encode(sent).contains(#""syncCredentials":true"#))
        #expect(try Self.decode(Self.encode(sent), as: SyncCollectionPolicyParams.self) == sent)
        // 主机新增的取值原样往返。
        let future = try Self.decode(#"{"incoming":"sometimes","deletes":"follow"}"#, as: SyncCollectionPolicyDto.self)
        #expect(future.incoming == .unknown("sometimes"))
        #expect(try Self.encode(future).contains(#""incoming":"sometimes""#))
    }

    @Test func pendingDecodesEveryKindAndTolerantDefaults() throws {
        let list = try Self.decode(
            """
            [{"id":"p1","kind":"credentials","key":"rss.sources.aaaa","label":"Movies","missingFields":["url","cookies"],
              "fields":{"name":"Movies","enabled":true},"sourceDevice":"NAS"},
             {"id":"p2","kind":"bulkDelete","key":"rss.sources","label":"RSS","members":["A","B","C","D"]},
             {"id":"p3","kind":"incoming","key":"rss.sources.cccc","label":"News"},
             {"id":"p4","kind":"consent","key":"plugins.dddd","label":"Plugin"},
             {"id":"p5","kind":"needsPlugin","key":"rss.sources.eeee","label":"Feed"},
             {"id":"p6","kind":"telepathy","key":"k","label":"?"}]
            """,
            as: [SyncPendingDto].self
        )
        #expect(list.map(\.kind) == [.credentials, .bulkDelete, .incoming, .consent, .needsPlugin, .unknown("telepathy")])
        #expect(list[0].missingFields == ["url", "cookies"] && list[0].sourceDevice == "NAS")
        #expect(list[0].fields["name"]?.stringValue == "Movies")
        #expect(list[1].members.count == 4 && list[1].missingFields.isEmpty && list[1].fields == .null)
        #expect(list[2].sourceDevice == nil)
    }

    @Test func bulkAndHistoryDecode() throws {
        let plan = try Self.decode(
            #"{"changes":[{"key":"rss.sources.a","label":"Movies","action":"delete"},{"key":"proxy.mode","label":"proxy.mode","action":"upload"},{"key":"k","label":"k","action":"teleport"}],"applied":false}"#,
            as: SyncBulkPlanDto.self
        )
        #expect(plan.changes.map(\.action) == [.delete, .upload, .unknown("teleport")] && !plan.applied)
        #expect(try Self.decode("{}", as: SyncBulkPlanDto.self) == SyncBulkPlanDto())

        let history = try Self.decode(
            #"[{"id":"h1","key":"proxy.mode","label":"proxy.mode","change":"changed","deviceName":"iPhone","atUnixMs":1760000000000,"revertible":true},{"id":"h2","key":"plugins.x","label":"X","change":"removed","atUnixMs":5,"revertible":false}]"#,
            as: [SyncHistoryEntryDto].self
        )
        #expect(history[0].change == .changed && history[0].deviceName == "iPhone" && history[0].revertible)
        #expect(history[1].deviceName == nil && !history[1].revertible)
    }

    // MARK: 参数编码

    @Test func paramsEncodeToTheWireShape() throws {
        // 取向只在恢复同步时发送；省略 = 云端（旧语义）。
        let off = SyncScopeToggle(keys: ["proxy.mode"], synced: false)
        #expect(try Self.encode(off.params(prefer: .local)) == #"{"keys":["proxy.mode"],"localOnly":true}"#)
        let on = SyncScopeToggle(keys: ["proxy.mode"], synced: true)
        #expect(try Self.encode(on.params(prefer: .local)) == #"{"keys":["proxy.mode"],"localOnly":false,"prefer":"local"}"#)
        #expect(try Self.encode(on.params(prefer: .cloud)) == #"{"keys":["proxy.mode"],"localOnly":false,"prefer":"cloud"}"#)
        #expect(try Self.encode(SyncLocalOnlyParams(keys: ["a"], localOnly: false)) == #"{"keys":["a"],"localOnly":false}"#)

        #expect(try Self.encode(SyncAcceptPendingParams(id: "p1", values: ["url": .string("https://a.b/rss")]))
            == #"{"id":"p1","values":{"url":"https:\/\/a.b\/rss"}}"#.replacingOccurrences(of: #"\/"#, with: "/"))
        #expect(try Self.encode(SyncAcceptPendingParams(id: "p2", bulkDelete: .keep)) == #"{"action":"keep","id":"p2","values":{}}"#)
        #expect(try Self.encode(SyncPendingIdParams(id: "p3")) == #"{"id":"p3"}"#)
        #expect(try Self.encode(SyncBulkParams(dryRun: true)) == #"{"dryRun":true}"#)
        #expect(try Self.encode(SyncHistoryRevertParams(id: "h1")) == #"{"id":"h1"}"#)
        #expect(SyncBulkDeleteAction.allCases.map(\.rawValue) == ["follow", "keep", "restore"])
    }

    // MARK: 分组可见性（store 不含 P2P 与插件）

    @Test func storeHidesP2PPluginsAndWebhooksButFullKeepsP2P() throws {
        let scope = try Self.decode(
            #"{"groups":[{"id":"general","items":[{"key":"general.locale"}]},{"id":"bt","items":[{"key":"bt.enabled"}]},{"id":"btGuard","items":[{"key":"bt.guard.enabled"}]},{"id":"ed2k","items":[{"key":"ed2k.enable_kad"}]},{"id":"plugins","items":[{"key":"plugins.installed","kind":"collection"}]},{"id":"webhooks","items":[{"key":"webhooks.endpoints","kind":"collection"}]},{"id":"rss","items":[{"key":"rss.sources","kind":"collection"}]},{"id":"empty","items":[]}]}"#,
            as: SyncScopeDto.self
        )
        let store = SyncScopeRules.hiddenGroupIDs(full: false, webhooks: false)
        #expect(SyncScopeRules.visibleGroups(scope, hidden: store).map(\.id) == ["general", "rss"])
        let full = SyncScopeRules.hiddenGroupIDs(full: true, webhooks: false)
        #expect(SyncScopeRules.visibleGroups(scope, hidden: full).map(\.id) == ["general", "bt", "btGuard", "ed2k", "plugins", "rss"])
        #expect(SyncScopeRules.hiddenGroupIDs(full: true, webhooks: true).isEmpty)
    }

    @Test func groupIDMirrorsTheProtocolGrouping() {
        #expect(SyncScopeRules.groupID(forKey: "bt.guard.enabled") == "btGuard")
        #expect(SyncScopeRules.groupID(forKey: "bt.enabled") == "bt")
        #expect(SyncScopeRules.groupID(forKey: "download.notify_on_complete") == "notify")
        #expect(SyncScopeRules.groupID(forKey: "desktop.sound.task_failed") == "notify")
        #expect(SyncScopeRules.groupID(forKey: "desktop.shortcuts.app") == "general")
        #expect(SyncScopeRules.groupID(forKey: "custom_categories") == "categories")
        #expect(SyncScopeRules.groupID(forKey: "rss.sources.abc") == "rss")
        #expect(SyncScopeRules.groupID(forKey: "webhooks.endpoints") == "webhooks")
        #expect(SyncScopeRules.groupID(forKey: "plugins.0123abcd.settings") == "plugins")
        #expect(SyncScopeRules.groupID(forKey: "appearance.custom_themes.x") == "appearance")
        #expect(SyncScopeRules.groupID(forKey: "proxy.rules") == "proxy")
        // 与旧分组表保持一致：每个旧分组键的归属不变。
        for group in SyncRules.groups {
            for key in group.keys { #expect(SyncScopeRules.groupID(forKey: key) == group.id.rawValue, "\(key)") }
        }
    }

    @Test func pendingVisibilityFollowsHiddenGroups() throws {
        let list = try Self.decode(
            #"[{"id":"1","kind":"credentials","key":"rss.sources.a","label":"A"},{"id":"2","kind":"consent","key":"plugins.b","label":"B"},{"id":"3","kind":"needsPlugin","key":"rss.sources.c","label":"C"},{"id":"4","kind":"credentials","key":"webhooks.endpoints.d","label":"D"},{"id":"5","kind":"bulkDelete","key":"plugins.installed","label":"E"}]"#,
            as: [SyncPendingDto].self
        )
        let store = SyncScopeRules.hiddenGroupIDs(full: false, webhooks: false)
        #expect(SyncScopeRules.visiblePending(list, hidden: store).map(\.id) == ["1"])
        let full = SyncScopeRules.hiddenGroupIDs(full: true, webhooks: false)
        #expect(SyncScopeRules.visiblePending(list, hidden: full).map(\.id) == ["1", "2", "3", "5"])
        #expect(SyncScopeRules.visiblePending(list, hidden: []).count == 5)
    }

    // MARK: 开关

    private static func item(
        _ key: String, synced: Bool = true, defaultSynced: Bool = true, state: SyncScopeItemState? = nil,
        kind: SyncScopeItemKind = .setting, children: [SyncScopeItemDto] = []
    ) -> SyncScopeItemDto {
        SyncScopeItemDto(
            key: key, kind: kind, synced: synced, defaultSynced: defaultSynced,
            state: state ?? (synced ? .synced : .local), children: children
        )
    }

    @Test func groupStateAndToggleFollowTheCoreAndDeviceRule() throws {
        // 全部同步 → 关闭时只发当前同步中的项。
        let all = SyncScopeGroupDto(id: "appearance", items: [Self.item("appearance.a"), Self.item("appearance.b")])
        #expect(SyncScopeRules.groupState(all) == .sync)
        #expect(SyncScopeRules.groupToggle(all) == SyncScopeToggle(keys: ["appearance.a", "appearance.b"], synced: false))

        // 部分本机专属 → 混合；点按恢复同步，只发本机专属的项，并要求取向。
        let mixed = SyncScopeGroupDto(id: "appearance", items: [Self.item("appearance.a"), Self.item("appearance.b", synced: false)])
        #expect(SyncScopeRules.groupState(mixed) == .mixed)
        let restore = try #require(SyncScopeRules.groupToggle(mixed))
        #expect(restore == SyncScopeToggle(keys: ["appearance.b"], synced: true) && restore.needsPrefer)

        // 全部本机专属 → 本机专属；点按恢复全部。
        let local = SyncScopeGroupDto(id: "appearance", items: [Self.item("appearance.a", synced: false), Self.item("appearance.b", synced: false)])
        #expect(SyncScopeRules.groupState(local) == .local)
        #expect(SyncScopeRules.groupToggle(local)?.keys == ["appearance.a", "appearance.b"])

        // 默认本机专属的设备相关项不触发「混合」，恢复同步也不动它们。
        let bt = SyncScopeGroupDto(id: "bt", items: [
            Self.item("bt.enabled"), Self.item("bt.dht"),
            Self.item("bt.upload_slots", synced: false, defaultSynced: false),
        ])
        #expect(SyncScopeRules.groupState(bt) == .sync)
        #expect(SyncScopeRules.groupToggle(bt)?.keys == ["bt.enabled", "bt.dht"])
        let btMixed = SyncScopeGroupDto(id: "bt", items: [
            Self.item("bt.enabled", synced: false), Self.item("bt.dht"),
            Self.item("bt.upload_slots", synced: false, defaultSynced: false),
        ])
        #expect(SyncScopeRules.groupState(btMixed) == .mixed)
        #expect(SyncScopeRules.groupToggle(btMixed)?.keys == ["bt.enabled"])
        let btCoreLocal = SyncScopeGroupDto(id: "bt", items: [
            Self.item("bt.enabled", synced: false), Self.item("bt.upload_slots", synced: false, defaultSynced: false),
        ])
        #expect(SyncScopeRules.groupState(btCoreLocal) == .local)
        let btDeviceOn = SyncScopeGroupDto(id: "bt", items: [
            Self.item("bt.enabled", synced: false), Self.item("bt.upload_slots", defaultSynced: false),
        ])
        #expect(SyncScopeRules.groupState(btDeviceOn) == .mixed)

        // 全是设备相关项（代理）：按全部项判定，恢复同步发送全部本机专属项。
        let proxy = SyncScopeGroupDto(id: "proxy", items: [
            Self.item("proxy.mode", synced: false, defaultSynced: false),
            Self.item("proxy.host", synced: false, defaultSynced: false),
        ])
        #expect(SyncScopeRules.groupState(proxy) == .local)
        #expect(SyncScopeRules.groupToggle(proxy)?.keys == ["proxy.mode", "proxy.host"])
        let proxyOne = SyncScopeGroupDto(id: "proxy", items: [
            Self.item("proxy.mode", defaultSynced: false), Self.item("proxy.host", synced: false, defaultSynced: false),
        ])
        #expect(SyncScopeRules.groupState(proxyOne) == .mixed)
        let proxyAll = SyncScopeGroupDto(id: "proxy", items: [
            Self.item("proxy.mode", defaultSynced: false), Self.item("proxy.host", defaultSynced: false),
        ])
        #expect(SyncScopeRules.groupState(proxyAll) == .sync)
        #expect(SyncScopeRules.groupToggle(proxyAll) == SyncScopeToggle(keys: ["proxy.mode", "proxy.host"], synced: false))
    }

    @Test func unsupportedItemsHaveNoToggleAndDoNotCountTowardTheGroup() throws {
        let group = SyncScopeGroupDto(id: "plugins", items: [
            Self.item("plugins.installed", state: .unsupported, kind: .collection),
            Self.item("plugins.settings", synced: false, kind: .collection),
        ])
        #expect(SyncScopeRules.groupState(group) == .local)
        #expect(SyncScopeRules.groupToggle(group)?.keys == ["plugins.settings"])
        #expect(SyncScopeRules.itemToggle(group.items[0]) == nil)
        #expect(SyncScopeRules.itemToggle(group.items[1]) == SyncScopeToggle(keys: ["plugins.settings"], synced: true))

        let none = SyncScopeGroupDto(id: "plugins", items: [Self.item("plugins.installed", state: .unsupported, kind: .collection)])
        #expect(SyncScopeRules.groupState(none) == nil && SyncScopeRules.groupToggle(none) == nil)
        for state in [SyncScopeItemState.unsyncable, .unknown("x")] {
            #expect(!SyncScopeRules.isToggleable(Self.item("k", state: state)))
        }
        for state in [SyncScopeItemState.synced, .dirty, .local, .pending, .tooLarge] {
            #expect(SyncScopeRules.isToggleable(Self.item("k", state: state)))
        }
    }

    @Test func collectionWithLocalMembersIsPartialAndRestoresThem() throws {
        let members = [
            Self.item("rss.sources.a", kind: .member),
            Self.item("rss.sources.b", synced: false, kind: .member),
            Self.item("rss.sources.c", state: .unsyncable, kind: .member),
        ]
        let collection = Self.item("rss.sources", kind: .collection, children: members)
        #expect(SyncScopeRules.isPartial(collection))
        let group = SyncScopeGroupDto(id: "rss", items: [collection])
        #expect(SyncScopeRules.groupState(group) == .mixed)
        #expect(SyncScopeRules.groupToggle(group) == SyncScopeToggle(keys: ["rss.sources.b"], synced: true))

        // 范围关闭 + 成员本机专属：恢复范围，成员保持各自选择。
        let off = Self.item("rss.sources", synced: false, kind: .collection, children: members)
        #expect(!SyncScopeRules.isPartial(off))
        #expect(SyncScopeRules.groupToggle(SyncScopeGroupDto(id: "rss", items: [off]))?.keys == ["rss.sources"])

        // 没有本机专属成员 → 不是部分同步，整组为同步。
        let clean = Self.item("rss.sources", kind: .collection, children: [Self.item("rss.sources.a", kind: .member)])
        #expect(!SyncScopeRules.isPartial(clean))
        #expect(SyncScopeRules.groupState(SyncScopeGroupDto(id: "rss", items: [clean])) == .sync)
    }

    @Test func toggleNeedsPreferOnlyWhenRejoining() {
        #expect(SyncScopeToggle(keys: ["a"], synced: true).needsPrefer)
        #expect(!SyncScopeToggle(keys: ["a"], synced: false).needsPrefer)
        #expect(!SyncScopeToggle(keys: [], synced: true).needsPrefer)
    }

    // MARK: 文案与徽标

    @Test func textResolvesCollectionsMembersAndSettings() {
        #expect(SyncScopeRules.text(key: "rss.sources", label: "rss.sources") == .key("syncScopeRss"))
        #expect(SyncScopeRules.text(key: "webhooks.endpoints", label: "x") == .key("syncScopeWebhooks"))
        #expect(SyncScopeRules.text(key: "plugins.installed", label: "plugins.installed") == .key("syncPluginSyncInstall"))
        #expect(SyncScopeRules.text(key: "plugins.settings", label: "plugins.settings") == .key("syncPluginSyncSettings"))
        #expect(SyncScopeRules.text(key: "rss.sources.abc", label: "Movies") == .literal("Movies"))
        #expect(SyncScopeRules.text(key: "download.max_concurrent_tasks", label: "download.max_concurrent_tasks")
            == .literal("Max concurrent tasks"))
        #expect(SyncScopeRules.text(key: "custom_categories", label: "") == .literal("Custom categories"))
        #expect(SyncScopeRules.humanize("appearance.custom_themes") == "Custom themes")
        #expect(SyncScopeRules.humanize("bt.guard.rule_excessive") == "Guard rule excessive")
    }

    @Test func groupTitlesCoverEveryProtocolGroupAndHumanizeFutureOnes() {
        let ids = ["appearance", "general", "ui", "download", "notify", "proxy", "bt", "btGuard", "ed2k", "categories", "rss", "webhooks", "plugins"]
        let titles = ids.map(SyncScopeRules.groupTitle)
        #expect(Set(titles).count == ids.count)
        for title in titles {
            guard case let .key(key) = title else {
                Issue.record("known group must use an i18n key")
                continue
            }
            #expect(key.hasPrefix("syncScope") && key != "syncScopeOther")
        }
        // 主机新增的分组：id 推导的可读名，不是原始 id，也不是笼统的「其他」。
        #expect(SyncScopeRules.groupTitle("from-the-future") == .literal("From the future"))
        #expect(SyncScopeRules.groupTitle("cloudBackup") == .literal("Cloud backup"))
        #expect(SyncScopeRules.groupTitle("quick_actions") == .literal("Quick actions"))
        #expect(SyncScopeRules.groupTitle("") == .key("syncScopeOther"))
        #expect(SyncScopeRules.groupTitle(" - ") == .key("syncScopeOther"))
    }

    @Test func badgesMapStateAndReason() {
        func badge(_ state: SyncScopeItemState, _ reason: String? = nil) -> SyncBadge? {
            var item = Self.item("k", state: state)
            item.reason = reason
            return SyncScopeRules.badge(item)
        }
        #expect(badge(.synced) == nil)
        #expect(badge(.dirty) == SyncBadge(labelKey: "syncStateDirty", tone: .accent))
        #expect(badge(.local) == SyncBadge(labelKey: "syncStateLocal", tone: .neutral))
        #expect(badge(.tooLarge) == SyncBadge(labelKey: "syncStateTooLarge", tone: .warning))
        #expect(badge(.pending, "credentials") == SyncBadge(labelKey: "syncPendingCredentials", tone: .warning))
        #expect(badge(.pending, "consent")?.labelKey == "syncPendingConsent")
        #expect(badge(.pending, "needsPlugin")?.labelKey == "syncPendingNeedsPlugin")
        #expect(badge(.pending)?.labelKey == "syncPendingTitle")
        #expect(badge(.unsyncable, "localPackage")?.labelKey == "syncReasonLocalPackage")
        #expect(badge(.unsyncable, "devMode")?.labelKey == "syncReasonDevMode")
        #expect(badge(.unsyncable)?.labelKey == "syncStateUnsyncable")
        #expect(badge(.unsupported, "needsAppUpdate")?.labelKey == "syncReasonNeedsAppUpdate")
        #expect(badge(.unsupported, "featureMissing")?.labelKey == "syncStateUnsupported")
        #expect(badge(.unsupported)?.labelKey == "syncStateUnsupported")
        #expect(badge(.unknown("x"))?.labelKey == "syncStateUnsupported")
    }

    // MARK: 集合策略

    @Test func policyFieldsAndUpdates() {
        #expect(SyncScopeRules.policyFields(forCollection: "rss.sources")
            == [.incomingAsk, .deletesKeep, .rssAutoDownload, .syncCredentials])
        #expect(SyncScopeRules.policyFields(forCollection: "plugins.installed") == [.incomingAsk, .deletesKeep])
        #expect(SyncScopeRules.policyFields(forCollection: "plugins.settings") == [.incomingAsk, .deletesKeep, .syncCredentials])
        #expect(SyncScopeRules.policyFields(forCollection: "webhooks.endpoints") == [.incomingAsk, .deletesKeep, .syncCredentials])

        let base = SyncCollectionPolicyDto.default
        #expect(SyncPolicyField.allCases.allSatisfy { $0 == .rssAutoDownload ? base.value($0) : !base.value($0) })
        let ask = base.setting(.incomingAsk, to: true)
        #expect(ask == SyncCollectionPolicyDto(incoming: .ask, deletes: .follow, rssAutoDownload: true) && ask.value(.incomingAsk))
        let keep = ask.setting(.deletesKeep, to: true).setting(.rssAutoDownload, to: false)
        #expect(keep == SyncCollectionPolicyDto(incoming: .ask, deletes: .keep, rssAutoDownload: false))
        #expect(keep.setting(.incomingAsk, to: false).incoming == .auto)
        #expect(keep.setting(.deletesKeep, to: false).deletes == .follow)
        let creds = keep.setting(.syncCredentials, to: true)
        #expect(creds.syncCredentials && creds.value(.syncCredentials) && creds.incoming == .ask && creds.deletes == .keep)
        #expect(!creds.setting(.syncCredentials, to: false).syncCredentials)
        #expect(SyncPolicyField.allCases.filter(\.needsEnableConfirmation) == [.syncCredentials])
        #expect(SyncPolicyField.syncCredentials.descriptionKey == "syncPolicyCredentialsDesc")
        #expect(SyncPolicyField.allCases.map(\.labelKey)
            == ["syncPolicyIncomingAsk", "syncPolicyDeletesKeep", "syncPolicyRssAutoDownload", "syncPolicyCredentials"])
        #expect(SyncScopeRules.policy(of: Self.item("rss.sources", kind: .collection)) == .default)
    }

    // MARK: 待处理动作与补填表单

    private static func pending(_ kind: SyncPendingKind, fields: [String] = []) -> SyncPendingDto {
        SyncPendingDto(id: "p", kind: kind, key: "rss.sources.a", label: "Movies", missingFields: fields)
    }

    @Test func pendingActionsPerKind() {
        #expect(SyncScopeRules.actions(for: Self.pending(.credentials)) == [.fill, .dismiss])
        #expect(SyncScopeRules.actions(for: Self.pending(.incoming)) == [.accept, .dismiss])
        #expect(SyncScopeRules.actions(for: Self.pending(.bulkDelete)) == [.bulk(.follow), .bulk(.keep), .bulk(.restore)])
        // 授权从不跨设备继承：没有「接受」，只能忽略。
        #expect(SyncScopeRules.actions(for: Self.pending(.consent)) == [.dismiss])
        #expect(SyncScopeRules.actions(for: Self.pending(.needsPlugin)) == [.dismiss])
        #expect(SyncScopeRules.actions(for: Self.pending(.unknown("x"))) == [.dismiss])
        #expect(SyncScopeRules.actionKey(.fill) == "syncPendingFill")
        #expect(SyncScopeRules.actionKey(.accept) == "syncPendingAccept")
        #expect(SyncScopeRules.actionKey(.dismiss) == "syncPendingDismiss")
        #expect(SyncScopeRules.actionKey(.bulk(.follow)) == "syncBulkDeleteFollow")
        #expect(SyncScopeRules.actionKey(.bulk(.keep)) == "syncBulkDeleteKeep")
        #expect(SyncScopeRules.actionKey(.bulk(.restore)) == "syncBulkDeleteRestore")
        #expect(SyncScopeRules.titleKey(.credentials) == "syncPendingCredentials")
        #expect(SyncScopeRules.titleKey(.bulkDelete) == "syncPendingBulkDelete")
        #expect(SyncScopeRules.titleKey(.unknown("x")) == "syncPendingTitle")
    }

    @Test func urlHasNoCredentialsIsOfferedOnlyInTheRssFillFormAndCarriesValues() throws {
        // 订阅凭据补填且缺地址：表单上有「地址不含凭据」；agent 要求该提交带 `values.url`。
        #expect(SyncScopeRules.offersUrlHasNoCredentials(Self.pending(.credentials, fields: ["url", "cookies"])))
        #expect(SyncScopeRules.offersUrlHasNoCredentials(Self.pending(.credentials, fields: ["cookies", "URL"])))
        #expect(!SyncScopeRules.offersUrlHasNoCredentials(Self.pending(.credentials, fields: ["cookies"])))
        #expect(!SyncScopeRules.offersUrlHasNoCredentials(Self.pending(.credentials)))
        #expect(!SyncScopeRules.offersUrlHasNoCredentials(Self.pending(.incoming, fields: ["url"])))
        #expect(!SyncScopeRules.offersUrlHasNoCredentials(
            SyncPendingDto(id: "p", kind: .credentials, key: "webhooks.endpoints.a", label: "W", missingFields: ["url"])
        ))

        let pending = Self.pending(.credentials, fields: ["url", "cookies"])
        let values = try SyncScopeRules.pendingValues(pending, inputs: ["url": " https://a.b/feed "]).get()
        #expect(try Self.encode(SyncAcceptPendingParams.urlHasNoCredentials(id: "p1", values: values))
            == #"{"action":"urlHasNoCredentials","id":"p1","values":{"url":"https:\/\/a.b\/feed"}}"#
                .replacingOccurrences(of: #"\/"#, with: "/"))
        // 地址仍必填：空地址在发送前就被表单拦下。
        #expect(SyncScopeRules.pendingValues(pending, inputs: ["cookies": "a=b"]) == .failure(.required(field: "url")))
    }

    @Test func pendingFormFieldsAcceptSnakeAndCamelNames() {
        let fields = SyncScopeRules.pendingFields(
            Self.pending(.credentials, fields: ["url", "cookies", "proxy_url", "providerConfig", "signSecret"])
        )
        #expect(fields.map(\.kind) == [.url, .cookies, .proxyUrl, .providerConfig, .other])
        #expect(fields.map(\.label) == [
            .key("rssUrlLabel"), .key("rssCookiesLabel"), .key("rssProxyLabel"), .key("rssProviderConfigLabel"), .literal("Sign secret"),
        ])
        #expect(fields.map(\.isMultiline) == [false, true, false, true, false])
        #expect(fields.map(\.name) == ["url", "cookies", "proxy_url", "providerConfig", "signSecret"])
    }

    @Test func pendingFormValidatesAndKeepsWireNames() throws {
        let pending = Self.pending(.credentials, fields: ["url", "cookies", "proxy_url", "providerConfig"])
        // 地址必填。
        #expect(SyncScopeRules.pendingValues(pending, inputs: ["cookies": "a=b"]) == .failure(.required(field: "url")))
        #expect(SyncScopeRules.pendingValues(pending, inputs: ["url": "   "]) == .failure(.required(field: "url")))
        #expect(SyncScopeRules.pendingValues(pending, inputs: ["url": "ftp://x/feed"]) == .failure(.invalidUrl(field: "url")))
        #expect(SyncScopeRules.pendingValues(pending, inputs: ["url": "https://a.b/feed", "providerConfig": "{oops"])
            == .failure(.invalidProviderConfig(field: "providerConfig")))
        // 通过：空白字段省略，其余去首尾空白，键为原名。
        let ok = try SyncScopeRules.pendingValues(
            pending,
            inputs: ["url": " https://a.b/feed?token=1 ", "cookies": "a=b; c=d", "proxy_url": "", "providerConfig": #"{"k":"v"}"#]
        ).get()
        #expect(ok == [
            "url": .string("https://a.b/feed?token=1"), "cookies": .string("a=b; c=d"), "providerConfig": .string(#"{"k":"v"}"#),
        ])
        // 没有地址字段的表单：至少一个非空字段。
        let cookiesOnly = Self.pending(.credentials, fields: ["cookies"])
        #expect(SyncScopeRules.pendingValues(cookiesOnly, inputs: [:]) == .failure(.required(field: "cookies")))
        #expect(try SyncScopeRules.pendingValues(cookiesOnly, inputs: ["cookies": "a=b"]).get() == ["cookies": .string("a=b")])
        #expect(SyncPendingFormError.required(field: "url").messageKey == "rssFeedRequired")
        #expect(SyncPendingFormError.invalidUrl(field: "url").messageKey == "webhookUrlInvalid")
        #expect(SyncPendingFormError.invalidProviderConfig(field: "p").messageKey == "rssProviderConfigInvalid")
        #expect(SyncPendingFormError.invalidUrl(field: "url").field == "url")
    }

    // MARK: 覆盖 / 恢复 / 变更记录

    @Test func bulkPlanGroupsByActionAndFlagsDeletes() {
        let plan = SyncBulkPlanDto(changes: [
            SyncBulkChangeDto(key: "a", action: .delete), SyncBulkChangeDto(key: "b", action: .upload),
            SyncBulkChangeDto(key: "c", action: .apply), SyncBulkChangeDto(key: "d", action: .upload),
            SyncBulkChangeDto(key: "e", action: .unknown("teleport")),
        ])
        let groups = SyncScopeRules.groupedChanges(plan)
        #expect(groups.map(\.action) == [.upload, .apply, .delete])
        #expect(groups[0].changes.map(\.key) == ["b", "d"])
        #expect(groups[1].changes.map(\.key) == ["c"])
        // 未知动作按删除同等谨慎展示，不会被丢掉。
        #expect(groups[2].changes.map(\.key) == ["a", "e"])
        #expect(SyncScopeRules.hasDeletes(plan))
        #expect(!SyncScopeRules.hasDeletes(SyncBulkPlanDto(changes: [SyncBulkChangeDto(key: "b", action: .upload)])))
        #expect(!SyncScopeRules.hasDeletes(SyncBulkPlanDto()))
        #expect(SyncScopeRules.groupedChanges(SyncBulkPlanDto()).isEmpty)
        #expect(SyncScopeRules.actionKey(SyncBulkAction.upload) == "syncBulkActionUpload")
        #expect(SyncScopeRules.actionKey(SyncBulkAction.apply) == "syncBulkActionApply")
        #expect(SyncScopeRules.actionKey(SyncBulkAction.delete) == "syncBulkActionDelete")
    }

    @Test func historyIsNewestFirstAndChangeKeysMap() {
        let entries = [
            SyncHistoryEntryDto(id: "old", key: "a", atUnixMs: 10),
            SyncHistoryEntryDto(id: "new", key: "b", atUnixMs: 30),
            SyncHistoryEntryDto(id: "tie1", key: "c", atUnixMs: 20),
            SyncHistoryEntryDto(id: "tie2", key: "d", atUnixMs: 20),
        ]
        #expect(SyncScopeRules.sortedHistory(entries).map(\.id) == ["new", "tie1", "tie2", "old"])
        #expect(SyncScopeRules.changeKey(.changed) == "syncHistoryChanged")
        #expect(SyncScopeRules.changeKey(.added) == "syncHistoryAdded")
        #expect(SyncScopeRules.changeKey(.removed) == "syncHistoryRemoved")
        #expect(SyncScopeRules.changeKey(.unknown("x")) == "syncHistoryChanged")
    }
}
