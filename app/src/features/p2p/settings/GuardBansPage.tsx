// 封禁名单：按分层与规则筛选、搜索，解除、加白、手动添加与导出。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { native } from "../../../bridge";
import { t, translate } from "../../../i18n";
import type { BtGuardEntryDto } from "../../../shared/protocol";
import {
  BT_GUARD_LAYERS_FILTER, BT_GUARD_RULE_FILTER, canRemoveEntry, canWhitelistEntry, chunkIds, DEFAULT_ENTRY_FILTER, entriesQuery, type EntryFilter,
  formatRemaining, removableIds,
} from "../../../shared/settings";
import { confirm, HostTag, offlineReason, reasonOf, router, toast, usePageHost, usePageState } from "../../../shell";
import { type ActionEntry, ActionMenu, Button, IconButton, Page, Row, SearchField, SelectableRow } from "../../../ui";
import { copyText } from "../../group/actions";
import { enumText } from "../task/guard";
import { useFeed } from "./feed";
import { FeedList, FilterButton } from "./FeedList";
import { factLines } from "./facts";

const SEARCH_DEBOUNCE_MS = 300;

/** 名单在别处改过（添加面板）时加一，让列表重读。 */
export const entriesChanged = signal(0);

export function GuardBansPage(): JSX.Element {
  const host = usePageHost();
  const filter = usePageState<EntryFilter>("filter", () => DEFAULT_ENTRY_FILTER);
  const query = usePageState("query", () => "");
  const picked = signal<ReadonlySet<number> | null>(null);
  const working = signal(false);
  const feed = useFeed<BtGuardEntryDto>(
    () => `${JSON.stringify(filter())}|${entriesChanged()}`,
    (offset, limit) => host.rpc.daemon.bt.guard.entries.list({ ...entriesQuery(untracked(filter), 0, limit), offset }),
  );
  let typing: ReturnType<typeof setTimeout> | undefined;
  const search = (text: string) => {
    query.set(text);
    clearTimeout(typing);
    typing = setTimeout(() => filter.update((all) => ({ ...all, query: text })), SEARCH_DEBOUNCE_MS);
  };
  const items = () => feed.items() ?? [];
  const pickedIds = () => removableIds(items(), picked() ?? new Set());
  const selectable = () => items().filter(canRemoveEntry);
  const filtered = () => filter().layer !== "all" || filter().rule !== "all" || filter().query.trim() !== "";

  const run = async (work: () => Promise<string>) => {
    if (untracked(working)) return;
    working.set(true);
    try {
      toast.show({ text: await work() });
      Haptics.notification("success");
    } catch (error) {
      toast.show({ tone: "error", text: reasonOf(error, host.name()) });
      Haptics.notification("error");
    } finally {
      working.set(false);
      feed.reload();
    }
  };
  const release = async (ids: readonly number[]) => {
    if (ids.length > 1) {
      const answer = await confirm({
        title: t("appGuardReleaseTitle", { n: ids.length, host: host.name() }),
        message: t("appGuardReleaseMessage"),
        actions: [{ id: "release", label: t("btGuardRelease"), destructive: true }],
      });
      if (answer === null) return;
    }
    picked.set(null);
    await run(async () => {
      let removed = 0;
      for (const chunk of chunkIds(ids)) removed += (await host.rpc.daemon.bt.guard.entries.remove({ ids: chunk })).removed;
      return t("btGuardReleased", { n: removed });
    });
  };
  const allow = (entry: BtGuardEntryDto) =>
    run(async () => {
      await host.rpc.daemon.bt.guard.entries.add({ cidr: entry.cidr, action: "allow", reason: "" });
      return t("btGuardAllowed", { cidr: entry.cidr });
    });
  const copyList = () =>
    run(async () => {
      const { layer } = untracked(filter);
      const result = await host.rpc.daemon.bt.guard.export(layer === "all" ? {} : { layer });
      await native.clipboard.write({ text: result.text });
      return t("appGuardCopied", { n: result.lines });
    });
  const pick = (id: number, on: boolean) =>
    picked.update((all) => {
      const next = new Set(all ?? []);
      if (on) next.add(id);
      else next.delete(id);
      return next;
    });

  const menu = (): ActionEntry[] => [
    { id: "select", label: t("mobileRssSelect"), icon: "square-check", disabled: selectable().length === 0, detail: selectable().length === 0 ? t("btGuardEntriesEmpty") : undefined, onSelect: () => picked.set(new Set()) },
    { id: "copy", label: t("appGuardCopyList"), icon: "copy", disabled: host.data.readonly(), detail: offlineReason(host)?.title, onSelect: () => void copyList() },
  ];
  const selected = picked;

  return (
    <Page
      title={t("setSubBtBans")}
      variant="pushed"
      tag={<HostTag />}
      scroll={false}
      actions={[
        { id: "guard-add", icon: "plus", label: t("btGuardAddEntry"), disabled: host.data.readonly(), onPress: () => router.present({ name: "guardAddEntry" }) },
        { id: "guard-more", icon: "ellipsis", label: t("moreActions"), busy: working(), menu: menu() },
      ]}
      selection={
        selected() && {
          title: t("btGuardSelectedCount", { n: pickedIds().length }),
          allSelected: selectable().length > 0 && pickedIds().length === selectable().length,
          onDone: () => picked.set(null),
          onSelectAll: (all) => picked.set(new Set(all ? selectable().map((entry) => entry.id) : [])),
        }
      }
      footer={
        selected() ? (
          <Button
            block
            variant="destructive"
            label={t("btGuardReleaseSelected")}
            disabled={host.data.readonly() || pickedIds().length === 0}
            onPress={() => void release(untracked(pickedIds))}
            testID="guard-release-picked"
          />
        ) : undefined
      }
    >
      <FeedList
        feed={feed}
        filtered={filtered()}
        emptyTitle={t("btGuardEntriesEmpty")}
        testID="guard-entries"
        filters={
          <>
            <SearchField value={query()} onChange={search} placeholder={t("btGuardSearchPlaceholder")} testID="guard-search" />
            <View class="flex-row flex-wrap gap-2">
              <FilterButton
                label={t("btGuardColLayer")}
                value={filter().layer}
                options={BT_GUARD_LAYERS_FILTER.map((key) => ({ key, label: enumText("btGuardLayer", key) }))}
                onChange={(key) => filter.update((all) => ({ ...all, layer: key as EntryFilter["layer"] }))}
                testID="guard-layer"
              />
              <FilterButton
                label={t("btGuardColRule")}
                value={filter().rule}
                options={BT_GUARD_RULE_FILTER.map((key) => ({ key, label: enumText("btGuardRule", key) }))}
                onChange={(key) => filter.update((all) => ({ ...all, rule: key as EntryFilter["rule"] }))}
                testID="guard-rule"
              />
            </View>
          </>
        }
      >
        {(entry, index) => (
          <EntryRow
            entry={entry()}
            first={index() === 0}
            selecting={picked() !== null}
            selected={picked()?.has(entry().id) ?? false}
            busy={working()}
            onPick={(on) => pick(untracked(entry).id, on)}
            onAllow={() => void allow(untracked(entry))}
            onRelease={() => void release([untracked(entry).id])}
          />
        )}
      </FeedList>
    </Page>
  );
}

interface EntryRowProps {
  entry: BtGuardEntryDto;
  first: boolean;
  selecting: boolean;
  selected: boolean;
  busy: boolean;
  onPick: (on: boolean) => void;
  onAllow: () => void;
  onRelease: () => void;
}

function EntryRow(props: EntryRowProps): JSX.Element {
  const host = usePageHost();
  const locked = () => props.busy || host.data.readonly();
  const description = () =>
    [
      [
        enumText("btGuardAction", props.entry.action),
        enumText("btGuardLayer", props.entry.layer),
        props.entry.rule ? enumText("btGuardRule", props.entry.rule) : "",
        formatRemaining(translate, props.entry.remainingSecs),
      ]
        .filter((part, at, all) => part !== "" && all.indexOf(part) === at)
        .join(" · "),
      [props.entry.reason, props.entry.source].filter((part) => part !== undefined && part.trim() !== "").join(" · "),
      ...factLines(props.entry.evidence),
    ]
      .filter((line) => line !== "")
      .join("\n");
  const menu = (): ActionEntry[] => {
    const why = offlineReason(host)?.title;
    const entries: ActionEntry[] = [
      { id: "copy", label: t("appGuardCopyAddress"), icon: "copy", onSelect: () => void copyText(props.entry.cidr) },
    ];
    if (canWhitelistEntry(props.entry)) entries.push({ id: "allow", label: t("btGuardAllowEntry"), icon: "shield-check", disabled: locked(), detail: why, onSelect: props.onAllow });
    entries.push(
      canRemoveEntry(props.entry)
        ? { id: "release", label: t("btGuardRelease"), icon: "trash-2", destructive: true, disabled: locked(), detail: why, onSelect: props.onRelease }
        : { id: "release", label: t("btGuardRelease"), icon: "trash-2", disabled: true, detail: t("btGuardCloudEntryHint"), onSelect: () => undefined },
    );
    return entries;
  };
  return (
    <SelectableRow
      selecting={props.selecting && canRemoveEntry(props.entry)}
      selected={props.selected}
      onSelect={(on) => props.onPick(on)}
      accessibilityLabel={`${props.entry.cidr}, ${description()}`}
      margin="page"
      testID={`guard-pick:${props.entry.id}`}
    >
      <Row
        title={props.entry.cidr}
        description={description()}
        margin="page"
        separator={!props.first}
        control={
          <If when={!props.selecting}>
            <ActionMenu title={props.entry.cidr} trigger={<IconButton icon="ellipsis" label={`${t("moreActions")} ${props.entry.cidr}`} testID={`guard-entry-more:${props.entry.id}`} />} items={menu()} />
          </If>
        }
        testID={`guard-entry:${props.entry.id}`}
      />
    </SelectableRow>
  );
}
