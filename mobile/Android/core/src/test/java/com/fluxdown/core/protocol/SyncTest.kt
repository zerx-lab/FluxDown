package com.fluxdown.core.protocol

import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 云同步状态 DTO、阶段优先级、范围分组（同 iOS `LinkProtocolTests` 的同步部分）。 */
class SyncTest {
    @Test
    fun syncStatusDecodesWithDefaults() {
        val full = SyncStatusDto.fromJson(
            Json.parse(
                """{"enabled":true,"revision":42,"dirtyKeys":["ui.show_sidebar_rss"],"lastError":null,"connected":true,"halted":false,"lastSyncedAtUnixMs":1760000000000,"localOnlyKeys":["appearance.theme_mode"]}""",
            ),
        )
        assertTrue(full.enabled)
        assertEquals(42L, full.revision)
        assertEquals(listOf("ui.show_sidebar_rss"), full.dirtyKeys)
        assertEquals(1_760_000_000_000L, full.lastSyncedAtUnixMs)
        assertEquals(listOf("appearance.theme_mode"), full.localOnlyKeys)
        // 旧 agent 不下发的字段取默认。
        assertEquals(SyncStatusDto(), SyncStatusDto.fromJson(Json.parse("""{"enabled":false,"revision":0,"dirtyKeys":[]}""")))
        // 分区缺失 / null 读作未启用。
        assertEquals(SyncStatusDto(), SyncStatusDto.fromJson(null))
        assertEquals(SyncStatusDto(), SyncStatusDto.fromJson(Json.parse("null")))
    }

    @Test
    fun outdatedDevicesAndNewerVersionDecodeWithDefaults() {
        val status = SyncStatusDto.fromJson(
            Json.parse(
                """{"enabled":true,"revision":1,"dirtyKeys":[],"newerAppVersion":"0.9.0","outdatedDevices":[{"name":"Pixel","appVersion":"0.7.1"},{"name":"Old PC"}]}""",
            ),
        )
        assertEquals("0.9.0", status.newerAppVersion)
        assertEquals(listOf(SyncOutdatedDevice("Pixel", "0.7.1"), SyncOutdatedDevice("Old PC", null)), status.outdatedDevices)
        // 缺失 → 空 / null。
        val absent = SyncStatusDto.fromJson(Json.parse("""{"enabled":true,"revision":1,"dirtyKeys":[]}"""))
        assertTrue(absent.outdatedDevices.isEmpty())
        assertNull(absent.newerAppVersion)
        // 类型错误 → 默认，不抛。
        val malformed = SyncStatusDto.fromJson(
            Json.parse("""{"enabled":true,"outdatedDevices":[{"name":5},"x",{"appVersion":"1"},{"name":"ok","appVersion":3}],"newerAppVersion":7}"""),
        )
        assertEquals(listOf(SyncOutdatedDevice("ok", null)), malformed.outdatedDevices)
        assertNull(malformed.newerAppVersion)
        assertTrue(SyncStatusDto.fromJson(Json.parse("""{"enabled":true,"outdatedDevices":"nope"}""")).outdatedDevices.isEmpty())
    }

    @Test
    fun syncPhasePriority() {
        fun phase(s: SyncStatusDto) = SyncRules.phase(s)
        assertEquals(SyncPhase.Off, phase(SyncStatusDto(enabled = false, lastError = "x", halted = true)))
        assertEquals(SyncPhase.Halted, phase(SyncStatusDto(enabled = true, lastError = "x", halted = true)))
        assertEquals(SyncPhase.Error, phase(SyncStatusDto(enabled = true, lastError = "x", connected = true)))
        assertEquals(SyncPhase.Error, phase(SyncStatusDto(enabled = true, lastErrorReason = "cloudUnreachable", connected = true)))
        assertEquals(SyncPhase.Connecting, phase(SyncStatusDto(enabled = true, connected = false)))
        assertEquals(SyncPhase.Syncing, phase(SyncStatusDto(enabled = true, dirtyKeys = listOf("a"), connected = true)))
        assertEquals(SyncPhase.Synced, phase(SyncStatusDto(enabled = true, connected = true)))
    }

    @Test
    fun syncReasonKeyLocalizesByReasonWithGenericFallback() {
        fun key(reason: String?, raw: String? = null) = SyncRules.reasonKey(SyncStatusDto(lastError = raw, lastErrorReason = reason))
        assertEquals("cloudSyncErrorOnlineLimit", key("onlineDeviceLimit"))
        assertEquals("cloudSyncErrorDeviceUntrusted", key("deviceUntrusted"))
        assertEquals("cloudSyncErrorNetwork", key("cloudUnreachable"))
        assertEquals("cloudSyncErrorGeneric", key("mystery"))
        assertEquals("cloudSyncErrorGeneric", key(null, raw = "raw diagnostic text"))
    }

    @Test
    fun scopeGroupStateAndToggleRule() {
        val appearance = SyncRules.groups.first { it.id == SyncGroupId.Appearance }
        assertEquals(SyncGroupState.Sync, appearance.state(emptyList()))
        assertEquals(SyncGroupState.Sync, appearance.state(listOf("download.keep_awake")))
        assertEquals(SyncGroupState.Mixed, appearance.state(listOf("appearance.theme_mode")))
        assertEquals(SyncGroupState.Local, appearance.state(appearance.keys))

        // 只有全部参与同步的分组切为本设备专属；本设备专属与混合都恢复同步。
        assertEquals(SyncLocalOnlyParams(appearance.keys, true), appearance.toggleParams(SyncGroupState.Sync))
        assertFalse(appearance.toggleParams(SyncGroupState.Local).localOnly)
        assertFalse(appearance.toggleParams(SyncGroupState.Mixed).localOnly)
    }

    @Test
    fun setLocalOnlyParamsMatchWireShape() {
        assertEquals(
            Json.parse("""{"keys":["a.b","c"],"localOnly":true}"""),
            SyncLocalOnlyParams(listOf("a.b", "c"), true).toJson(),
        )
    }

    @Test
    fun legacyGroupsPartitionTheGeneration1CatalogWithoutOverlap() {
        // 旧主机（没有 agent.sync.scope）的分组表：只含第 1 代键，旧 agent 的 setLocalOnly 遇到目录外的键会整批拒绝。
        val all = SyncRules.groups.flatMap { it.keys }
        assertEquals(83, all.size)
        assertEquals(all.size, all.toSet().size)
        assertEquals(SyncGroupId.values().toList(), SyncRules.groups.map { it.id })
        assertEquals(
            listOf("appearance", "general", "ui", "download", "bt", "ed2k", "categories"),
            SyncRules.groups.map { it.id.wire },
        )
        val group = { id: SyncGroupId -> SyncRules.groups.first { it.id == id }.keys }
        assertTrue("download.notify_on_complete" in group(SyncGroupId.Download))
        assertTrue(group(SyncGroupId.Bt).count { it.startsWith("bt.guard.") } == 20)
        assertTrue("custom_categories" in all)
        assertTrue("bt.seed_max_active" in all)
        assertTrue(all.none { SettingsCatalog.isGeneration2(it) })
        assertNull(SyncRules.groups.firstOrNull { it.keys.isEmpty() })
    }

    @Test
    fun legacyGroupsCoverExactlyTheGeneration1Catalog() {
        val catalog = (
            SettingsCatalog.daemonSyncNamesGen1.values.toSet() +
                SettingsCatalog.syncedPreferenceKeys.filterNot { SettingsCatalog.isGeneration2(it) } +
                SettingsCatalog.customThemesScopeKey
            )
        assertEquals(catalog, SyncRules.groups.flatMap { it.keys }.toSet())
    }

    @Test
    fun relativeSyncTime() {
        val now = 1_760_000_000_000L
        assertEquals(SyncRules.Ago.JustNow, SyncRules.ago(now - 30_000, now))
        assertEquals(SyncRules.Ago.Minutes(5), SyncRules.ago(now - 5 * 60_000, now))
        assertEquals(SyncRules.Ago.Hours(3), SyncRules.ago(now - 3 * 3_600_000, now))
        assertEquals(SyncRules.Ago.Days(2), SyncRules.ago(now - 2 * 86_400_000, now))
        // 时钟回拨（未来时间）按刚刚处理。
        assertEquals(SyncRules.Ago.JustNow, SyncRules.ago(now + 5_000, now))
    }

    // ───────────── v2：范围树 / 待处理 / 覆盖恢复 / 变更记录 ─────────────

    private val scopeJson = """
        {"groups":[
          {"id":"appearance","items":[
            {"key":"appearance.theme_mode","kind":"setting","label":"appearance.theme_mode","synced":true,"defaultSynced":true,"overridden":false,"state":"synced"},
            {"key":"appearance.dark_theme","kind":"setting","label":"appearance.dark_theme","synced":false,"defaultSynced":true,"overridden":true,"state":"local"}
          ]},
          {"id":"proxy","items":[
            {"key":"proxy.mode","kind":"setting","label":"proxy.mode","synced":false,"defaultSynced":false,"overridden":false,"state":"local"},
            {"key":"proxy.host","kind":"setting","label":"proxy.host","synced":false,"defaultSynced":false,"overridden":false,"state":"local"}
          ]},
          {"id":"rss","items":[
            {"key":"rss.sources","kind":"collection","label":"rss.sources","synced":true,"defaultSynced":true,"overridden":false,"state":"synced",
             "policy":{"incoming":"ask","deletes":"keep","rssAutoDownload":false,"syncCredentials":true},
             "children":[
               {"key":"rss.sources.aaaaaaaaaaaaaaaaaaaaaaaa","kind":"member","label":"Anime feed","synced":true,"defaultSynced":true,"overridden":false,"state":"dirty","lastDevice":"NAS","editedAtUnixMs":1760000000000},
               {"key":"rss.sources.bbbbbbbbbbbbbbbbbbbbbbbb","kind":"member","label":"Private tracker","synced":true,"defaultSynced":true,"overridden":false,"state":"pending","reason":"credentials","hasLocalFields":true}
             ]}
          ]},
          {"id":"plugins","items":[
            {"key":"plugins.installed","kind":"collection","label":"plugins.installed","synced":false,"defaultSynced":true,"overridden":false,"state":"unsupported","reason":"featureMissing"},
            {"key":"plugins.settings","kind":"collection","label":"plugins.settings","synced":false,"defaultSynced":true,"overridden":false,"state":"unsupported","reason":"featureMissing"}
          ]},
          {"id":"somethingNew","items":[{"key":"x.y","kind":"setting","label":"x.y","synced":true,"defaultSynced":true,"overridden":false,"state":"synced"}]},
          {"id":"empty","items":[]},
          {"items":[]}
        ]}
    """.trimIndent()

    private fun group(id: String): SyncScopeGroup = SyncScope.fromJson(Json.parse(scopeJson)).groups.first { it.id == id }

    @Test
    fun scopeDecodesTreeAndDropsEmptyOrMalformedGroups() {
        val scope = SyncScope.fromJson(Json.parse(scopeJson))
        assertEquals(listOf("appearance", "proxy", "rss", "plugins", "somethingNew"), scope.groups.map { it.id })
        val rss = group("rss").items.single()
        assertEquals(SyncScopeItemKind.Collection, rss.kind)
        assertEquals(SyncCollectionPolicy(SyncIncoming.Ask, SyncDeletes.Keep, false, true), rss.policy)
        val members = rss.children
        assertEquals(listOf("Anime feed", "Private tracker"), members.map { it.label })
        assertEquals(SyncScopeItemKind.Member, members[0].kind)
        assertEquals(SyncScopeItemState.Dirty, members[0].state)
        assertEquals("NAS", members[0].lastDevice)
        assertEquals(1_760_000_000_000L, members[0].editedAtUnixMs)
        assertEquals("credentials", members[1].reason)
        assertTrue(members[1].hasLocalFields)
        // 设置项没有策略；成员缺省字段取默认。
        assertNull(group("appearance").items[0].policy)
        assertEquals(SyncScope(emptyList()), SyncScope.fromJson(null))
        assertEquals(SyncScope(emptyList()), SyncScope.fromJson(Json.parse("""{"groups":"nope"}""")))
        // 缺 key 的项丢弃；未知状态 / 种类读作 unknown（不冒充 synced / setting）。
        val odd = SyncScopeItem.fromJson(Json.parse("""{"key":"k","kind":"future","state":"future"}"""))
        assertEquals(SyncScopeItemKind.Unknown, odd?.kind)
        assertEquals(SyncScopeItemState.Unknown, odd?.state)
        assertEquals("k", odd?.label)
        assertNull(SyncScopeItem.fromJson(Json.parse("""{"kind":"setting"}""")))
    }

    @Test
    fun scopeGroupStateComesFromEffectiveSyncedFlags() {
        assertEquals(SyncGroupState.Mixed, group("appearance").state())
        assertEquals(SyncGroupState.Local, group("proxy").state())
        assertEquals(SyncGroupState.Sync, group("rss").state())
        assertEquals(SyncGroupState.Sync, group("somethingNew").state())
        assertEquals("syncScopeMixed", group("appearance").statusKey)
        assertNull(group("rss").statusKey)
        assertNull(group("somethingNew").labelKey)
        assertEquals("Something new", group("somethingNew").fallbackLabel)
        assertEquals("syncScopeRss", group("rss").labelKey)
        assertEquals("syncScopeBtGuard", SyncScopeRules.groupLabelKey("btGuard"))
    }

    @Test
    fun groupToggleOnlyTouchesItemsThatNeedToChange() {
        // 混合 → 只恢复当前不同步的项（已同步的项不被重新取向），带取向。
        val appearance = group("appearance")
        assertTrue(appearance.enablesSync)
        assertEquals(
            SyncLocalOnlyParams(listOf("appearance.dark_theme"), false, SyncPrefer.Local),
            appearance.toggleParams(SyncPrefer.Local),
        )
        // 本机专属 → 恢复全部。
        assertEquals(
            SyncLocalOnlyParams(listOf("proxy.mode", "proxy.host"), false, SyncPrefer.Cloud),
            group("proxy").toggleParams(SyncPrefer.Cloud),
        )
        // 全部同步 → 切为本设备专属，不带取向。
        val rss = group("rss")
        assertFalse(rss.enablesSync)
        assertEquals(SyncLocalOnlyParams(listOf("rss.sources"), true), rss.toggleParams(SyncPrefer.Local))
    }

    @Test
    fun preferIsOnlySentWhenRestoringSync() {
        assertEquals(
            Json.parse("""{"keys":["a"],"localOnly":false,"prefer":"local"}"""),
            SyncLocalOnlyParams(listOf("a"), false, SyncPrefer.Local).toJson(),
        )
        assertEquals(
            Json.parse("""{"keys":["a"],"localOnly":false,"prefer":"cloud"}"""),
            SyncLocalOnlyParams(listOf("a"), false, SyncPrefer.Cloud).toJson(),
        )
        // 旧语义：不带取向；本设备专属时即使带了也不发送。
        assertEquals(Json.parse("""{"keys":["a"],"localOnly":false}"""), SyncLocalOnlyParams(listOf("a"), false).toJson())
        assertEquals(Json.parse("""{"keys":["a"],"localOnly":true}"""), SyncLocalOnlyParams(listOf("a"), true, SyncPrefer.Local).toJson())
    }

    @Test
    fun unsupportedGroupHasNoToggleAndShowsReason() {
        val plugins = group("plugins")
        assertTrue(plugins.items.all { it.state == SyncScopeItemState.Unsupported })
        assertTrue(plugins.toggleItems.isEmpty())
        assertTrue(plugins.collections.isEmpty())
        assertEquals("syncStateUnsupported", plugins.items[0].statusKey)
        assertFalse(group("rss").toggleItems.isEmpty())
    }

    @Test
    fun memberRowsAndCollectionsOnlyForCollectionGroups() {
        val rss = group("rss")
        assertEquals(listOf("rss.sources"), rss.collections.map { it.key })
        assertTrue(group("appearance").collections.isEmpty())
        val member = rss.collections.single().children[0]
        assertEquals(SyncLocalOnlyParams(listOf(member.key), true), member.toggleParams(SyncPrefer.Local))
        val local = member.copy(synced = false, state = SyncScopeItemState.Local)
        assertEquals(SyncLocalOnlyParams(listOf(member.key), false, SyncPrefer.Cloud), local.toggleParams(SyncPrefer.Cloud))
    }

    @Test
    fun itemStatusKeysFollowStateAndReason() {
        fun item(state: SyncScopeItemState, reason: String? = null) = SyncScopeItem(
            "k", SyncScopeItemKind.Member, "k", true, true, false, state, reason, false, null, null, null, emptyList(),
        )
        assertNull(item(SyncScopeItemState.Synced).statusKey)
        assertEquals("syncStateDirty", item(SyncScopeItemState.Dirty).statusKey)
        assertEquals("syncStateLocal", item(SyncScopeItemState.Local).statusKey)
        assertEquals("syncStateTooLarge", item(SyncScopeItemState.TooLarge).statusKey)
        assertEquals("syncPendingCredentials", item(SyncScopeItemState.Pending, "credentials").statusKey)
        assertEquals("syncPendingConsent", item(SyncScopeItemState.Pending, "consent").statusKey)
        assertEquals("syncPendingNeedsPlugin", item(SyncScopeItemState.Pending, "needsPlugin").statusKey)
        assertEquals("syncPendingTitle", item(SyncScopeItemState.Pending, "mystery").statusKey)
        assertEquals("syncStateUnsupported", item(SyncScopeItemState.Unsupported, "featureMissing").statusKey)
        assertEquals("syncReasonNeedsAppUpdate", item(SyncScopeItemState.Unsupported, "needsAppUpdate").statusKey)
        assertEquals("syncReasonLocalPackage", item(SyncScopeItemState.Unsyncable, "localPackage").statusKey)
        assertEquals("syncReasonDevMode", item(SyncScopeItemState.Unsyncable, "devMode").statusKey)
        assertEquals("syncStateUnsyncable", item(SyncScopeItemState.Unsyncable).statusKey)
        assertFalse(item(SyncScopeItemState.Unsupported).togglable)
        assertFalse(item(SyncScopeItemState.Unsyncable).togglable)
        assertTrue(item(SyncScopeItemState.Pending).togglable)
        assertFalse(item(SyncScopeItemState.Unknown).togglable)
        assertEquals("syncStateUnsupported", item(SyncScopeItemState.Unknown).statusKey)
        assertEquals("syncReasonNeedsAppUpdate", item(SyncScopeItemState.Unknown, "needsAppUpdate").statusKey)
    }

    @Test
    fun collectionPolicyDecodesDefaultsAndEncodesWire() {
        assertEquals(SyncCollectionPolicy(), SyncCollectionPolicy.fromJson(null))
        assertEquals(SyncCollectionPolicy(), SyncCollectionPolicy.fromJson(Json.parse("""{}""")))
        // 旧主机不下发 syncCredentials：读作 false。
        assertFalse(SyncCollectionPolicy.fromJson(Json.parse("""{"incoming":"ask","deletes":"keep","rssAutoDownload":false}""")).syncCredentials)
        assertTrue(SyncCollectionPolicy.fromJson(Json.parse("""{"syncCredentials":true}""")).syncCredentials)
        assertEquals(
            Json.parse("""{"collection":"rss.sources","policy":{"incoming":"ask","deletes":"follow","rssAutoDownload":true,"syncCredentials":false}}"""),
            SyncCollectionPolicyParams("rss.sources", SyncCollectionPolicy(incoming = SyncIncoming.Ask)).toJson(),
        )
        assertEquals(
            Json.parse("""{"collection":"rss.sources","policy":{"incoming":"auto","deletes":"follow","rssAutoDownload":true,"syncCredentials":true}}"""),
            SyncCollectionPolicyParams("rss.sources", SyncCollectionPolicy(syncCredentials = true)).toJson(),
        )
        // 只改一个开关，其余策略字段保持当前值；集合项没有下发策略时按默认。
        val rss = group("rss").items.single()
        assertEquals(
            SyncCollectionPolicyParams("rss.sources", SyncCollectionPolicy(SyncIncoming.Auto, SyncDeletes.Keep, false, true)),
            SyncScopeRules.policyParams(rss, incomingAsk = false),
        )
        assertEquals(
            SyncCollectionPolicyParams("rss.sources", SyncCollectionPolicy(SyncIncoming.Ask, SyncDeletes.Follow, false, true)),
            SyncScopeRules.policyParams(rss, deletesKeep = false),
        )
        assertEquals(
            SyncCollectionPolicyParams("rss.sources", SyncCollectionPolicy(SyncIncoming.Ask, SyncDeletes.Keep, true, true)),
            SyncScopeRules.policyParams(rss, rssAutoDownload = true),
        )
        assertEquals(
            SyncCollectionPolicyParams("rss.sources", SyncCollectionPolicy(SyncIncoming.Ask, SyncDeletes.Keep, false, false)),
            SyncScopeRules.policyParams(rss, syncCredentials = false),
        )
        val bare = rss.copy(policy = null)
        assertEquals(
            SyncCollectionPolicyParams("rss.sources", SyncCollectionPolicy(deletes = SyncDeletes.Keep)),
            SyncScopeRules.policyParams(bare, deletesKeep = true),
        )
        assertEquals(
            SyncCollectionPolicyParams("rss.sources", SyncCollectionPolicy(syncCredentials = true)),
            SyncScopeRules.policyParams(bare, syncCredentials = true),
        )
    }

    @Test
    fun credentialsToggleOnlyForCredentialCollections() {
        assertTrue(SyncScopeRules.supportsCredentials("rss.sources"))
        assertTrue(SyncScopeRules.supportsCredentials("webhooks.endpoints"))
        assertTrue(SyncScopeRules.supportsCredentials("plugins.settings"))
        assertFalse(SyncScopeRules.supportsCredentials("plugins.installed"))
        assertFalse(SyncScopeRules.supportsCredentials("notes.items"))
    }

    @Test
    fun pendingCountDecodesAndDefaultsToZero() {
        assertEquals(3, SyncStatusDto.fromJson(Json.parse("""{"enabled":true,"revision":1,"dirtyKeys":[],"pendingCount":3}""")).pendingCount)
        assertEquals(0, SyncStatusDto.fromJson(Json.parse("""{"enabled":true,"revision":1,"dirtyKeys":[]}""")).pendingCount)
    }

    @Test
    fun pendingDecodesAndOffersMobileActions() {
        val list = SyncPending.listFromJson(
            Json.parse(
                """[
                  {"id":"p1","kind":"credentials","key":"rss.sources.aaaaaaaaaaaaaaaaaaaaaaaa","label":"Feed","missingFields":["url","cookies"],"fields":{"name":"Feed"},"sourceDevice":"NAS"},
                  {"id":"p2","kind":"consent","key":"plugins.installed.bbbbbbbbbbbbbbbbbbbbbbbb","label":"Plugin"},
                  {"id":"p3","kind":"needsPlugin","key":"rss.sources.cccccccccccccccccccccccc","label":"Provider feed"},
                  {"id":"p4","kind":"incoming","key":"webhooks.endpoints.dddddddddddddddddddddddd","label":"Hook"},
                  {"id":"p5","kind":"bulkDelete","key":"rss.sources","label":"Feeds","members":["A","B","C","D"]},
                  {"id":"p6","kind":"credentials","key":"rss.sources.eeeeeeeeeeeeeeeeeeeeeeee","label":"No fields"},
                  {"id":"p7","kind":"future","key":"k","label":"Future"},
                  {"kind":"incoming","key":"k","label":"No id"}
                ]""",
            ),
        )
        assertEquals(listOf("p1", "p2", "p3", "p4", "p5", "p6", "p7"), list.map { it.id })
        val byId = list.associateBy { it.id }
        assertEquals("NAS", byId.getValue("p1").sourceDevice)
        assertEquals(listOf("url", "cookies"), byId.getValue("p1").missingFields)
        assertEquals(listOf("A", "B", "C", "D"), byId.getValue("p5").members)
        assertEquals(listOf(SyncPendingAction.Fill, SyncPendingAction.Dismiss), byId.getValue("p1").actions)
        assertEquals(listOf(SyncPendingAction.Dismiss), byId.getValue("p2").actions)
        assertEquals(listOf(SyncPendingAction.Dismiss), byId.getValue("p3").actions)
        assertEquals(listOf(SyncPendingAction.Accept, SyncPendingAction.Dismiss), byId.getValue("p4").actions)
        assertEquals(
            listOf(SyncAcceptAction.Follow, SyncAcceptAction.Keep, SyncAcceptAction.Restore),
            byId.getValue("p5").actions.map { it.accept },
        )
        // 没有可补填字段的凭据项不给「补填」。
        assertEquals(listOf(SyncPendingAction.Dismiss), byId.getValue("p6").actions)
        // 「地址不含凭据」只给 RSS 的凭据补填，且不出现在列表行动作里（它要求先填订阅地址）。
        assertTrue(byId.getValue("p1").canMarkUrlSafe)
        assertTrue(byId.getValue("p6").canMarkUrlSafe)
        assertFalse(byId.getValue("p2").canMarkUrlSafe)
        assertFalse(byId.getValue("p3").canMarkUrlSafe)
        assertFalse(byId.getValue("p5").canMarkUrlSafe)
        assertFalse(list.any { SyncPendingAction.UrlNoCredentials in it.actions })
        assertEquals("syncPendingBulkDelete", byId.getValue("p5").kind.labelKey)
        // 未知种类照常列出，只给「忽略」。
        assertEquals(SyncPendingKind.Unknown, byId.getValue("p7").kind)
        assertEquals(listOf(SyncPendingAction.Dismiss), byId.getValue("p7").actions)
        assertEquals("syncPendingTitle", byId.getValue("p7").kind.labelKey)
        assertEquals(emptyList<SyncPending>(), SyncPending.listFromJson(null))
    }

    @Test
    fun pendingParamsMatchWireShape() {
        assertEquals(Json.parse("""{"id":"p1"}"""), SyncPendingIdParams("p1").toJson())
        assertEquals(
            Json.parse("""{"id":"p1","values":{"cookies":"a=b"}}"""),
            SyncAcceptPendingParams("p1", mapOf("cookies" to JsonValue.Str("a=b"))).toJson(),
        )
        assertEquals(
            Json.parse("""{"id":"p5","values":{},"action":"restore"}"""),
            SyncAcceptPendingParams("p5", action = SyncAcceptAction.Restore).toJson(),
        )
        assertEquals(
            Json.parse("""{"id":"p1","values":{"url":"https://x/y?token=1"},"action":"urlHasNoCredentials"}"""),
            SyncAcceptPendingParams("p1", mapOf("url" to JsonValue.Str("https://x/y?token=1")), SyncPendingAction.UrlNoCredentials.accept).toJson(),
        )
        assertEquals(Json.parse("""{"id":"p4","values":{}}"""), SyncAcceptPendingParams("p4").toJson())
        assertEquals(
            listOf(
                "syncPendingFill", "syncPendingAccept", "syncPendingDismiss", "syncBulkDeleteFollow", "syncBulkDeleteKeep",
                "syncBulkDeleteRestore", "syncPendingUrlNoCredentials",
            ),
            SyncPendingAction.entries.map { it.labelKey },
        )
    }

    @Test
    fun pendingFillFormMapsFieldsToControlsLabelsAndValues() {
        val rss = "rss.sources.aaaaaaaaaaaaaaaaaaaaaaaa"
        val hook = "webhooks.endpoints.bbbbbbbbbbbbbbbbbbbbbbbb"
        assertEquals("rssUrlLabel", SyncPendingFields.labelKey(rss, "url"))
        assertEquals("webhookFieldUrl", SyncPendingFields.labelKey(hook, "url"))
        assertEquals("rssCookiesLabel", SyncPendingFields.labelKey(rss, "cookies"))
        assertEquals("rssProxyLabel", SyncPendingFields.labelKey(rss, "proxyUrl"))
        assertEquals("rssProxyLabel", SyncPendingFields.labelKey(rss, "proxy_url"))
        assertEquals("webhookFieldHeaders", SyncPendingFields.labelKey(hook, "headers"))
        assertEquals("webhookFieldSign", SyncPendingFields.labelKey(hook, "signSecret"))
        assertNull(SyncPendingFields.labelKey(rss, "providerConfig"))
        assertEquals(SyncPendingFields.Control.Secret, SyncPendingFields.control("sign_secret"))
        assertEquals(SyncPendingFields.Control.Multiline, SyncPendingFields.control("cookies"))
        assertEquals(SyncPendingFields.Control.Headers, SyncPendingFields.control("headers"))
        assertEquals(SyncPendingFields.Control.Text, SyncPendingFields.control("url"))

        assertEquals(JsonValue.Str("https://x/y?token=1"), SyncPendingFields.value("url", "  https://x/y?token=1 \n"))
        assertEquals(
            Json.parse("""{"Authorization":"Bearer t","X-Key":"a:b"}"""),
            SyncPendingFields.value("headers", "Authorization: Bearer t\n\nbroken line\n: nameless\nX-Key:a:b"),
        )
        assertTrue(SyncPendingFields.isFilled("url", " x "))
        assertFalse(SyncPendingFields.isFilled("url", "  "))
        assertTrue(SyncPendingFields.isFilled("headers", "A: b"))
        assertFalse(SyncPendingFields.isFilled("headers", "no colon here"))
    }

    @Test
    fun bulkPlanAndHistoryDecode() {
        val plan = SyncBulkPlan.fromJson(
            Json.parse(
                """{"changes":[{"key":"a","label":"A","action":"upload"},{"key":"b","label":"B","action":"delete"},{"key":"c","action":"apply"},{"label":"no key","action":"apply"}],"applied":false}""",
            ),
        )
        assertFalse(plan.applied)
        assertEquals(
            listOf(
                SyncBulkChange("a", "A", SyncBulkChangeAction.Upload),
                SyncBulkChange("b", "B", SyncBulkChangeAction.Delete),
                SyncBulkChange("c", "c", SyncBulkChangeAction.Apply),
            ),
            plan.changes,
        )
        assertEquals(SyncBulkPlan(emptyList(), false), SyncBulkPlan.fromJson(null))
        assertEquals(Json.parse("""{"dryRun":true}"""), SyncBulkParams(true).toJson())
        assertEquals(Json.parse("""{"dryRun":false}"""), SyncBulkParams(false).toJson())

        val history = SyncHistoryEntry.listFromJson(
            Json.parse(
                """[
                  {"id":"h1","key":"proxy.mode","label":"proxy.mode","change":"changed","deviceName":"NAS","atUnixMs":1760000000000,"revertible":true},
                  {"id":"h2","key":"rss.sources.aaaaaaaaaaaaaaaaaaaaaaaa","label":"Feed","change":"removed","atUnixMs":5,"revertible":false},
                  {"id":"h3","key":"k","label":"K","change":"added","atUnixMs":6,"revertible":true},
                  {"key":"no id"}
                ]""",
            ),
        )
        assertEquals(listOf("h1", "h2", "h3"), history.map { it.id })
        assertEquals(listOf(SyncHistoryChange.Changed, SyncHistoryChange.Removed, SyncHistoryChange.Added), history.map { it.change })
        assertEquals("NAS", history[0].deviceName)
        assertNull(history[1].deviceName)
        assertEquals(1_760_000_000_000L, history[0].atUnixMs)
        assertTrue(history[0].revertible)
        assertFalse(history[1].revertible)
        assertEquals(Json.parse("""{"id":"h1"}"""), SyncHistoryRevertParams("h1").toJson())
    }

    @Test
    fun scopeUnavailableOnlyForMethodNotFound() {
        assertTrue(SyncScopeRules.isScopeUnavailable(HostException(HostErrorCode.Unsupported)))
        assertFalse(SyncScopeRules.isScopeUnavailable(HostException(HostErrorCode.Unavailable)))
        assertFalse(SyncScopeRules.isScopeUnavailable(HostException(HostErrorCode.Timeout)))
        assertFalse(SyncScopeRules.isScopeUnavailable(HostException(HostErrorCode.Internal)))
    }

    @Test
    fun syncV2MethodNamesMatchProtocol() {
        assertEquals("agent.sync.scope", HostMethod.agentSyncScope)
        assertEquals("agent.sync.setCollectionPolicy", HostMethod.agentSyncSetCollectionPolicy)
        assertEquals("agent.sync.pending", HostMethod.agentSyncPending)
        assertEquals("agent.sync.acceptPending", HostMethod.agentSyncAcceptPending)
        assertEquals("agent.sync.dismissPending", HostMethod.agentSyncDismissPending)
        assertEquals("agent.sync.overwriteCloud", HostMethod.agentSyncOverwriteCloud)
        assertEquals("agent.sync.restoreFromCloud", HostMethod.agentSyncRestoreFromCloud)
        assertEquals("agent.sync.history", HostMethod.agentSyncHistory)
        assertEquals("agent.sync.revert", HostMethod.agentSyncRevert)
    }
}

// ───────────── 集合成员键 / 范围树查找 ─────────────

class SyncMemberKeyTest {
    @Test
    fun fixedVectorsMatchRustAndWeb() {
        // `echo -n alice@bili | shasum -a 256` 前 24 位；同 `sync_collections.rs` / Web `syncMember.test.ts`。
        assertEquals("plugins.installed.289a396bc2e2a53be05e6296", SyncMemberKey.key(SyncMemberKey.PLUGINS_SCOPE, "alice@bili"))
        assertEquals("plugins.settings.289a396bc2e2a53be05e6296", SyncMemberKey.key(SyncMemberKey.PLUGIN_SETTINGS_SCOPE, "alice@bili"))
        assertEquals("rss.sources.8df0a3ef8a1ab0e9aaecf115", SyncMemberKey.key(SyncMemberKey.RSS_SOURCES_SCOPE, "alice@bili-x"))
    }

    @Test
    fun segmentIsHexAndMapsBackToItsScope() {
        for (scope in SyncMemberKey.scopes) {
            val key = SyncMemberKey.key(scope, "作者@bilibili-插件")
            val segment = key.removePrefix("$scope.")
            assertEquals(SyncMemberKey.SEGMENT_LEN, segment.length)
            assertTrue(segment.all { it in '0'..'9' || it in 'a'..'f' })
            assertEquals(scope, SyncMemberKey.scopeOf(key))
            assertTrue(SyncMemberKey.matches(key, scope, "作者@bilibili-插件"))
            assertFalse(SyncMemberKey.matches(key, scope, "mallory@bili"))
        }
        assertNull(SyncMemberKey.scopeOf("rss.sources"))
        assertNull(SyncMemberKey.scopeOf("rss.sources.xyz"))
        assertNull(SyncMemberKey.scopeOf("rss.sources.ABCDEFABCDEFABCDEFABCDEF"))
        assertNull(SyncMemberKey.scopeOf("download.default_segments"))
    }

    @Test
    fun scopeConstantsMatchProtocol() {
        assertEquals(listOf("rss.sources", "webhooks.endpoints", "plugins.installed", "plugins.settings"), SyncMemberKey.scopes)
        assertEquals(24, SyncMemberKey.SEGMENT_LEN)
    }

    @Test
    fun scopeFindLocatesMembersByHashedKey() {
        val memberKey = SyncMemberKey.key(SyncMemberKey.RSS_SOURCES_SCOPE, "src-1")
        val tree = SyncScope.fromJson(
            Json.parse(
                """{"groups":[{"id":"rss","items":[
                  {"key":"rss.sources","kind":"collection","label":"rss.sources","synced":true,"defaultSynced":true,"overridden":false,"state":"synced",
                   "children":[{"key":"$memberKey","kind":"member","label":"Feed","synced":true,"defaultSynced":true,"overridden":false,"state":"synced","lastDevice":"NAS"}]}
                ]}]}""",
            ),
        )
        val member = tree.find(memberKey)
        assertEquals("Feed", member?.label)
        assertEquals("NAS", member?.lastDevice)
        assertEquals(SyncScopeItemKind.Collection, tree.find("rss.sources")?.kind)
        assertNull(tree.find(SyncMemberKey.key(SyncMemberKey.RSS_SOURCES_SCOPE, "other")))
    }
}
