// 全局搜索：任务、设置、动作。输入框立即响应，匹配在停顿片刻后进行；回车执行第一项可用的结果。
import type { JSX } from "nsh";
import { batch, cleanup, computed, effect, List, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { fmt, language, t, translate } from "../../i18n";
import type { DownloadTaskView, RowKey } from "../../shared/downloads";
import { downloadStateLabel, matchesQuery } from "../../shared/downloads";
import {
  commandEntries,
  HostBanner,
  hostProblem,
  reasonOf,
  router,
  settingsPages,
  taskNotes,
  toast,
  usePageActive,
  usePageState,
} from "../../shell";
import { agentField, daemonField, downloads, hosts, recentSearches, session } from "../../store";
import { Button, EmptyState, FileIcon, IconButton, Page, PAGE_COLUMN, PAGE_MARGIN, SearchField, SectionHeader, Text, usePageScroll } from "../../ui";
import { settingPlace } from "../settings/place";
import { linkShown, nameOrLink } from "../task/name";
import { type CommandCandidate, commandCandidates, excerpt, rank, settingCandidates } from "./model";
import { ResultRow } from "./ResultRow";
import { type Entry, idleEntries, resultEntries, TASK_LIMIT } from "./results";

const PAUSE_MS = 80;
const REFRESH_MS = 1000;
const COMMON_ACTIONS = 6;

const as = <Kind extends Entry["kind"]>(entry: Entry, kind: Kind) =>
  entry.kind === kind ? (entry as Extract<Entry, { kind: Kind }>) : undefined;

export function SearchPage(props: { params: { query?: string } }): JSX.Element {
  const typed = usePageState("query", () => untracked(() => props.params.query ?? ""));
  /** 正在显示结果的那次输入。 */
  const query = signal(untracked(typed).trim());
  const expanded = usePageState("expanded", () => false);
  const tasks = signal<readonly RowKey[]>([]);
  const active = usePageActive();
  // 任务的匹配依赖它整理的数据；放在下面的 effect 之前。
  downloads.follow(active);
  let searched = "";
  const search = (narrow: boolean) => {
    const text = untracked(query);
    const shown = untracked(tasks);
    // 接着上次输入往下写、上次又列全了：只在那些结果里找，不再扫全部任务。
    const inside = narrow && searched !== "" && shown.length <= TASK_LIMIT && text.toLowerCase().includes(searched.toLowerCase());
    searched = text;
    let found: readonly RowKey[] = [];
    if (inside) {
      const wanted = text.toLowerCase();
      found = untracked(() =>
        shown.filter((key) => {
          const view = downloads.view(key);
          return view !== undefined && matchesQuery(view, wanted);
        }),
      );
    } else if (text !== "") {
      found = downloads.search(text, TASK_LIMIT + 1);
    }
    if (found.length !== shown.length || found.some((key, index) => key !== shown[index])) tasks.set(found);
  };
  let host = "";
  // 回到这一页或换了主机时重找；换查询词由 `apply` 当场找。
  effect(() => {
    if (!active()) return;
    const current = session.hostId();
    search(current === host);
    host = current;
  });
  // 传输期间任务表一直在变，隔一段时间才重找一次。
  let refresh: number | undefined;
  effect(() => {
    if (!active()) return;
    daemonField("tasks");
    agentField("remoteTasks");
    refresh ??= setTimeout(() => {
      refresh = undefined;
      search(false);
    }, REFRESH_MS);
  });

  const allSettings = computed(() => {
    language();
    return settingCandidates(settingsPages());
  });
  const allCommands = computed(() => {
    language();
    return commandCandidates(commandEntries());
  });
  const entries = computed<Entry[]>(() => {
    const text = query();
    if (text === "") {
      return idleEntries(recentSearches.list(), allCommands().filter((hit) => hit.reason === null).slice(0, COMMON_ACTIONS));
    }
    return resultEntries(
      { tasks: tasks(), settings: rank(allSettings(), text), commands: rank(allCommands(), text) },
      {
        host: hosts.name(session.hostId()),
        expanded: expanded(),
        loading: session.phase() === "connecting" || session.phase() === "syncing",
        unreached: session.current().data.hello() === null && hostProblem() !== null,
      },
    );
  });

  let timer: number | undefined;
  cleanup(() => {
    clearTimeout(timer);
    clearTimeout(refresh);
  });
  const apply = () => {
    clearTimeout(timer);
    const text = untracked(typed).trim();
    if (text === untracked(query)) return;
    batch(() => {
      query.set(text);
      expanded.set(false);
      // 不能交给 effect：它在事件处理结束后才运行，而回车马上就要打开第一项。
      if (untracked(active)) search(true);
    });
  };
  const type = (text: string) => {
    typed.set(text);
    clearTimeout(timer);
    if (text.trim() === "") apply();
    else timer = setTimeout(apply, PAUSE_MS);
  };

  const runCommand = async ({ entry }: CommandCandidate) => {
    try {
      await entry.run();
    } catch (error) {
      Haptics.notification("error");
      toast.show({ tone: "error", text: reasonOf(error) });
    }
  };
  /** 执行一项；说明、标题与不能用的项返回 false。 */
  const open = (entry: Entry): boolean => {
    switch (entry.kind) {
      case "task": {
        const view = downloads.view(entry.row);
        if (view === undefined) return false;
        router.push(
          view.source === "remote" ? { name: "device", target: `cloud:${view.toDevice}` } : { name: "task", taskId: view.taskId },
        );
        break;
      }
      case "setting":
        if (entry.hit.opens === null) return false;
        router.push({ name: "settings", ...entry.hit.opens });
        break;
      case "command":
        if (entry.hit.reason !== null) return false;
        void runCommand(entry.hit);
        break;
      default:
        return false;
    }
    recentSearches.add(untracked(query));
    return true;
  };
  /** 回车打开第一个能用的结果；要改去别的页时，留给用户看过说明再点。 */
  const submit = () => {
    apply();
    if (untracked(query) === "") return;
    untracked(entries).some((entry) => !(entry.kind === "setting" && entry.hit.reason !== null) && open(entry));
  };

  return (
    <Page
      title={t("mobileSearchTitle")}
      variant="pushed"
      scroll={false}
      padded={false}
      pinned={
        <SearchField
          value={typed()}
          onChange={type}
          placeholder={t("appSearchPlaceholder")}
          autoFocus={untracked(typed) === ""}
          onSubmit={submit}
          testID="search-input"
        />
      }
    >
      <Results
        entries={entries()}
        query={query()}
        onOpen={open}
        onExpand={() => expanded.set(true)}
        onRecent={(text) => {
          typed.set(text);
          apply();
        }}
      />
    </Page>
  );
}

function Results(props: {
  entries: readonly Entry[];
  query: string;
  onOpen: (entry: Entry) => boolean;
  onExpand: () => void;
  onRecent: (text: string) => void;
}): JSX.Element {
  const page = usePageScroll(() => props.entries, (entry) => entry.key);
  return (
    <List
      {...page.list}
      class="min-h-0 flex-1"
      estimatedItemSize={56}
      keyboardDismissMode="on-drag"
      keyboardShouldPersistTaps="handled"
      testID="search-results"
      empty={
        <If when={props.query !== ""}>
          <EmptyState icon="search" title={t("appSearchNoResults", { query: props.query })} message={t("appSearchNoResultsTip")} />
        </If>
      }
    >
      {(entry) => (
        <>
          <If when={as(entry(), "header")}>
            {(header) => (
              <View class={`pb-1 pt-4 ${PAGE_COLUMN}`}>
                <SectionHeader
                  title={header().title}
                  action={header().clearable ? { label: t("backdropImageClear"), onPress: () => recentSearches.clear() } : undefined}
                />
              </View>
            )}
          </If>
          <If when={as(entry(), "task")}>
            {(task) => <TaskResult row={task().row} query={props.query} onPress={() => props.onOpen(task())} />}
          </If>
          <If when={as(entry(), "setting")}>
            {(setting) => (
              <ResultRow
                title={setting().hit.title}
                query={props.query}
                icon={setting().hit.page.icon}
                detail={settingPath(setting())}
                reason={setting().hit.reason}
                disabled={setting().hit.opens === null}
                onPress={() => props.onOpen(setting())}
                testID={setting().key}
              />
            )}
          </If>
          <If when={as(entry(), "command")}>
            {(command) => (
              <ResultRow
                title={command().hit.title}
                query={props.query}
                icon={command().hit.entry.icon}
                reason={command().hit.reason}
                disabled={command().hit.reason !== null}
                onPress={() => props.onOpen(command())}
                testID={command().key}
              />
            )}
          </If>
          <If when={as(entry(), "recent")}>
            {(recent) => (
              <ResultRow
                title={recent().text}
                query=""
                icon="history"
                onPress={() => props.onRecent(recent().text)}
                trailing={
                  <IconButton
                    icon="x"
                    tone="muted"
                    label={t("appSearchForget", { query: recent().text })}
                    onPress={() => recentSearches.remove(recent().text)}
                  />
                }
                testID={recent().key}
              />
            )}
          </If>
          <If when={as(entry(), "more")}>
            {(more) => (
              <View class={`items-start ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
                <Button variant="ghost" size="sm" label={t("mobileSearchShowAllTasks", { n: more().count })} onPress={() => props.onExpand()} testID="search-more" />
              </View>
            )}
          </If>
          <If when={as(entry(), "unreached")}>
            <View class={`pt-2 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
              <HostBanner />
            </View>
          </If>
          <If when={as(entry(), "note")}>
            {(note) => (
              <View class={`py-3 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
                <Text variant="meta" tone="muted">
                  {note().text}
                </Text>
              </View>
            )}
          </If>
        </>
      )}
    </List>
  );
}

/** 条目的位置；没有显示的条目先写要先改哪一项。 */
function settingPath({ hit }: Extract<Entry, { kind: "setting" }>): string {
  const place = settingPlace(hit.page, hit.focus !== undefined).replace("\n", " · ");
  return hit.note === undefined ? place : `${hit.note} · ${place}`;
}

function TaskResult(props: { row: RowKey; query: string; onPress: () => void }): JSX.Element {
  const view = () => downloads.view(props.row);
  return (
    <If when={view()}>
      {(current) => {
        const name = () => nameOrLink(current().name, current().url);
        const elsewhere = () => matchOutsideName(current(), name(), props.query);
        return (
          <ResultRow
            title={name()}
            query={props.query}
            leading={<FileIcon name={name()} kind={current().kind} size={24} />}
            detail={elsewhere() ?? stateText(current())}
            detailHit={elsewhere() !== undefined}
            onPress={() => props.onPress()}
            testID={`task:${props.row}`}
          />
        );
      }}
    </If>
  );
}

function stateText(view: DownloadTaskView): string {
  const parts = [downloadStateLabel(translate, view)];
  if (view.sizeBytes > 0) parts.push(fmt.bytes(view.sizeBytes));
  if (view.dto !== undefined) parts.push(...taskNotes(view.dto));
  return parts.join(" · ");
}

/** 名称里没有命中时，说明是在标签还是链接里找到的。 */
function matchOutsideName(view: DownloadTaskView, name: string, query: string): string | undefined {
  const wanted = query.toLowerCase();
  if (wanted === "" || name.toLowerCase().includes(wanted)) return undefined;
  const tag = view.dto?.properties?.tags?.find((text) => text.toLowerCase().includes(wanted));
  if (tag !== undefined) return t("appSearchTagMatch", { text: tag });
  if (!linkShown(view.url) || !view.url.toLowerCase().includes(wanted)) return undefined;
  return t("appSearchLinkMatch", { text: excerpt(view.url, query) });
}
