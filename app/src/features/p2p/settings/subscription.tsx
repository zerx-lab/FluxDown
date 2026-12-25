// 订阅的条数、更新时间与「立即更新」。
import type { JSX } from "nsh";
import { signal } from "nsh";
import { Haptics } from "nsh/mobile";
import { fmt, t } from "../../../i18n";
import { classifyRefresh, listEntries, type RefreshStatus } from "../../../shared/settings";
import { type PageHost, reasonOf, usePageHost } from "../../../shell";
import { Row } from "../../../ui";

interface RefreshResult {
  success: boolean;
  error: string;
  updatedAt: number;
}

interface SubscriptionSpec {
  count: (host: PageHost) => number;
  /** Unix 秒；0 为从未更新。 */
  updatedKey: string;
  refresh: (host: PageHost) => Promise<RefreshResult>;
  status: (n: number) => string;
  updateNow: () => string;
}

const SPECS = {
  trackers: {
    count: (host) => listEntries("lines", host.settings.text("bt_tracker_sub_cache")).length,
    updatedKey: "bt_tracker_sub_updated_at",
    refresh: ({ rpc }) => rpc.daemon.bt.trackerSubscription.refresh(),
    status: (n) => t("btTrackerSubStatus", { n }),
    updateNow: () => t("btTrackerSubUpdateNow"),
  },
  servers: {
    count: (host) => listEntries("comma", host.settings.text("ed2k_server_sub_cache")).length,
    updatedKey: "ed2k_server_sub_updated_at",
    refresh: ({ rpc }) => rpc.daemon.ed2k.serverSubscription.refresh(),
    status: (n) => t("ed2kServerSubStatus", { n }),
    updateNow: () => t("ed2kServerSubUpdateNow"),
  },
  nodes: {
    count: (host) => host.settings.number("ed2k_nodes_dat_count"),
    updatedKey: "ed2k_nodes_dat_updated_at",
    refresh: ({ rpc }) => rpc.daemon.ed2k.nodesSubscription.refresh(),
    status: (n) => t("ed2kNodesSubStatus", { n }),
    updateNow: () => t("ed2kNodesSubUpdateNow"),
  },
} satisfies Record<string, SubscriptionSpec>;

export function SubscriptionRow(props: { kind: keyof typeof SPECS }): JSX.Element {
  const host = usePageHost();
  const spec = (): SubscriptionSpec => SPECS[props.kind];
  const busy = signal(false);
  const status = signal<RefreshStatus>({ kind: "ok" });
  const failure = signal<string | null>(null);
  // 结果比配置推送先到时，用它给出的时间。
  const fresh = signal(0);
  const updatedAt = () => Math.max(host.settings.number(spec().updatedKey), fresh());
  const time = () => (updatedAt() > 0 ? t("btTrackerSubUpdatedAt", { time: fmt.relative(updatedAt()) }) : t("btTrackerSubNeverUpdated"));
  const problem = () => {
    const current = status();
    if (failure() !== null) return failure();
    if (current.kind === "failed") return t("btTrackerSubUpdateFailed");
    return current.kind === "partial" ? t("subscriptionUpdatePartial", { error: current.detail }) : null;
  };
  const run = async () => {
    busy.set(true);
    failure.set(null);
    status.set({ kind: "ok" });
    try {
      const result = await spec().refresh(host);
      const outcome = classifyRefresh(result);
      status.set(outcome);
      if (outcome.kind !== "failed") fresh.set(result.updatedAt);
      // 全部失败时引擎也给出了每个地址的原因。
      if (outcome.kind === "failed" && result.error.trim() !== "") failure.set(`${t("btTrackerSubUpdateFailed")}: ${result.error.trim()}`);
      Haptics.notification(outcome.kind === "failed" ? "error" : "success");
    } catch (error) {
      failure.set(reasonOf(error, host.name()));
      Haptics.notification("error");
    } finally {
      busy.set(false);
    }
  };
  return (
    <Row
      title={spec().updateNow()}
      description={`${spec().status(spec().count(host))} · ${time()}`}
      icon="refresh-cw"
      accessory="none"
      busy={busy()}
      error={problem()}
      readOnly={host.data.readonly()}
      onPress={() => void run()}
      testID={`subscription-${props.kind}`}
    />
  );
}
