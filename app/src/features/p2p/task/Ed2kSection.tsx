// 任务详情「来源」（eD2K）：找源进展、同时连接数、来源列表、服务器与 Kad。
import type { JSX } from "nsh";
import { List, signal, View } from "nsh";
import { fmt, t, translate } from "../../../i18n";
import {
  BT_STATUS_POLL_MS,
  canChangeSegments,
  type Ed2kPeerRow,
  isFuture,
  kadPhaseKey,
  kadView,
  lastOkText,
  mapEd2kPeers,
  mapEd2kServers,
  MAX_PEER_ROWS,
  MAX_SOURCES_OPTIONS,
  nextAnnounceText,
  normalizeEd2kStatus,
  normalizeMaxSources,
  partsText,
  peerOriginKey,
  peerStateLabel,
  phaseKey,
  serverStatusKey,
} from "../../../shared/downloads";
import type { Ed2kStatusDto } from "../../../shared/protocol";
import { ed2kIdHintKey, ed2kIdKey } from "../../../shared/settings";
import { activeComputed, usePageState } from "../../../shell";
import { session, taskView } from "../../../store";
import { Disclosure, EmptyState, Row, Section, SelectSheet, StatusDot, type StatusTone } from "../../../ui";
import { attempt } from "../../group/actions";
import { stableOrder } from "./order";
import { CopyRow } from "../../devices/CopyRow";
import { PollStatus, Rates } from "./parts";
import { type Poll, usePoll } from "./poll";

const DOT: Record<Ed2kPeerRow["state"], StatusTone> = {
  transferring: "active",
  connected: "success",
  connecting: "busy",
  queued: "idle",
  known: "idle",
  cooldown: "idle",
  failed: "error",
  banned: "error",
};

export function Ed2kSection(props: { taskId: string }): JSX.Element {
  const poll = usePoll(
    () => props.taskId,
    async (taskId) => normalizeEd2kStatus(await session.rpc.daemon.task.ed2kStatus({ taskId })),
    BT_STATUS_POLL_MS,
  );
  return (
    <View class="gap-6 self-stretch">
      <PollStatus poll={poll} />
      <If when={poll.data()}>
        {(status) => (
          <>
            <Overview taskId={props.taskId} status={status()} poll={poll} />
            <Sources status={status()} now={poll.at()} />
            <NetworkDetails status={status()} now={poll.at()} />
          </>
        )}
      </If>
    </View>
  );
}

function Overview(props: { taskId: string; status: Ed2kStatusDto; poll: Poll<Ed2kStatusDto> }): JSX.Element {
  const open = signal(false);
  const editable = () => {
    const view = taskView(props.taskId);
    return view !== undefined && canChangeSegments(view);
  };
  const phase = () => {
    const text = translate(phaseKey(props.status.phase));
    const next = isFuture(props.status.nextSearchAt, props.poll.at())
      ? nextAnnounceText(translate, props.status.nextSearchAt, props.poll.at())
      : null;
    return next === null ? text : `${text} · ${t("ed2kNetNextSearch")} ${next}`;
  };
  const sourcesText = (segments: number) => (segments === 0 ? t("ed2kNetMaxSourcesAuto") : String(segments));
  const change = (segments: number) =>
    void attempt(() =>
      props.poll.mutate(
        (data) => ({ ...data, segments }),
        () => session.rpc.daemon.task.setSegments({ taskId: props.taskId, segments }),
      ),
    );
  return (
    <>
      <Section>
        <Row title={t("ed2kNetPhase")} description={phase()} />
        <If when={props.status.partsTotal > 0}>
          <Row title={t("ed2kNetParts")} value={`${props.status.partsDone} / ${props.status.partsTotal}`} />
        </If>
        <If when={editable()}>
          <Row
            title={t("ed2kNetMaxSources")}
            description={t("ed2kNetMaxSourcesDesc")}
            value={sourcesText(normalizeMaxSources(props.status.segments))}
            readOnly={session.readonly()}
            accessory="menu"
            onPress={() => open.set(true)}
          />
        </If>
        <If when={props.status.fileHash}>{(hash) => <CopyRow title={t("ed2kNetFileHash")} value={hash()} />}</If>
      </Section>
      <SelectSheet
        open={open()}
        onClose={() => open.set(false)}
        title={t("ed2kNetMaxSources")}
        options={MAX_SOURCES_OPTIONS.map((count) => ({ key: String(count), label: sourcesText(count) }))}
        selected={String(normalizeMaxSources(props.status.segments))}
        onSelect={(key) => change(Number(key))}
      />
    </>
  );
}

function Sources(props: { status: Ed2kStatusDto; now: number }): JSX.Element {
  const peers = activeComputed(() => new Map(mapEd2kPeers(props.status.peers).map((row) => [row.key, row])));
  let last: readonly string[] = [];
  const order = activeComputed(() => (last = stableOrder(last, [...peers().keys()])));
  return (
    <Section
      title={t("ed2kTabSources")}
      description={t("ed2kPeersSummary", { ...props.status.peerCounts })}
      footer={
        props.status.peers.length > MAX_PEER_ROWS
          ? t("appPeerCapped", { n: MAX_PEER_ROWS, total: props.status.peers.length })
          : undefined
      }
    >
      <List
        viewport="parent"
        each={order()}
        keyExtractor={(key) => key}
        estimatedItemSize={64}
        testID="ed2k-peers"
        empty={<EmptyState icon="users-round" title={t(props.status.phase === "idle" ? "ed2kIdleHint" : "ed2kPeersEmpty")} />}
      >
        {(key, index) => (
          <If when={peers().get(key())}>
            {(peer) => (
              <Row
                title={peer().addr || t("ed2kPeerLowId", { id: peer().lowId ?? "?" })}
                description={peerLine(peer(), props.status.partsTotal, props.now)}
                error={peer().state === "failed" ? peer().message || null : null}
                leading={<StatusDot status={DOT[peer().state] ?? "idle"} />}
                trailing={<Rates down={peer().downBps} />}
                separator={index() > 0}
              />
            )}
          </If>
        )}
      </List>
    </Section>
  );
}

function peerLine(peer: Ed2kPeerRow, partsTotal: number, now: number): string {
  const label = peerStateLabel(peer, now);
  const time = label.retryAt === undefined ? undefined : (nextAnnounceText(translate, label.retryAt, now) ?? "");
  return [
    translate(label.key, { ...label.params, ...(time === undefined ? {} : { time }) }),
    translate(peerOriginKey(peer.origin)),
    peer.client || peer.nickname,
    peer.parts === null ? "" : `${t("ed2kPeerParts")} ${partsText(peer.parts, partsTotal)}`,
    peer.downloaded > 0 ? fmt.bytes(peer.downloaded) : "",
  ]
    .filter((part) => part !== "")
    .join(" · ");
}

/** 找不到来源时才需要看，默认收起。 */
function NetworkDetails(props: { status: Ed2kStatusDto; now: number }): JSX.Element {
  const open = usePageState("ed2kNetworkOpen", () => false);
  const network = () => props.status.network;
  const servers = () => mapEd2kServers(props.status.servers);
  const idHint = () => ed2kIdHintKey(network().id);
  const kad = () => {
    const mode = kadView(network());
    if (mode === "off") return t("ed2kKadOff");
    if (mode === "noBootstrap") return t("ed2kKadNoBootstrap");
    const { phase, bootstrapNodes, responded, discovered, sources } = props.status.kad;
    return t("ed2kKadSummary", { phase: translate(kadPhaseKey(phase)), bootstrap: bootstrapNodes, responded, discovered, sources });
  };
  return (
    <Disclosure
      title={t("ed2kTabNetwork")}
      summary={translate(ed2kIdKey(network().id))}
      open={open()}
      onOpenChange={(next) => open.set(next)}
    >
      <View class="gap-6">
        <Section>
          <Row
            title={t("ed2kNetId")}
            value={translate(ed2kIdKey(network().id))}
            description={idHint() === null ? undefined : translate(idHint() ?? "")}
            error={network().error || null}
          />
          <If when={network().server}>{(server) => <Row title={t("ed2kNetServer")} value={server()} />}</If>
          <If when={network().listenPort}>{(port) => <Row title={t("ed2kNetListenPort")} value={String(port())} />}</If>
          <If when={network().externalIp}>{(address) => <Row title={t("ed2kNetExternalIp")} value={address()} />}</If>
          <Row title={t("ed2kNetKad")} description={kad()} />
        </Section>
        <Section
          title={t("ed2kNetServers")}
          description={t("ed2kServersSummary", { queried: servers().length, total: network().serverCount })}
        >
          <If when={servers().length > 0} else={<EmptyState icon="server" title={t("ed2kServersEmpty")} />}>
            <Each of={servers()} key={(server) => server.key}>
              {(server) => (
                <Row
                  title={server().addr}
                  description={[
                    server().connected ? t("ed2kServerConnected") : translate(serverStatusKey(server().status)),
                    ...(server().sources === null ? [] : [`${t("ed2kServerSources")} ${server().sources}`]),
                    ...(server().lastQueryAt > 0 ? [lastOkText(translate, server().lastQueryAt, props.now)] : []),
                  ].join(" · ")}
                  error={server().status === "notWorking" ? server().message || null : null}
                />
              )}
            </Each>
          </If>
        </Section>
      </View>
    </Disclosure>
  );
}
