// 历史没有行时显示的内容：载入占位、第一次使用、筛选无结果。
import type { JSX } from "nsh";
import { cleanup, signal, View } from "nsh";
import { t } from "../../i18n";
import type { DownloadStatusFilter } from "../../shared/downloads";
import { router } from "../../shell";
import { daemon, downloads, hosts, session } from "../../store";
import { EmptyState, PAGE_MARGIN, Skeleton } from "../../ui";
import { conditions, statusLabel } from "./filters";

/** 比它快的载入不显示占位，免得一闪。 */
const SKELETON_DELAY_MS = 300;
const SKELETON_ROWS = [0.7, 0.5, 0.8, 0.6, 0.75, 0.55];

type Content = "loading" | "blank" | "first" | "filtered";

function contentOf(): Content {
  // 连不上而且没有上次的数据：原因与办法在横幅里。
  if (daemon() === null && session.phase() === "failed") return "blank";
  if (downloads.loading()) return "loading";
  const { status } = downloads.filters();
  if (conditions().length > 0) return "filtered";
  // 任务都在上面的传输面板里。
  if ((status === "all" || status === "incomplete") && downloads.panel().length > 0) return "blank";
  return downloads.count("all") === 0 ? "first" : "filtered";
}

export function EmptyHistory(): JSX.Element {
  return (
    <>
      <If when={contentOf() === "loading"}>
        <Loading />
      </If>
      <If when={contentOf() === "first"}>
        <FirstUse />
      </If>
      <If when={contentOf() === "filtered"}>
        <NoMatch />
      </If>
    </>
  );
}

function Loading(): JSX.Element {
  const late = signal(false);
  const timer = setTimeout(() => late.set(true), SKELETON_DELAY_MS);
  cleanup(() => clearTimeout(timer));
  return (
    <If when={late()}>
      <View class={`gap-6 pt-6 ${PAGE_MARGIN}`} testID="history-loading">
        <Each of={SKELETON_ROWS}>
          {(width) => (
            <View class="flex-row items-center gap-3">
              <Skeleton width={32} height={32} />
              <View class="min-w-0 flex-1 gap-2">
                <Skeleton width={`${width() * 100}%`} height={16} />
                <Skeleton width={`${width() * 60}%`} height={12} />
              </View>
            </View>
          )}
        </Each>
      </View>
    </If>
  );
}

function FirstUse(): JSX.Element {
  const paste = {
    label: t("mobileOrbPaste"),
    icon: "clipboard-paste" as const,
    onPress: () => router.present({ name: "newTask", paste: true }),
  };
  const addHost = {
    label: t("appAddComputer"),
    icon: "monitor" as const,
    onPress: () => router.present({ name: "addHost", purpose: "manage" }),
  };
  // 已经添加过其他主机就不再推荐。
  const alone = () => hosts.list().length <= 1;
  return (
    <EmptyState
      icon="download"
      title={t("emptyTitle")}
      message={t(alone() ? "appEmptyMessage" : "appEmptyMessageHost")}
      actions={alone() ? [paste, addHost] : [paste]}
    />
  );
}

const NONE: Partial<Record<DownloadStatusFilter, () => string>> = {
  incomplete: () => t("appNoneIncomplete"),
  completed: () => t("appNoneCompleted"),
  failed: () => t("appNoneFailed"),
  paused: () => t("appNonePaused"),
};

function NoMatch(): JSX.Element {
  const status = () => downloads.filters().status;
  const limited = () => conditions().length > 0;
  const title = () => (limited() ? undefined : NONE[status()]?.()) ?? t("mobileFilterEmptyTitle");
  /** 写出此刻的条件；只选了状态时标题已经说清。 */
  const message = () => {
    if (!limited()) return undefined;
    const labels = conditions().map(({ label }) => label);
    return (status() === "all" ? labels : [statusLabel(status()), ...labels]).join(" · ");
  };
  return (
    <EmptyState
      icon="list-filter"
      title={title()}
      message={message()}
      actions={[
        {
          label: limited() ? t("appClearFilters") : t("appShowAll"),
          onPress: () => downloads.clearFilters(),
        },
      ]}
    />
  );
}
