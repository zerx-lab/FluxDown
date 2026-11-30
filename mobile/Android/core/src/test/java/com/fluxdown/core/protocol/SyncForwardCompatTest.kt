package com.fluxdown.core.protocol

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 前向兼容：已发布的移动端要能对接以后新增同步键 / 分组 / 集合范围 / 项种类与状态 / 待处理种类 / 目录代次的主机。
 * 任何一个未知取值都不能让整份 DTO 解码失败，也不能被误读成某个已知取值。
 */
class SyncForwardCompatTest {
    private val futureScope = """
        {"groups":[
          {"id":"appearance","items":[
            {"key":"appearance.theme_mode","kind":"setting","label":"appearance.theme_mode","synced":true,"defaultSynced":true,"overridden":false,"state":"synced"},
            {"key":"appearance.future_flag","kind":"setting","label":"appearance.future_flag","synced":true,"defaultSynced":true,"overridden":false,"state":"quarantined"}
          ]},
          {"id":"notesSync","items":[
            {"key":"notes.enabled","kind":"setting","label":"notes.enabled","synced":true,"defaultSynced":true,"overridden":false,"state":"synced"},
            {"key":"notes.items","kind":"collection","label":"notes.items","synced":true,"defaultSynced":true,"overridden":false,"state":"synced",
             "policy":{"incoming":"never","deletes":"archive","rssAutoDownload":true},
             "children":[
               {"key":"notes.items.aaaaaaaaaaaaaaaaaaaaaaaa","kind":"member","label":"Todo","synced":true,"defaultSynced":true,"overridden":false,"state":"synced"},
               {"key":"notes.items.bbbbbbbbbbbbbbbbbbbbbbbb","kind":"shortcut","label":"","synced":true,"defaultSynced":true,"overridden":false,"state":"synced"}
             ]},
            {"key":"notes.tags","kind":"collection","label":"notes.tags","synced":false,"defaultSynced":true,"overridden":false,"state":"local"}
          ]},
          {"id":"futureOnly","items":[
            {"key":"x.one","kind":"widget","label":"x.one","synced":true,"defaultSynced":true,"overridden":false,"state":"synced"},
            {"key":"x.two","kind":"setting","label":"x.two","synced":true,"defaultSynced":true,"overridden":false,"state":"mystery"}
          ]}
        ]}
    """.trimIndent()

    private fun tree(): SyncScope = SyncScope.fromJson(Json.parse(futureScope))

    @Test
    fun pendingGenerationAcceptsAnyGenerationNumber() {
        fun gen(json: String) = SyncStatusDto.fromJson(Json.parse(json)).pendingGeneration
        assertEquals(3, gen("""{"enabled":true,"pendingGeneration":3}"""))
        assertEquals(0, gen("""{"enabled":true,"pendingGeneration":0}"""))
        assertEquals(Int.MAX_VALUE, gen("""{"enabled":true,"pendingGeneration":99999999999}"""))
        assertNull(gen("""{"enabled":true,"pendingGeneration":null}"""))
        // 非数字不让整份状态解码失败。
        val odd = SyncStatusDto.fromJson(Json.parse("""{"enabled":true,"revision":"x","dirtyKeys":5,"pendingGeneration":"two","pendingCount":-4}"""))
        assertTrue(odd.enabled)
        assertEquals(0, odd.pendingCount)
        assertTrue(odd.dirtyKeys.isEmpty())
    }

    @Test
    fun unknownErrorReasonFallsBackToGenericSyncText() {
        val status = SyncStatusDto(enabled = true, lastErrorReason = "somethingFromTheFuture")
        assertEquals(SyncPhase.Error, SyncRules.phase(status))
        assertEquals("cloudSyncErrorGeneric", SyncRules.reasonKey(status))
    }

    @Test
    fun unknownKindAndStateAreNeutralAndNotToggleable() {
        val groups = tree().groups.associateBy { it.id }
        val appearance = groups.getValue("appearance")
        val future = appearance.items[1]
        assertEquals(SyncScopeItemState.Unknown, future.state)
        assertFalse(future.togglable)
        assertEquals("syncStateUnsupported", future.statusKey)
        // 未知状态的项不参与分组开关：只切本版本认得的项。
        assertEquals(listOf("appearance.theme_mode"), appearance.toggleItems.map { it.key })
        assertEquals(
            SyncLocalOnlyParams(listOf("appearance.theme_mode"), true),
            appearance.toggleParams(null),
        )
        assertEquals(SyncGroupState.Sync, appearance.state())

        val widget = groups.getValue("futureOnly").items[0]
        assertEquals(SyncScopeItemKind.Unknown, widget.kind)
        assertFalse(widget.togglable)
        assertEquals("syncStateUnsupported", widget.statusKey)
    }

    @Test
    fun groupWithOnlyUnknownItemsListsReasonWithoutToggle() {
        val future = tree().groups.first { it.id == "futureOnly" }
        assertTrue(future.toggleItems.isEmpty())
        assertTrue(future.collections.isEmpty())
        assertEquals(listOf("syncStateUnsupported", "syncStateUnsupported"), future.items.map { it.statusKey })
        // 没有可切换项时不生成任何 setLocalOnly 键（不会向主机发它不一定认得的键）。
        assertTrue(future.toggleParams(SyncPrefer.Local).keys.isEmpty())
    }

    @Test
    fun unknownGroupHasHumanizedLabelAndUnknownCollectionRendersMembers() {
        val notes = tree().groups.first { it.id == "notesSync" }
        assertNull(notes.labelKey)
        assertEquals("Notes sync", notes.fallbackLabel)
        // 集合按项种类判定，与分组 id 无关；未知集合的成员照常列出，未知成员种类不给开关。
        assertEquals(listOf("notes.items", "notes.tags"), notes.collections.map { it.key })
        val items = notes.collections[0]
        assertTrue(items.supportsPolicy)
        assertEquals(listOf("Todo", ""), items.children.map { it.label })
        assertTrue(items.children[0].togglable)
        assertFalse(items.children[1].togglable)
        assertEquals("syncStateUnsupported", items.children[1].statusKey)
        // 集合分组里的非集合设置键仍有分组开关。
        assertEquals(listOf("notes.enabled"), notes.withoutCollections().toggleItems.map { it.key })
        assertEquals("Items", SyncScopeRules.humanizeKey("notes.items"))
    }

    @Test
    fun unknownPolicyValuesSurviveWritingAnotherField() {
        val items = tree().groups.first { it.id == "notesSync" }.collections[0]
        assertEquals(SyncIncoming("never"), items.policy?.incoming)
        assertEquals(SyncDeletes("archive"), items.policy?.deletes)
        // 只改「保留删除」时，未知的入站策略原样回写，不被改成默认值。
        val params = SyncScopeRules.policyParams(items, deletesKeep = true)
        assertEquals(
            Json.parse("""{"collection":"notes.items","policy":{"incoming":"never","deletes":"keep","rssAutoDownload":true}}"""),
            params.toJson(),
        )
        assertEquals(SyncIncoming.Auto, SyncIncoming.fromWire(null))
        assertEquals(SyncIncoming.Auto, SyncIncoming.fromWire(""))
        assertEquals(SyncDeletes.Follow, SyncDeletes.fromWire(null))
    }

    @Test
    fun policyIsOnlyOfferedForKnownScopesOrWhenHostSendsOne() {
        val notes = tree().groups.first { it.id == "notesSync" }
        assertTrue(notes.collections[0].supportsPolicy)
        // 主机没为该集合下发策略且不是内置范围：不显示策略开关（避免向它发不认得的 setCollectionPolicy）。
        assertFalse(notes.items.first { it.key == "notes.tags" }.supportsPolicy)
        val rssWithoutPolicy = SyncScopeItem.fromJson(
            Json.parse("""{"key":"rss.sources","kind":"collection","state":"synced","synced":true}"""),
        )
        assertTrue(rssWithoutPolicy?.supportsPolicy == true)
    }

    @Test
    fun unknownCollectionScopeDoesNotBreakMemberMarks() {
        val future = "notes.items." + "a".repeat(SyncMemberKey.SEGMENT_LEN)
        // 未知范围的成员键不属于任何内置集合，也不会被误认为订阅 / Webhook 成员（草稿匹配用 scopeOf）。
        assertNull(SyncMemberKey.scopeOf(future))
        assertNull(SyncMemberKey.scopeOf("rss.sources.archive." + "a".repeat(SyncMemberKey.SEGMENT_LEN)))
        // 内置范围成员键照常解析；范围树里能按键找到未知集合的成员。
        val rssKey = SyncMemberKey.key(SyncMemberKey.RSS_SOURCES_SCOPE, "src")
        assertEquals(SyncMemberKey.RSS_SOURCES_SCOPE, SyncMemberKey.scopeOf(rssKey))
        assertEquals("Todo", tree().find("notes.items.aaaaaaaaaaaaaaaaaaaaaaaa")?.label)
        assertNull(tree().find(rssKey))
    }

    @Test
    fun pendingWithUnknownKindIsListedWithDismissOnly() {
        val list = SyncPending.listFromJson(
            Json.parse(
                """[
                  {"id":"a","kind":"quotaExceeded","key":"notes.items","label":"Notes","missingFields":["token"],"members":["x"]},
                  {"id":"b","kind":42,"key":"k"},
                  {"id":"c"},
                  {"kind":"incoming"},
                  "junk"
                ]""",
            ),
        )
        assertEquals(listOf("a", "b", "c"), list.map { it.id })
        assertTrue(list.all { it.kind == SyncPendingKind.Unknown })
        // 未知种类即便带了补填字段也只能忽略；列表与 `pendingCount` 同口径（不丢项）。
        assertTrue(list.all { it.actions == listOf(SyncPendingAction.Dismiss) })
        assertFalse(list.any { it.canMarkUrlSafe })
    }

    @Test
    fun unknownBulkActionAndHistoryChangeStayUnknown() {
        val plan = SyncBulkPlan.fromJson(Json.parse("""{"changes":[{"key":"a","action":"merge"},{"key":"b"}],"applied":true}"""))
        assertEquals(listOf(SyncBulkChangeAction.Unknown, SyncBulkChangeAction.Unknown), plan.changes.map { it.action })
        assertTrue(plan.applied)
        val history = SyncHistoryEntry.listFromJson(Json.parse("""[{"id":"h","key":"k","change":"moved","atUnixMs":1}]"""))
        assertEquals(SyncHistoryChange.Unknown, history.single().change)
    }

    @Test
    fun wholeScopeDecodesEvenWhenEveryValueIsUnexpected() {
        val scope = SyncScope.fromJson(
            Json.parse(
                """{"groups":[
                  {"id":"g","items":[
                    {"key":"k","kind":1,"label":null,"synced":"yes","state":{"a":1},"reason":5,"children":"none","policy":[]},
                    {"key":"j","kind":"member","children":[{"key":"m","kind":"member"},null,3]}
                  ]},
                  {"id":7,"items":[]},
                  "text"
                ]}""",
            ),
        )
        assertEquals(listOf("g"), scope.groups.map { it.id })
        val first = scope.groups.single().items
        assertEquals(listOf("k", "j"), first.map { it.key })
        assertEquals(SyncScopeItemKind.Unknown, first[0].kind)
        assertEquals(SyncScopeItemState.Unknown, first[0].state)
        assertNull(first[0].policy)
        assertEquals(listOf("m"), first[1].children.map { it.key })
        assertNotNull(scope.find("m"))
    }

    @Test
    fun humanizeTurnsIdentifiersIntoReadableLabels() {
        assertEquals("Bt guard", SyncScopeRules.humanize("btGuard"))
        assertEquals("Max concurrent tasks", SyncScopeRules.humanize("max_concurrent_tasks"))
        assertEquals("Notes sync", SyncScopeRules.humanize("notes.sync"))
        assertEquals("RSS", SyncScopeRules.humanize("RSS"))
        assertEquals("", SyncScopeRules.humanize(""))
        assertEquals("Items", SyncScopeRules.humanizeKey("notes.items"))
        assertEquals("Solo", SyncScopeRules.humanizeKey("solo"))
        assertEquals("Api token", SyncPendingFields.fallbackLabel("apiToken"))
    }

    @Test
    fun fillErrorFieldPointsAtHeadersOnlyForInvalidHeaders() {
        val missing = listOf("url", "headers", "signSecret")
        assertEquals("headers", SyncPendingFields.errorField("syncInvalidHeaders", missing))
        assertNull(SyncPendingFields.errorField("syncInvalidHeaders", listOf("url")))
        assertNull(SyncPendingFields.errorField("syncCredentialRequired", missing))
        assertNull(SyncPendingFields.errorField("syncFeatureMissing", missing))
        assertNull(SyncPendingFields.errorField(null, missing))
        // 未知补填字段按文本框处理，提交值取去空白的字符串。
        assertEquals(SyncPendingFields.Control.Text, SyncPendingFields.control("apiToken"))
        assertEquals(JsonValue.Str("t"), SyncPendingFields.value("apiToken", " t "))
    }
}
