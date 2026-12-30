// 任务详情「Tracker」：只读显示这个任务的 Tracker、DHT 与 HTTP 源。列表在主机设置里改，因为它对全部任务生效。
import type { JSX } from "nsh";
import { computed, List, signal, View } from "nsh";
import { fmt, t, translate } from "../../../i18n";
import {
  btTaskRunning,
  countText,
  dhtNodesText,
  dhtRow,
  lastOkText,
  mapTrackerRows,
  nextAnnounceText,
  showNoneWorking,
  TRACKER_FILTERS,
  trackerCounts,
  type TrackerFilter,
  type TrackerRow,
  trackerStatusKey,
  trackerView,
  webSeedStateKey,
} from "../../../shared/downloads";
import type { BtStatusDto, BtTrackerStatus } from "../../../shared/protocol";
import { router, settingsPage, toast } from "../../../shell";
import { hosts, session, taskView } from "../../../store";
import { Banner, Button, Chip, EmptyState, Row, Section, Sheet, StatusDot, type StatusTone } from "../../../ui";
import { CopyRow } from "../../devices/CopyRow";
import { attempt } from "../../group/actions";
import { PollStatus } from "./parts";
import { useBtStatus } from "./PeersSection";

/** 与 PageSettingsServices 约定：设置页 id 与要定位的条目。 */
const SETTINGS_PAGE = "btPeers";
const SETTINGS_FOCUS = "bt_custom_trackers";

const DOT: Record<BtTrackerStatus, StatusTone> = {
  working: "success",
  updating: "busy",
  notWorking: "error",
  notContacted: "idle",
  unknown: "idle",
};

const statusText = (status: BtTrackerStatus): string => translate(trackerStatusKey(status));

export function TrackersSection(props: { taskId: string }): JSX.Element {
  const poll = useBtStatus(() => props.taskId);
  const busy = signal(false);
  const running = () => {
    const view = taskView(props.taskId);
    return view !== undefined && btTaskRunning(view);
  };
  const reannounce = async () => {
    busy.set(true);
    if (await attempt(() => session.rpc.daemon.task.reannounce({ taskId: props.taskId }))) {
      toast.show({ text: t("btReannounceDone") });
      poll.refresh();
    }
    busy.set(false);
  };
  return (
    <View class="gap-6 self-stretch">
      <PollStatus poll={poll} />
      <If when={poll.data()}>
        {(status) => (
          <>
            <If when={showNoneWorking(status().trackers)}>
              <Banner tone="warning" title={t("btTrackersNoneWorking")} />
            </If>
            <Trackers status={status()} now={poll.at()} />
            <Dht status={status()} />
            <WebSeeds status={status()} />
            <If when={running()}>
              <Button
                block
                variant="secondary"
                icon="refresh-cw"
                label={t("btReannounce")}
                busy={busy()}
                disabled={session.readonly()}
                onPress={() => void reannounce()}
              />
            </If>
          </>
        )}
      </If>
      <If when={settingsPage(SETTINGS_PAGE) !== undefined}>
        <Section>
          <Row
            title={t("appPeerCustomTrackers")}
            description={t("appPeerCustomTrackersScope", { host: hosts.name(session.hostId()) })}
            onPress={() => router.push({ name: "settings", page: SETTINGS_PAGE, focus: SETTINGS_FOCUS })}
          />
        </Section>
      </If>
    </View>
  );
}

function Trackers(props: { status: BtStatusDto; now: number }): JSX.Element {
  const wanted = signal<TrackerFilter>("all");
  const chosen = signal<TrackerRow | null>(null);
  const open = signal(false);
  const rows = computed(() => mapTrackerRows(props.status.trackers));
  const counts = computed(() => trackerCounts(rows()));
  const filter = (): TrackerFilter => (counts()[wanted()] > 0 ? wanted() : "all");
  const filters = () => TRACKER_FILTERS.filter((key) => counts()[key] > 0);
  const shown = computed(() => {
    const all = rows();
    return trackerView(all, filter(), null).flatMap((index) => all[index] ?? []);
  });
  const line = (row: TrackerRow) =>
    [
      statusText(row.status),
      ...(row.peers === null ? [] : [`${t("btTrackerPeers")} ${row.peers}`]),
      ...[nextAnnounceText(translate, row.nextAnnounceAt, props.now)].flatMap((text) =>
        text === null ? [] : [`${t("btTrackerNextAnnounce")} ${text}`],
      ),
    ].join(" · ");
  const current = () => {
    const row = chosen();
    return row === null ? null : (rows().find((item) => item.key === row.key) ?? row);
  };
  return (
    <>
      {/* 只有一种状态时筛选没有意义。 */}
      <If when={filters().length > 2}>
        <View class="flex-row flex-wrap gap-2">
          <Each of={filters()} key={(key) => key}>
            {(key) => (
              <Chip
                label={key() === "all" ? t("btTrackerFilterAll") : statusText(key() as BtTrackerStatus)}
                count={counts()[key()]}
                selected={filter() === key()}
                onPress={() => wanted.set(key())}
              />
            )}
          </Each>
        </View>
      </If>
      <Section title={t("btTrackerCount", { n: rows().length })}>
        <List
          viewport="parent"
          each={shown()}
          keyExtractor={(row) => row.key}
          estimatedItemSize={64}
          testID="bt-trackers"
          empty={<EmptyState icon="radio-tower" title={t("btTrackersEmpty")} />}
        >
          {(row, index) => (
            <Row
              title={row().url}
              description={line(row())}
              error={row().status === "notWorking" ? row().message || null : null}
              leading={<StatusDot status={DOT[row().status] ?? "idle"} />}
              accessory="none"
              separator={index() > 0}
              onPress={() => {
                chosen.set(row());
                open.set(true);
              }}
            />
          )}
        </List>
      </Section>
      <Sheet
        open={open()}
        onClose={() => open.set(false)}
        title={t("btTabTrackers")}
        description={current() === null ? undefined : statusText(current()?.status ?? "unknown")}
      >
        <If when={current()}>
          {(row) => (
            <Section>
              <CopyRow title={t("btTrackerUrl")} value={row().url} />
              <If when={row().detail}>{(detail) => <CopyRow title={t("btTrackerMessage")} value={detail()} />}</If>
              <Row title={t("btTrackerLastOk")} value={lastOkText(translate, row().lastOkAt, props.now)} />
              <Row title={t("btTrackerNextAnnounce")} value={nextAnnounceText(translate, row().nextAnnounceAt, props.now) ?? "—"} />
              <Row title={t("btTrackerSeeders")} value={countText(row().seeders)} />
              <Row title={t("btTrackerLeechers")} value={countText(row().leechers)} />
              <Row title={t("btTrackerDownloaded")} value={countText(row().downloaded)} />
              <Row title={t("btTrackerTier")} value={String(row().tier)} />
              <Row
                title={t(row().source === "torrent" ? "btTrackerSourceTorrent" : "btTrackerSourceSession")}
                description={t(row().source === "torrent" ? "btTrackerSourceTorrentHint" : "btTrackerSourceSessionHint")}
              />
            </Section>
          )}
        </If>
      </Sheet>
    </>
  );
}

function Dht(props: { status: BtStatusDto }): JSX.Element {
  const row = () => dhtRow(props.status);
  const value = () => {
    const { nodes, label } = row();
    if (nodes === null) return translate(label);
    const text = dhtNodesText(nodes);
    return translate(text.key, text.args);
  };
  return (
    <Section footer={row().hint === null ? undefined : translate(row().hint ?? "")}>
      <Row title={t("btTrackerDht")} value={value()} leading={<StatusDot status={DOT[row().tone]} />} />
    </Section>
  );
}

function WebSeeds(props: { status: BtStatusDto }): JSX.Element {
  const seeds = () => props.status.webSeeds ?? [];
  const stateText = (state: string) => {
    const key = webSeedStateKey(state);
    return key === null ? state : translate(key);
  };
  return (
    <If when={seeds().length > 0}>
      <Section title={t("btWebSeedsSection")}>
        <Each of={seeds()} key={(seed) => seed.url}>
          {(seed) => (
            <Row
              title={seed().url}
              description={[stateText(seed().state), ...(seed().downloaded ? [fmt.bytes(seed().downloaded ?? 0)] : [])].join(" · ")}
              error={seed().message || null}
            />
          )}
        </Each>
      </Section>
    </If>
  );
}
