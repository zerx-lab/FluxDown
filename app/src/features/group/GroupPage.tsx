// 任务组：总进度、整组动作与成员列表。成员可能有数千个，列表只创建看得见的行。
import type { JSX } from "nsh";
import { computed, List, signal, View } from "nsh";
import { LOCAL_HOST_ID, native } from "../../bridge";
import { fmt, t } from "../../i18n";
import {
  activeComputed,
  HostBanner,
  HostTag,
  isAppFolder,
  offlineReason,
  router,
  toast,
  usePageActive,
  usePageState,
} from "../../shell";
import { daemonField, downloads, groupTaskIds, type GroupSummary, session } from "../../store";
import {
  type ActionEntry,
  Banner,
  Button,
  Chip,
  EmptyState,
  Page,
  PAGE_COLUMN,
  PAGE_MARGIN,
  usePageScroll,
} from "../../ui";
import { resumeGroup, retryGroup } from "../downloads/actions";
import { HeroCard, ProgressBlock } from "../task/HeroCard";
import {
  attempt,
  copyText,
  flowState,
  groupProgress,
  groupSpeed,
  groupState,
  hasUnknownSize,
  manualFailures,
  MEMBER_FILTERS,
  type MemberFilter,
  memberMatches,
} from "./actions";
import { deletingGroup, useLeaveGroup } from "./leave";
import { MemberRow } from "./MemberRow";

type Busy = "pause" | "resume" | "retry";

const FILTER_LABEL = { all: "appGroupAll", unfinished: "appGroupUnfinished", failed: "statusError" } as const;

export function GroupPage(props: { params: { groupId: string } }): JSX.Element {
  downloads.follow(usePageActive());
  const groupId = () => props.params.groupId;
  const leaving = useLeaveGroup(groupId);
  const group = () => daemonField("groups")?.find((item) => item.groupId === groupId());
  const summary = () => downloads.group(groupId());
  const busy = signal<Busy | null>(null);

  const run = async (kind: Busy, action: () => Promise<unknown>) => {
    if (busy() !== null) return;
    busy.set(kind);
    await attempt(action);
    busy.set(null);
  };
  const openFolder = async (path: string) => {
    try {
      await native.files.openFolder({ path });
    } catch {
      toast.show({ text: t("appGroupFolderFailed"), tone: "error" });
    }
  };

  const menu = (): readonly ActionEntry[] => {
    const current = group();
    if (current === undefined) return [];
    const entries: ActionEntry[] = [];
    if (session.hostId() === LOCAL_HOST_ID && current.saveDir !== "") {
      entries.push({ id: "folder", label: t("groupOpenFolder"), icon: "folder-open", onSelect: () => void openFolder(current.saveDir) });
    }
    if (current.saveDir !== "" && !isAppFolder(current.saveDir)) {
      entries.push({
        id: "dir",
        label: t("appGroupCopyDir"),
        detail: current.saveDir,
        icon: "copy",
        onSelect: () => void copyText(current.saveDir),
      });
    }
    if (current.sourceUrl !== "") {
      entries.push({ id: "source", label: t("groupCopySourceLink"), icon: "link", onSelect: () => void copyText(current.sourceUrl) });
    }
    if (entries.length > 0) entries.push("divider");
    entries.push({
      id: "delete",
      label: t("groupDelete"),
      icon: "trash-2",
      destructive: true,
      disabled: session.readonly(),
      detail: offlineReason(session.current())?.title,
      onSelect: () => router.present({ name: "deleteGroup", groupId: groupId() }),
    });
    return entries;
  };

  const running = () => (summary()?.downloading ?? 0) + (summary()?.pending ?? 0) > 0;
  const paused = () => (summary()?.paused ?? 0) > 0;

  return (
    <Page
      variant="pushed"
      title={t("appGroupTitle")}
      compactTitle={group()?.name || undefined}
      tag={<HostTag />}
      banner={<HostBanner />}
      scroll={false}
      actions={group() === undefined ? undefined : [{ id: "group-more", icon: "ellipsis", label: t("moreActions"), menu: menu() }]}
      footer={
        group() !== undefined && (running() || paused()) ? (
          <View class="flex-row gap-3">
            <If when={running()}>
              <View class="flex-1">
                <Button
                  block
                  variant="secondary"
                  icon="pause"
                  label={t("groupPauseAll")}
                  busy={busy() === "pause"}
                  disabled={session.readonly()}
                  onPress={() => void run("pause", () => session.rpc.daemon.group.pause({ groupId: groupId() }))}
                />
              </View>
            </If>
            <If when={paused()}>
              <View class="flex-1">
                <Button
                  block
                  icon="play"
                  label={t("groupResumeAll")}
                  busy={busy() === "resume"}
                  disabled={session.readonly()}
                  onPress={() => void run("resume", () => resumeGroup(groupId()))}
                />
              </View>
            </If>
          </View>
        ) : undefined
      }
    >
      <If when={group()} else={leaving() || deletingGroup(groupId()) ? undefined : <Gone />}>
        <Members
          groupId={groupId()}
          name={group()?.name ?? ""}
          summary={summary()}
          retrying={busy() === "retry"}
          onRetry={() => void run("retry", () => retryGroup(groupId()))}
        />
      </If>
    </Page>
  );
}

/** 组已删除，或数据还没到。 */
function Gone(): JSX.Element {
  return (
    <If when={daemonField("groups") !== undefined}>
      <EmptyState
        icon="layers"
        title={t("appGroupGone")}
        message={t("appGroupGoneMessage")}
        actions={[{ label: t("appGroupBack"), onPress: () => router.pop() }]}
      />
    </If>
  );
}

function Members(props: {
  groupId: string;
  name: string;
  summary: GroupSummary | undefined;
  retrying: boolean;
  onRetry: () => void;
}): JSX.Element {
  const chosen = usePageState<MemberFilter>("filter", () => "all");
  // 选中的一类清空后回到「全部」，不留一张空表。
  const filter = (): MemberFilter => (countOf(props.summary, chosen()) > 0 ? chosen() : "all");
  let last: readonly string[] = [];
  const members = activeComputed(() => {
    const ids = groupTaskIds(props.groupId);
    const wanted = filter();
    if (wanted === "all") return (last = ids);
    // 汇总变化时重新筛选；逐个订阅数千个任务代价太大。
    void props.summary;
    const { data } = session.current();
    const next = ids.filter((id) => memberMatches(data.peekTask(id)?.status ?? -1, wanted));
    if (next.length !== last.length || next.some((id, index) => id !== last[index])) last = next;
    return last;
  });
  const page = usePageScroll(members, (id) => id);
  return (
    <List
      {...page.list}
      class="flex-1"
      estimatedItemSize={76}
      testID="group-members"
      header={
        <>
          {page.header()}
          <View class={`gap-4 pb-2 pt-2 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
            <If when={props.summary}>
              {(summary) => (
                <Overview
                  groupId={props.groupId}
                  name={props.name}
                  summary={summary()}
                  retrying={props.retrying}
                  onRetry={() => props.onRetry()}
                />
              )}
            </If>
            <If when={countOf(props.summary, "unfinished") > 0 && countOf(props.summary, "unfinished") < (props.summary?.total ?? 0)}>
              <View class="flex-row flex-wrap gap-2">
                <Each of={MEMBER_FILTERS.filter((key) => countOf(props.summary, key) > 0)} key={(key) => key}>
                  {(key) => (
                    <Chip
                      label={t(FILTER_LABEL[key()])}
                      count={countOf(props.summary, key())}
                      selected={filter() === key()}
                      onPress={() => chosen.set(key())}
                    />
                  )}
                </Each>
              </View>
            </If>
          </View>
        </>
      }
      empty={<EmptyState icon="layers" title={t("groupDetailNoMembers")} />}
    >
      {(id, index) => <MemberRow taskId={id()} first={index() === 0} />}
    </List>
  );
}

function countOf(summary: GroupSummary | undefined, filter: MemberFilter): number {
  if (summary === undefined) return 0;
  if (filter === "all") return summary.total;
  return filter === "failed" ? summary.failed : summary.total - summary.completed;
}

function Overview(props: {
  groupId: string;
  name: string;
  summary: GroupSummary;
  retrying: boolean;
  onRetry: () => void;
}): JSX.Element {
  // 汇总变化时才重新扫描成员；逐个订阅数千个任务代价太大。
  const sizeKnown = computed(() => {
    void props.summary;
    return !hasUnknownSize(props.groupId);
  });
  const progress = () => groupProgress(props.summary, sizeKnown());
  const speed = () => groupSpeed(props.groupId);
  const left = () => props.summary.totalBytes - props.summary.downloaded;
  const amount = () => {
    const { downloaded, totalBytes } = props.summary;
    if (!sizeKnown()) return downloaded > 0 ? t("appGroupDownloaded", { size: fmt.bytes(downloaded) }) : "";
    if (totalBytes === 0) return "";
    return left() > 0 ? `${fmt.bytes(downloaded)} / ${fmt.bytes(totalBytes)}` : fmt.bytes(totalBytes);
  };
  // 汇总变化时重新数。
  const manual = computed(() => {
    void props.summary;
    return manualFailures(props.groupId);
  });
  return (
    <>
      <HeroCard
        name={props.name || t("appGroupTitle")}
        kind="directory"
        badge={props.summary.completed === props.summary.total ? "success" : undefined}
        status={t("appGroupCount", { total: props.summary.total, done: props.summary.completed })}
        testID="group"
      >
        <ProgressBlock
          id={`group-${props.groupId}`}
          metric={{ value: String(Math.floor(progress() * 100)), unit: "%" }}
          speed={speed() > 0 ? speed() : null}
          stale={session.readonly()}
          amount={amount()}
          etaSeconds={!session.readonly() && speed() > 0 && sizeKnown() && left() > 0 ? Math.floor(left() / speed()) : null}
          value={progress()}
          state={flowState({ state: groupState(props.summary) })}
          accessibilityLabel={props.name}
        />
      </HeroCard>
      <If when={props.summary.failed > 0}>
        <Banner
          tone="error"
          title={t("appGroupFailed", { n: props.summary.failed })}
          message={manual() > 0 ? t("appGroupFailedManual", { n: manual() }) : undefined}
          actions={
            manual() < props.summary.failed
              ? [
                  {
                    label: t("groupRetryFailed"),
                    icon: "rotate-cw",
                    busy: props.retrying,
                    disabled: session.readonly(),
                    onPress: () => props.onRetry(),
                  },
                ]
              : []
          }
        />
      </If>
    </>
  );
}
