// 陈列：历史列表。一万行、吸顶分组、滑动、长按菜单与多选，下载页照这个结构搭。
import type { JSX } from "nsh";
import { computed, List, signal, View } from "nsh";
import {
  type ActionEntry,
  Button,
  Chip,
  ContextMenu,
  FileIcon,
  HostPill,
  IconButton,
  type IconName,
  Page,
  Row,
  SectionHeader,
  SelectableRow,
  SwipeRow,
  Text,
  Toolbar,
  usePageScroll,
} from "../index";
import { showToast } from "./sample";

interface HistoryItem {
  key: string;
  name: string;
  detail: string;
  state: "done" | "paused" | "failed";
}

type Entry = { key: string; title: string; count: number } | { key: string; item: HistoryItem; first: boolean };

const NAMES = [
  "ubuntu-26.04-desktop-arm64.iso",
  "2026 年第四季度运营数据与原始日志备份（完整版，含附件）.tar.zst",
  "预告片 4K HDR.mkv",
  "README",
  "发布说明.pdf",
  "main.rs",
];
const GROUPS = [
  { title: "今天", size: 6 },
  { title: "昨天", size: 14 },
  { title: "本周", size: 80 },
  { title: "更早", size: 9900 },
];

function buildEntries(): Entry[] {
  const entries: Entry[] = [];
  let index = 0;
  for (const group of GROUPS) {
    entries.push({ key: group.title, title: group.title, count: group.size });
    for (let at = 0; at < group.size; at += 1) {
      const state = index % 7 === 3 ? "failed" : index % 5 === 1 ? "paused" : "done";
      const detail = state === "failed" ? "服务器拒绝了请求（403）" : state === "paused" ? "已暂停 · 1.1 / 4.6 GB" : "4.6 GB · ubuntu.com · 14:20";
      entries.push({ key: `task-${index}`, first: at === 0, item: { key: `task-${index}`, name: NAMES[index % NAMES.length], detail, state } });
      index += 1;
    }
  }
  return entries;
}

const ACTIONS: Record<HistoryItem["state"], { icon: IconName; label: string }> = {
  done: { icon: "external-link", label: "打开" },
  paused: { icon: "play", label: "继续" },
  failed: { icon: "rotate-cw", label: "重试" },
};

export interface HistoryPageProps {
  /** 双栏里的当前项。 */
  current: string | null;
  onOpen: (name: string) => void;
  /** 放在 `SplitPane` 里。 */
  embedded?: boolean;
  onSelecting: (selecting: boolean) => void;
}

export function HistoryPage(props: HistoryPageProps): JSX.Element {
  const entries = signal<readonly Entry[]>(buildEntries());
  const picked = signal<ReadonlySet<string> | null>(null);
  const total = computed(() => entries().reduce((count, entry) => count + ("item" in entry ? 1 : 0), 0));
  const setPicked = (next: ReadonlySet<string> | null) => {
    picked.set(next);
    props.onSelecting(next !== null);
  };
  const pick = (key: string, on: boolean) => {
    const next = new Set(picked());
    if (on) next.add(key);
    else next.delete(key);
    setPicked(next);
  };
  const remove = (keys: ReadonlySet<string>) => {
    entries.update((all) => all.filter((entry) => !keys.has(entry.key)));
    showToast({ text: `已删除 ${keys.size} 个任务` });
  };

  return (
    <Page
      title="下载"
      compactTitle="↓ 12.4 MB/s"
      tag={<HostPill name="此手机" status="success" onPress={() => {}} />}
      actions={[
        { id: "history-search", icon: "search", label: "搜索" },
        { id: "history-more", icon: "ellipsis", label: "更多" },
      ]}
      selection={
        picked() && {
          title: `已选 ${picked()?.size ?? 0} 项`,
          allSelected: picked()?.size === total(),
          onDone: () => setPicked(null),
          onSelectAll: (all) => setPicked(new Set(all ? entries().flatMap((entry) => ("item" in entry ? [entry.key] : [])) : [])),
        }
      }
      footer={
        picked() ? (
          <Toolbar>
            <IconButton icon="play" label="继续" />
            <IconButton icon="pause" label="暂停" />
            <IconButton icon="folder-input" label="移动到队列" />
            <IconButton
              icon="trash-2"
              tone="destructive"
              label="删除"
              disabled={picked()?.size === 0}
              onPress={() => {
                remove(picked() ?? new Set());
                setPicked(null);
              }}
            />
          </Toolbar>
        ) : undefined
      }
      scroll={false}
      dock
      embedded={props.embedded}
    >
      <HistoryList
        entries={entries()}
        picked={picked()}
        current={props.current}
        onOpen={props.onOpen}
        onPick={pick}
        onRemove={(key) => remove(new Set([key]))}
      />
    </Page>
  );
}

function HistoryList(props: {
  entries: readonly Entry[];
  picked: ReadonlySet<string> | null;
  current: string | null;
  onOpen: (name: string) => void;
  onPick: (key: string, on: boolean) => void;
  onRemove: (key: string) => void;
}): JSX.Element {
  const page = usePageScroll(() => props.entries, (entry) => entry.key);
  const headers = computed(() => props.entries.flatMap((entry, index) => ("item" in entry ? [] : [index])));
  const itemEntry = (entry: Entry) => ("item" in entry ? entry : undefined);
  const groupEntry = (entry: Entry) => ("item" in entry ? undefined : entry);
  return (
    <List
      {...page.list}
      class="flex-1"
      estimatedItemSize={72}
      stickyHeaderIndices={headers()}
      testID="history"
      header={
        <>
          {page.header()}
          <View class="flex-row gap-2 px-4 pb-1 pt-4 @[600px]:px-6">
            <Chip label="全部" selected />
            <Chip label="失败" count={1428} />
            <Chip label="筛选" icon="sliders-horizontal" />
          </View>
        </>
      }
    >
      {(entry) => (
        <If when={itemEntry(entry())} else={<GroupHeader entry={groupEntry(entry())} />}>
          {(row) => (
            <HistoryRow
              item={row().item}
              first={row().first}
              selecting={props.picked !== null}
              selected={props.picked?.has(row().key) ?? false}
              current={props.current === row().item.name}
              onOpen={() => props.onOpen(row().item.name)}
              onPick={(on) => props.onPick(row().key, on)}
              onRemove={() => props.onRemove(row().key)}
            />
          )}
        </If>
      )}
    </List>
  );
}

function GroupHeader(props: { entry: { title: string; count: number } | undefined }): JSX.Element {
  return <SectionHeader title={props.entry?.title ?? ""} detail={String(props.entry?.count ?? "")} />;
}

function HistoryRow(props: {
  item: HistoryItem;
  first: boolean;
  selecting: boolean;
  selected: boolean;
  current: boolean;
  onOpen: () => void;
  onPick: (selected: boolean) => void;
  onRemove: () => void;
}): JSX.Element {
  const action = () => ACTIONS[props.item.state];
  const run = () => showToast({ text: `${action().label} ${props.item.name}` });
  const remove = { label: "删除", onTrigger: () => props.onRemove() };
  const menu = (): readonly ActionEntry[] => [
    { id: "select", label: "选择", icon: "square-check", onSelect: () => props.onPick(true) },
    "divider",
    { id: "run", label: action().label, icon: action().icon, onSelect: run },
    { id: "copy", label: "复制链接", icon: "copy", onSelect: () => showToast({ text: "已复制链接" }) },
    "divider",
    { id: "delete", label: "删除", icon: "trash-2", destructive: true, onSelect: () => props.onRemove() },
  ];
  return (
    <SelectableRow
      selecting={props.selecting}
      selected={props.selected}
      onSelect={(on) => props.onPick(on)}
      accessibilityLabel={`${props.item.name}, ${props.item.detail}`}
      margin="page"
    >
      <SwipeRow
        id={props.item.key}
        disabled={props.selecting}
        leading={props.item.state === "done" ? undefined : { ...action(), onTrigger: run }}
        trailing={{ ...remove, icon: "trash-2", tone: "destructive" }}
      >
        <ContextMenu title={props.item.name} items={menu()} disabled={props.selecting}>
          <Row
            title={props.item.name}
            titleLines={2}
            description={props.item.state === "failed" ? undefined : props.item.detail}
            error={props.item.state === "failed" ? props.item.detail : null}
            leading={<FileIcon name={props.item.name} />}
            margin="page"
            control={<IconButton icon={action().icon} label={`${action().label} ${props.item.name}`} tone="primary" onPress={run} />}
            onPress={() => props.onOpen()}
            actions={props.item.state === "done" ? [remove] : [{ label: action().label, onTrigger: run }, remove]}
            accessory="none"
            selected={props.current}
            separator={!props.first}
          />
        </ContextMenu>
      </SwipeRow>
    </SelectableRow>
  );
}

/** 推入的详情页：返回、单行标题、固定的底部操作。 */
export function DetailPage(props: { name: string; onBack?: () => void; embedded?: boolean }): JSX.Element {
  return (
    <Page
      variant="pushed"
      title={props.name}
      onBack={props.onBack}
      embedded={props.embedded}
      actions={[{ id: "detail-more", icon: "ellipsis", label: "更多" }]}
      footer={<Button block label="打开" icon="external-link" onPress={() => showToast({ text: `打开 ${props.name}` })} />}
    >
      <Text variant="heading">{props.name}</Text>
      <Text tone="muted">这一页用来看二级页的标题栏与底部操作区。</Text>
      <View class="gap-3">
        <Each of={Array.from({ length: 24 }, (_, index) => `第 ${index + 1} 行`)}>{(line) => <Text>{line()}</Text>}</Each>
      </View>
    </Page>
  );
}
