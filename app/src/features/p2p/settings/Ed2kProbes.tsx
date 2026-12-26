// 两项现场检测：能否被公网回连（HighID / LowID），以及 Kad 网络是否可达。最坏约 30 秒。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t, translate } from "../../../i18n";
import type { Ed2kKadBootstrapSource, Ed2kKadNodeDto } from "../../../shared/protocol";
import {
  type Ed2kIdCheckChoice, ed2kIdCheckFailedText, ed2kIdCheckOutcome, ed2kIdCheckParams, ed2kKadBootstrapFailedText, ed2kKadBootstrapOutcome,
  ed2kKadBootstrapParams, kadNodeOriginKey, kadNodeStateKey,
} from "../../../shared/settings";
import { reasonOf, usePageHost, usePageState } from "../../../shell";
import { Banner, Button, Card, Field, Row, Section, SelectSheet } from "../../../ui";

const NODE_PAGE = 10;

type Outcome = { ok: true; summary: string; note: string | null } | { ok: false; message: string };

function OutcomeBanner(props: { outcome: Outcome; testID: string }): JSX.Element {
  const view = () => {
    const { outcome } = props;
    if (!outcome.ok) return { tone: "error" as const, title: outcome.message, message: undefined };
    return { tone: outcome.note === null ? ("success" as const) : ("info" as const), title: outcome.summary, message: outcome.note ?? undefined };
  };
  return (
    <View accessibilityLiveRegion="polite" testID={props.testID}>
      <Banner tone={view().tone} title={view().title} message={view().message} />
    </View>
  );
}

function HostPort(props: { host: string; port: string; onHost: (text: string) => void; onPort: (text: string) => void; disabled: boolean; id: string }): JSX.Element {
  return (
    <>
      <Field label={t("ed2kHostPlaceholder")} value={props.host} onChange={(text) => props.onHost(text)} kind="code" disabled={props.disabled} testID={`${props.id}-host`} />
      <Field label={t("ed2kPortPlaceholder")} value={props.port} onChange={(text) => props.onPort(text)} kind="number" maxLength={5} disabled={props.disabled} testID={`${props.id}-port`} />
    </>
  );
}

const TARGETS = (): { key: Ed2kIdCheckChoice; label: string }[] => [
  { key: "list", label: t("ed2kIdCheckTargetList") },
  { key: "session", label: t("ed2kIdCheckTargetSession") },
  { key: "server", label: t("ed2kIdCheckTargetServer") },
];

export function IdCheck(): JSX.Element {
  const host = usePageHost();
  const target = signal<Ed2kIdCheckChoice>("list");
  const server = signal("");
  const port = signal("");
  const choosing = signal(false);
  const busy = signal(false);
  const missing = signal(false);
  const outcome = usePageState<Outcome | null>("ed2k-id", () => null);

  const run = async () => {
    const chosen = untracked(target);
    const params = ed2kIdCheckParams(chosen, untracked(server), untracked(port));
    missing.set(params === null);
    if (params === null) return;
    busy.set(true);
    outcome.set(null);
    try {
      const result = ed2kIdCheckOutcome(translate, await host.rpc.daemon.ed2k.idCheck(params), chosen);
      outcome.set(result.ok ? { ok: true, summary: result.summary, note: result.hint } : result);
      Haptics.notification(result.ok ? "success" : "error");
    } catch (error) {
      outcome.set({ ok: false, message: ed2kIdCheckFailedText(translate, reasonOf(error, host.name())) });
      Haptics.notification("error");
    } finally {
      busy.set(false);
    }
  };

  return (
    <Section title={t("ed2kIdCheck")} description={t("setEd2kIdCheckDesc")} plain>
      <View class="gap-3">
        <Card>
          <Row title={t("appEd2kCheckWith")} value={TARGETS().find((option) => option.key === target())?.label} accessory="menu" readOnly={busy()} onPress={() => choosing.set(true)} testID="ed2k-id-target" />
        </Card>
        <If when={target() === "server"}>
          <HostPort id="ed2k-id" host={server()} port={port()} onHost={(text) => server.set(text)} onPort={(text) => port.set(text)} disabled={busy()} />
        </If>
        <If when={missing()}>
          <Banner tone="warning" title={t("ed2kIdCheckNeedServer")} />
        </If>
        <If when={outcome()}>{(result) => <OutcomeBanner outcome={result()} testID="ed2k-id-result" />}</If>
        <Button block variant="secondary" label={t("ed2kIdCheckRun")} busy={busy()} disabled={host.data.readonly()} onPress={() => void run()} testID="ed2k-id-run" />
      </View>
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("appEd2kCheckWith")}
        options={TARGETS()}
        selected={target()}
        onSelect={(key) => {
          target.set(key);
          missing.set(false);
        }}
      />
    </Section>
  );
}

interface KadResult {
  outcome: Outcome;
  nodes: readonly Ed2kKadNodeDto[];
}

export function KadBootstrap(): JSX.Element {
  const host = usePageHost();
  const source = signal<Ed2kKadBootstrapSource>("known");
  const server = signal("");
  const port = signal("");
  const url = signal("");
  const choosing = signal(false);
  const busy = signal(false);
  const missing = signal(false);
  const result = usePageState<KadResult | null>("ed2k-kad", () => null);
  const sources = (): { key: Ed2kKadBootstrapSource; label: string }[] => [
    { key: "known", label: t("ed2kKadBootstrapFromKnown", { n: host.settings.number("ed2k_nodes_dat_count") }) },
    { key: "url", label: t("ed2kKadBootstrapFromUrl") },
    { key: "node", label: t("ed2kKadBootstrapFromNode") },
  ];

  const run = async () => {
    const params = ed2kKadBootstrapParams(untracked(source), untracked(server), untracked(port), untracked(url));
    missing.set(params === null);
    if (params === null) return;
    busy.set(true);
    result.set(null);
    try {
      const answer = await host.rpc.daemon.ed2k.kadBootstrap(params);
      const outcome = ed2kKadBootstrapOutcome(translate, answer);
      result.set({
        outcome: outcome.ok ? { ok: true, summary: outcome.summary, note: outcome.noReply } : outcome,
        nodes: outcome.ok ? (answer.nodes ?? []) : [],
      });
      Haptics.notification(outcome.ok ? "success" : "error");
    } catch (error) {
      result.set({ outcome: { ok: false, message: ed2kKadBootstrapFailedText(translate, reasonOf(error, host.name())) }, nodes: [] });
      Haptics.notification("error");
    } finally {
      busy.set(false);
    }
  };

  return (
    <>
      <Section title={t("ed2kKadBootstrap")} description={t("ed2kKadBootstrapDesc")} plain>
        <View class="gap-3">
          <Card>
            <Row title={t("appEd2kKadSource")} value={sources().find((option) => option.key === source())?.label} accessory="menu" readOnly={busy()} onPress={() => choosing.set(true)} testID="ed2k-kad-source" />
          </Card>
          <If when={source() === "node"}>
            <HostPort id="ed2k-kad" host={server()} port={port()} onHost={(text) => server.set(text)} onPort={(text) => port.set(text)} disabled={busy()} />
          </If>
          <If when={source() === "url"}>
            <Field label={t("ed2kKadBootstrapFromUrl")} value={url()} onChange={(text) => url.set(text)} kind="url" placeholder={t("ed2kKadBootstrapUrlPlaceholder")} disabled={busy()} testID="ed2k-kad-url" />
          </If>
          <If when={missing()}>
            <Banner tone="warning" title={t("ed2kKadBootstrapNeedNode")} />
          </If>
          <If when={result()}>{(shown) => <OutcomeBanner outcome={shown().outcome} testID="ed2k-kad-result" />}</If>
          <Button block variant="secondary" label={t("ed2kKadBootstrapRun")} busy={busy()} disabled={host.data.readonly()} onPress={() => void run()} testID="ed2k-kad-run" />
        </View>
        <SelectSheet
          open={choosing()}
          onClose={() => choosing.set(false)}
          title={t("appEd2kKadSource")}
          options={sources()}
          selected={source()}
          onSelect={(key) => {
            source.set(key);
            missing.set(false);
          }}
        />
      </Section>
      <If when={(result()?.nodes.length ?? 0) > 0}>
        <NodeList nodes={result()?.nodes ?? []} />
      </If>
    </>
  );
}

function NodeList(props: { nodes: readonly Ed2kKadNodeDto[] }): JSX.Element {
  const shown = signal(NODE_PAGE);
  return (
    <Section title={t("appEd2kKadNodes")}>
      <Each of={props.nodes.slice(0, shown())} key={(node) => node.addr}>
        {(node) => <Row title={node().addr} description={`${translate(kadNodeStateKey(node().state))} · ${translate(kadNodeOriginKey(node().origin))}`} />}
      </Each>
      <If when={shown() < props.nodes.length}>
        <Row title={t("appEd2kMoreNodes", { n: props.nodes.length - shown() })} tone="primary" accessory="none" onPress={() => shown.set(props.nodes.length)} testID="ed2k-kad-more" />
      </If>
    </Section>
  );
}
