// 任务详情「连接」：对端的客户端、速度与防吸血标记。主机按活跃度重排，这里保持位置不动。
import type { JSX } from "nsh";
import { List, signal, View } from "nsh";
import { t, translate } from "../../../i18n";
import {
  BT_STATUS_POLL_MS,
  btRouteLabel,
  isSeeding,
  mapPeerRows,
  MAX_PEER_ROWS,
  type PeerRow,
  peersEmptyKey,
  transportLabel,
} from "../../../shared/downloads";
import { peerFlagged } from "../../../shared/settings";
import type { BtStatusDto } from "../../../shared/protocol";
import { activeComputed } from "../../../shell";
import { session, task, taskView } from "../../../store";
import { EmptyState, Row, Section, StatusDot } from "../../../ui";
import { flagText } from "./guard";
import { stableOrder } from "./order";
import { PollStatus, Rates } from "./parts";
import { PeerSheet } from "./PeerSheet";
import { type Poll, usePoll } from "./poll";

export const useBtStatus = (taskId: () => string): Poll<BtStatusDto> =>
  usePoll(taskId, (id) => session.rpc.daemon.task.btStatus({ taskId: id }), BT_STATUS_POLL_MS);

export function PeersSection(props: { taskId: string }): JSX.Element {
  const poll = useBtStatus(() => props.taskId);
  const peers = activeComputed(() => new Map(mapPeerRows(poll.data()?.peers ?? []).rows.map((row) => [row.key, row])));
  let last: readonly string[] = [];
  const order = activeComputed(() => (last = stableOrder(last, [...peers().keys()])));
  const chosen = signal<PeerRow | null>(null);
  const open = signal(false);
  /** 打开期间跟随实况；对端离开后停在最后的数值。 */
  const shown = () => {
    const current = chosen();
    return current === null ? null : (peers().get(current.key) ?? current);
  };
  const empty = () => {
    const view = taskView(props.taskId);
    return translate(peersEmptyKey(view?.state ?? "paused", view !== undefined && isSeeding(view)));
  };
  const total = () => poll.data()?.peers.length ?? 0;
  const route = () => btRouteLabel(translate, task(props.taskId)?.autoRoute ?? "");
  return (
    <View class="gap-6 self-stretch">
      <PollStatus poll={poll} />
      <If when={route()}>
        {(text) => (
          <Section>
            <Row title={t("taskRoute")} description={text()} testID="bt-route" />
          </Section>
        )}
      </If>
      <If when={poll.data()}>
        {(status) => (
          <Section
            description={t("btPeersSummary", { ...status().peerCounts })}
            footer={total() > MAX_PEER_ROWS ? t("appPeerCapped", { n: MAX_PEER_ROWS, total: total() }) : undefined}
          >
            <List
              viewport="parent"
              each={order()}
              keyExtractor={(key) => key}
              estimatedItemSize={64}
              testID="bt-peers"
              empty={<EmptyState icon="users-round" title={empty()} />}
            >
              {(key, index) => (
                <PeerItem
                  peer={peers().get(key())}
                  first={index() === 0}
                  onPress={(peer) => {
                    chosen.set(peer);
                    open.set(true);
                  }}
                />
              )}
            </List>
          </Section>
        )}
      </If>
      <PeerSheet open={open()} onClose={() => open.set(false)} peer={shown()} />
    </View>
  );
}

function PeerItem(props: { peer: PeerRow | undefined; first: boolean; onPress: (peer: PeerRow) => void }): JSX.Element {
  return (
    <If when={props.peer}>
      {(peer) => {
        const flagged = () => peerFlagged(peer().guard);
        return (
          <Row
            title={peer().addr}
            description={[
              ...(flagged() ? [flagText(peer().guard)] : []),
              peer().client || t("appPeerUnknownClient"),
              transportLabel(peer().transport),
              ...(peer().country === "" ? [] : [peer().country]),
            ].join(" · ")}
            leading={
              <StatusDot
                status={
                  flagged()
                    ? peer().guard.action === "banned"
                      ? "error"
                      : "warning"
                    : peer().downBps + peer().upBps > 0
                      ? "active"
                      : "idle"
                }
              />
            }
            trailing={<Rates down={peer().downBps} up={peer().upBps} />}
            accessory="none"
            separator={!props.first}
            onPress={() => props.onPress(peer())}
          />
        );
      }}
    </If>
  );
}
