// 下载标签的根页（DESIGN §4）。
import type { JSX } from "nsh";
import { effect, untracked } from "nsh";
import { fmt, t } from "../../i18n";
import { browserAvailable, HostBanner, HostTag, openInBrowser, router, selections, usePageActive } from "../../shell";
import { downloads, session, task, transfers } from "../../store";
import { type ActionEntry, Banner, Page } from "../../ui";
import { canPauseAll, canResumeAll, clearFinished, pauseAll, resumeAll } from "./actions";
import { statusBarShown } from "./filters";
import { HistoryList } from "./HistoryList";
import { useHold } from "./hold";
import { type Picks, usePicks } from "./picks";
import { SelectionBar } from "./SelectionBar";

export function DownloadsPage(): JSX.Element {
  downloads.follow(usePageActive());
  const picks = usePicks();
  const hold = useHold();

  // 用户隐藏了状态筛选条时没有办法改回来，一律显示全部。
  effect(() => {
    if (!statusBarShown() && downloads.filters().status !== "all") untracked(() => downloads.setFilters({ status: "all" }));
  });

  return (
    <Page
      title={t("mobileNavDownloads")}
      compactTitle={transfers().count > 0 ? `↓ ${fmt.speed(transfers().downloadBps)}` : undefined}
      tag={<HostTag />}
      banner={
        <>
          <HostBanner />
          <WaitingBanner />
        </>
      }
      actions={[
        ...(browserAvailable()
          ? [{ id: "open-browser", icon: "globe", label: t("appWebOpen"), onPress: () => openInBrowser() } as const]
          : []),
        { id: "open-search", icon: "search", label: t("mobileSearchTitle"), onPress: () => router.open({ name: "search" }) },
        { id: "open-more", icon: "ellipsis", label: t("moreActions"), menu: moreMenu(picks) },
      ]}
      selection={
        picks.active()
          ? {
              title: t("selectedCount", { n: picks.count() }),
              allSelected: picks.allSelected(),
              onSelectAll: picks.setAll,
              onDone: picks.stop,
            }
          : null
      }
      footer={picks.active() ? <SelectionBar picks={picks} /> : undefined}
      scroll={false}
    >
      <HistoryList picks={picks} hold={hold} />
    </Page>
  );
}

function moreMenu(picks: Picks): ActionEntry[] {
  const offline = session.readonly() ? { disabled: true, detail: t("appActionOffline") } : {};
  const entries: ActionEntry[] = [];
  if (downloads.count("all") > 0) {
    entries.push({ id: "select", label: t("selectTasks"), icon: "square-check", onSelect: picks.start }, "divider");
  }
  // 列表的计数含其他设备上的任务，用来省去扫表；命令只管这台主机自己的，还要看有没有它能处理的。
  // 传输面板上已经有「全部暂停」；只有在排队、没有传输时才放在这里。
  if (downloads.panel().length === 0 && downloads.count("incomplete") > downloads.count("paused") && canPauseAll()) {
    entries.push({ id: "pauseAll", label: t("pauseAll"), icon: "pause", ...offline, onSelect: () => void pauseAll() });
  }
  if (downloads.count("paused") > 0 && canResumeAll()) {
    entries.push({ id: "resumeAll", label: t("resumeAll"), icon: "play", ...offline, onSelect: () => void resumeAll() });
  }
  if (downloads.count("completed") > 0) {
    entries.push({ id: "clear", label: t("mobileClearFinishedTitle"), icon: "eraser", ...offline, onSelect: () => void clearFinished() });
  }
  entries.push({ id: "queues", label: t("manageQueueAction"), icon: "layers", onSelect: () => router.open({ name: "queues" }) });
  return entries;
}

/** 引擎在等用户选画质、文件等。划走选择面板之后，从这里找回来。 */
function WaitingBanner(): JSX.Element {
  const waiting = () => selections.waiting();
  const title = () => {
    const [only] = waiting();
    const name = waiting().length === 1 && only !== undefined ? task(only.taskId)?.fileName : "";
    return name ? t("appWaitingOne", { name }) : t("appWaitingMany", { n: waiting().length });
  };
  return (
    <If when={waiting().length > 0}>
      <Banner
        tone="info"
        title={title()}
        actions={[{ label: t("appWaitingAction"), onPress: () => selections.resume() }]}
      />
    </If>
  );
}
