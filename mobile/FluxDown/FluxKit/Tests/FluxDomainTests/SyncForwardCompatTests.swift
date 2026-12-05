import FluxDomain
import Foundation
import Testing

/// 前向兼容：已发布的 iOS 构建遇到未来主机新增的同步键 / 分组 / 集合范围 / 项种类 / 状态 / 待处理种类 / 代次时，
/// 解码不失败、不误报、不丢项；写入只用本构建认识的键并按主机目录代次选通道。
struct SyncForwardCompatTests {
    private static func decode<T: Decodable>(_ json: String, as type: T.Type = T.self) throws -> T {
        try ProtocolJSON.decode(T.self, from: Data(json.utf8), what: "test")
    }

    // MARK: 范围树

    private static let futureTreeJSON = """
    {"groups":[
      {"id":"download","items":[
        {"key":"download.max_concurrent_tasks","label":"download.max_concurrent_tasks","synced":true,"state":"synced"},
        {"key":"download.future_knob","label":"download.future_knob","synced":true,"state":"quantum"},
        {"label":"no key, dropped"},
        42
      ]},
      {"id":"cloud-backup","items":[
        {"key":"cloud_backup.schedule","label":"cloud_backup.schedule","kind":"setting","synced":true,"state":"synced"},
        {"key":"cloud_backup.targets","kind":"collection","synced":true,"state":"synced",
         "policy":{"incoming":"maybe","deletes":"archive","rssAutoDownload":true},
         "children":[
           {"key":"cloud_backup.targets.0123456789abcdef01234567","kind":"member","label":"Home NAS","synced":true,"state":"synced"},
           {"key":"cloud_backup.targets.fedcba9876543210fedcba98","kind":"hologram","label":"Cold","synced":false,"state":"parked"},
           {"kind":"member"}
         ]}
      ]},
      {"id":"rss","items":[
        {"key":"rss.sources","kind":"collection","synced":true,"state":"synced","children":[]}
      ]}
    ]}
    """

    @Test func wholeTreeDecodesWhenOneElementIsMalformedOrUnknown() throws {
        let tree = try Self.decode(Self.futureTreeJSON, as: SyncScopeDto.self)
        #expect(tree.groups.map(\.id) == ["download", "cloud-backup", "rss"])
        // 缺 `key` 的项与非对象元素只丢弃它们自己。
        #expect(tree.groups[0].items.map(\.key) == ["download.max_concurrent_tasks", "download.future_knob"])
        let targets = tree.groups[1].items[1]
        #expect(targets.children.map(\.key) == [
            "cloud_backup.targets.0123456789abcdef01234567", "cloud_backup.targets.fedcba9876543210fedcba98",
        ])
        #expect(targets.policy == SyncCollectionPolicyDto(incoming: .unknown("maybe"), deletes: .unknown("archive")))
        // 旧主机不下发 `syncCredentials`：缺省为 false。
        #expect(targets.policy?.syncCredentials == false)
    }

    @Test func unknownStateIsNeutralNotToggleableAndNeverShownAsSynced() throws {
        let tree = try Self.decode(Self.futureTreeJSON, as: SyncScopeDto.self)
        let knob = tree.groups[0].items[1]
        #expect(knob.state == .unknown("quantum"))
        #expect(knob.state != .synced)
        #expect(!SyncScopeRules.isToggleable(knob))
        #expect(SyncScopeRules.itemToggle(knob) == nil)
        #expect(SyncScopeRules.badge(knob) == SyncBadge(labelKey: "syncStateUnsupported", tone: .neutral))

        // 未知状态的项不参与分组聚合：整组只有它时没有分组开关；有别的项时按别的项判定，且不提示待处理 / 待上传。
        let alone = SyncScopeGroupDto(id: "download", items: [knob])
        #expect(SyncScopeRules.groupState(alone) == nil && SyncScopeRules.groupToggle(alone) == nil)
        #expect(SyncScopeRules.groupBadge(alone) == nil)
        let mixedIn = tree.groups[0]
        #expect(SyncScopeRules.groupState(mixedIn) == .sync)
        #expect(SyncScopeRules.groupToggle(mixedIn)?.keys == ["download.max_concurrent_tasks"])

        // 未知成员状态：集合不因它变「部分」，成员没有开关。
        let targets = tree.groups[1].items[1]
        let parked = targets.children[1]
        #expect(parked.state == .unknown("parked") && !SyncScopeRules.isToggleable(parked))
        #expect(!SyncScopeRules.isPartial(targets))
    }

    @Test func unknownGroupsAreKeptWithHumanizedTitlesAndUnknownKindsStayGeneric() throws {
        let tree = try Self.decode(Self.futureTreeJSON, as: SyncScopeDto.self)
        for hidden in [SyncScopeRules.hiddenGroupIDs(full: false, webhooks: false), SyncScopeRules.hiddenGroupIDs(full: true, webhooks: true)] {
            #expect(SyncScopeRules.visibleGroups(tree, hidden: hidden).map(\.id).contains("cloud-backup"))
        }
        #expect(SyncScopeRules.groupTitle("cloud-backup") == .literal("Cloud backup"))
        // 未知设置键 / 集合范围键：由键推导可读名；成员显示名原样。
        let backup = tree.groups[1].items
        #expect(SyncScopeRules.text(backup[0]) == .literal("Schedule"))
        #expect(SyncScopeRules.text(backup[1]) == .literal("Targets"))
        #expect(SyncScopeRules.text(backup[1].children[0]) == .literal("Home NAS"))
        // 未知 kind 的项仍是可切换项（键由主机下发，主机认识）。
        let odd = SyncScopeItemDto(key: "x.y", kind: .unknown("hologram"))
        #expect(SyncScopeRules.itemToggle(odd)?.keys == ["x.y"])
        // 未知集合范围的策略开关：入站 / 删除两项，不含 RSS 专属的自动下载。
        #expect(SyncScopeRules.policyFields(forCollection: "cloud_backup.targets") == [.incomingAsk, .deletesKeep])
        // 未知策略取值不被误读为「询问 / 保留」，改另一项时原值原样带回。
        let policy = SyncCollectionPolicyDto(incoming: .unknown("maybe"), deletes: .unknown("archive"))
        #expect(!policy.value(.incomingAsk) && !policy.value(.deletesKeep))
        let next = policy.setting(.deletesKeep, to: true)
        #expect(next.incoming == .unknown("maybe") && next.deletes == .keep)
    }

    @Test func unknownCollectionScopesDoNotBreakMemberMarks() throws {
        let tree = try Self.decode(Self.futureTreeJSON, as: SyncScopeDto.self)
        let index = SyncScopeIndex(tree)
        #expect(index.loaded)
        // 已知集合的成员查询不受未知集合影响；成员键只认已知范围。
        #expect(index.member(scope: SyncCollections.rssSources, id: "s1") == nil)
        #expect(SyncCollections.scope(ofMemberKey: "cloud_backup.targets.0123456789abcdef01234567") == nil)
        #expect(SyncCollections.scope(ofMemberKey: SyncCollections.memberKey(scope: SyncCollections.rssSources, id: "s1"))
            == SyncCollections.rssSources)
        // 未知设置键在树里有项，行标记按树判定；树里没有的键不显示标记。
        let known = SyncScopeRules.rowMark(syncKeys: ["download.max_concurrent_tasks"], localOnlyKeys: [], index: index)
        #expect(known?.state == .synced)
        #expect(SyncScopeRules.rowMark(syncKeys: ["download.default_segments"], localOnlyKeys: [], index: index) == nil)
        // 未知状态的键没有可切换标记。
        #expect(SyncScopeRules.rowMark(syncKeys: ["download.future_knob"], localOnlyKeys: [], index: index) == nil)
        // 未知集合的待处理凭据草稿不归入任何已知集合，但仍在待处理列表里。
        let draft = SyncPendingDto(id: "p", kind: .credentials, key: "cloud_backup.targets.0123456789abcdef01234567", label: "NAS")
        for scope in SyncCollections.scopes {
            #expect(SyncScopeRules.credentialDrafts([draft], scope: scope).isEmpty)
        }
        #expect(SyncScopeRules.visiblePending([draft], hidden: SyncScopeRules.hiddenGroupIDs(full: false, webhooks: false)) == [draft])
    }

    // MARK: 待处理

    @Test func unknownPendingKindsAreListedWithDismissOnly() throws {
        let list = try Self.decode(
            """
            [{"id":"a","kind":"telepathy","key":"cloud_backup.targets","label":"Backups"},
             {"id":"b","kind":"credentials","key":"rss.sources.aaaa","label":"Movies","missingFields":["url","apiToken"]},
             {"id":"c","key":"x","label":"no kind"},
             {"kind":"incoming"},
             "garbage"]
            """,
            as: LossyArray<SyncPendingDto>.self
        ).elements
        // 缺 `id` / 非对象的元素丢弃，缺 `kind` 的按未知种类保留。
        #expect(list.map(\.id) == ["a", "b", "c"])
        #expect(list[0].kind == .unknown("telepathy"))
        #expect(list[2].kind == .unknown(""))
        for item in [list[0], list[2]] {
            #expect(SyncScopeRules.actions(for: item) == [.dismiss])
            #expect(SyncScopeRules.titleKey(item.kind) == "syncPendingTitle")
        }
        // 未知种类不被隐藏分组规则吞掉；未知字段名在补填表单里按可读名展示并原名提交。
        let hidden = SyncScopeRules.hiddenGroupIDs(full: false, webhooks: false)
        #expect(SyncScopeRules.visiblePending(list, hidden: hidden).map(\.id) == ["a", "b", "c"])
        let fields = SyncScopeRules.pendingFields(list[1])
        #expect(fields.map(\.name) == ["url", "apiToken"])
        #expect(fields[1].kind == .other && fields[1].label == .literal("Api token"))
    }

    @Test func bulkAndHistoryListsKeepGoodElementsAndTreatUnknownActionsCautiously() throws {
        let plan = try Self.decode(
            #"{"changes":[{"key":"a","action":"upload"},{"key":"b","action":"teleport"},{"key":"c"},{"action":"apply"}],"applied":false}"#,
            as: SyncBulkPlanDto.self
        )
        #expect(plan.changes.map(\.key) == ["a", "b", "c"])
        #expect(plan.changes[2].action == .unknown(""))
        #expect(SyncScopeRules.hasDeletes(plan))
        let history = try Self.decode(
            #"[{"id":"1","key":"k","change":"mutated","atUnixMs":5},{"key":"no id"}]"#,
            as: LossyArray<SyncHistoryEntryDto>.self
        ).elements
        #expect(history.map(\.id) == ["1"] && history[0].change == .unknown("mutated"))
        #expect(SyncScopeRules.changeKey(history[0].change) == "syncHistoryChanged")
    }

    // MARK: 状态与版本提示

    @Test func versionNoticeFieldsDecodeTolerantly() throws {
        let ok = try Self.decode(
            #"{"enabled":true,"outdatedDevices":[{"name":"A","appVersion":"1.0.0"},{"name":"B"}],"newerAppVersion":"2.0.0"}"#,
            as: SyncStatusDto.self
        )
        #expect(ok.outdatedDevices == [SyncOutdatedDevice(name: "A", appVersion: "1.0.0"), SyncOutdatedDevice(name: "B")])
        #expect(ok.newerAppVersion == "2.0.0")
        // 缺省 / null：空列表与 nil。
        for json in [#"{"enabled":true}"#, #"{"enabled":true,"outdatedDevices":null,"newerAppVersion":null}"#] {
            let status = try Self.decode(json, as: SyncStatusDto.self)
            #expect(status.outdatedDevices.isEmpty && status.newerAppVersion == nil, "\(json)")
        }
        // 类型错误：按缺省处理，不影响其余字段。
        let bad = try Self.decode(
            #"{"enabled":true,"revision":4,"outdatedDevices":"x","newerAppVersion":7}"#,
            as: SyncStatusDto.self
        )
        #expect(bad.revision == 4 && bad.outdatedDevices.isEmpty && bad.newerAppVersion == nil)
        // 坏元素逐个丢弃；appVersion 类型错误按未上报处理。
        let mixed = try Self.decode(
            #"{"enabled":true,"outdatedDevices":[{"name":"A","appVersion":"1.0.0"},{"appVersion":"0.1"},3,{"name":"C","appVersion":5}]}"#,
            as: SyncStatusDto.self
        )
        #expect(mixed.outdatedDevices == [SyncOutdatedDevice(name: "A", appVersion: "1.0.0"), SyncOutdatedDevice(name: "C")])
        // 同一份状态里未知字段与未知原因不影响其余字段。
        let status = try Self.decode(
            #"{"enabled":true,"revision":9,"lastErrorReason":"quotaExceededSoon","halted":true,"somethingNew":{"a":1},"pendingCount":2}"#,
            as: SyncStatusDto.self
        )
        #expect(status.revision == 9 && status.pendingCount == 2 && SyncRules.phase(status) == .halted)
        #expect(SyncRules.reasonKey(status) == "cloudSyncErrorGeneric")
    }

    // MARK: 补填错误文案

    @Test func syncFillReasonsMapToLocalizedKeys() {
        let expected = [
            "syncInvalidHeaders": "errReasonSyncInvalidHeaders",
            "syncCredentialRequired": "errReasonSyncCredentialRequired",
            "syncFeatureMissing": "errReasonSyncFeatureMissing",
        ]
        for (reason, key) in expected {
            #expect(AccountRules.errorKey(forReason: reason) == key)
            for context in [AccountErrorContext.sync, .general] {
                #expect(AccountRules.errorKey(HostError(.invalidArgument, reason: reason, message: "x"), context: context) == key)
            }
        }
        // 未来的 reason 不映射：回退按 code 的通用文案，不显示原始 reason。
        let future = HostError(.invalidArgument, reason: "syncSomethingNew")
        #expect(AccountRules.errorKey(forReason: "syncSomethingNew") == nil)
        #expect(AccountRules.errorKey(future, context: .sync) == "localServiceInvalidArgument")
    }

    // MARK: 写入路由

    @Test func writesOnlyUseKeysThisBuildKnowsAndPickTheChannelByCatalogGeneration() throws {
        // 未知键（未来主机新增、本构建没有）永不发送：整批拒绝，不落任何通道。
        if case .success = SettingsWritePlan.make(["future_daemon_knob": "1"]) {
            Issue.record("unknown key must be rejected")
        }
        // 第 1 代 daemon 键：任何主机都走偏好通道；第 2 代 daemon 键：新主机走偏好通道，旧主机走 daemon 通道。
        for legacy in [false, true] {
            let plan = try SettingsWritePlan.make(["max_concurrent_tasks": "4"], legacySyncCatalog: legacy).get()
            #expect(plan.syncedPreferences == ["download.max_concurrent_tasks": .int(4)] && plan.daemon.isEmpty)
        }
        let modern = try SettingsWritePlan.make(["upload_limit_bytes": "0"], legacySyncCatalog: false).get()
        #expect(modern.syncedPreferences == ["download.upload_limit_bytes": .int(0)] && modern.daemon.isEmpty)
        let legacy = try SettingsWritePlan.make(["upload_limit_bytes": "0"], legacySyncCatalog: true).get()
        #expect(legacy.daemon == ["upload_limit_bytes": "0"] && legacy.syncedPreferences.isEmpty)
        // 第 2 代偏好键没有 daemon 通道可退：旧主机上设置行不显示云标记（行标记按第 2 代键过滤），写入仍是本机偏好。
        #expect(SettingsCatalog.generation2SyncKeys.contains("desktop.sound.task_started"))
        #expect(SyncScopeRules.rowMark(syncKeys: ["desktop.sound.task_started"], localOnlyKeys: [], index: .empty) == nil)
    }

    @Test func legacyGroupsNeverSendGenerationTwoKeys() {
        for group in SyncRules.legacyGroups {
            #expect(group.keys.allSatisfy { !SettingsCatalog.generation2SyncKeys.contains($0) }, "\(group.id)")
            #expect(group.toggleParams(from: .sync).keys == group.keys)
            #expect(group.toggleParams(from: .local).keys.allSatisfy { !SettingsCatalog.generation2SyncKeys.contains($0) })
        }
        // 旧主机状态里出现本构建不认识的键，不影响分组判定。
        let group = SyncRules.legacyGroups[0]
        #expect(group.state(localOnlyKeys: ["future.key", "another.future"]) == .sync)
    }
}
