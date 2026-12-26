// 一个对端：流量、防吸血判定、证据与处置。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { fmt, t } from "../../../i18n";
import { type PeerRow, transportLabel } from "../../../shared/downloads";
import { type PeerGuardCommand } from "../../../shared/settings";
import { reasonOf } from "../../../shell";
import { hosts, session } from "../../../store";
import { Banner, Disclosure, Row, Section, Sheet, Spinner, Text } from "../../../ui";
import { actionText, banClient, enumText, type Evidence, loadEvidence, runCommand } from "./guard";
import { CopyRow } from "./parts";

const COMMANDS = [
  { id: "ban1h", label: "btGuardPeerBan1h", command: { kind: "ban", duration: "1h" } },
  { id: "ban1d", label: "btGuardPeerBan1d", command: { kind: "ban", duration: "1d" } },
  { id: "ban7d", label: "btGuardPeerBan7d", command: { kind: "ban", duration: "7d" } },
  { id: "forever", label: "btGuardPeerBanForever", command: { kind: "ban", duration: "forever" } },
  { id: "throttle", label: "btGuardPeerThrottle", command: { kind: "throttle" } },
  { id: "allow", label: "btGuardPeerAllow", command: { kind: "allow" } },
] as const satisfies readonly { id: string; label: string; command: PeerGuardCommand }[];

export function PeerSheet(props: { open: boolean; onClose: () => void; peer: PeerRow | null }): JSX.Element {
  const busy = signal<string | null>(null);
  const run = async (id: string, action: () => Promise<boolean>) => {
    if (busy() !== null) return;
    busy.set(id);
    const done = await action();
    busy.set(null);
    if (done) props.onClose();
  };
  return (
    <Sheet
      open={props.open}
      onClose={() => props.onClose()}
      title={props.peer?.addr ?? t("btTabPeers")}
      description={
        props.peer === null ? undefined : `${props.peer.client || t("appPeerUnknownClient")} · ${transportLabel(props.peer.transport)}`
      }
      testID="bt-peer"
    >
      <If when={props.peer}>
        {(peer) => (
          <View class="gap-6">
            <Section>
              <Row title={t("btPeerDownloaded")} value={traffic(peer().downloaded, peer().downBps)} />
              <Row title={t("btPeerUploaded")} value={traffic(peer().uploaded, peer().upBps)} />
              <CopyRow title={t("btPeerAddr")} value={peer().addr} />
            </Section>
            <If
              when={peer().guard.ipGroup}
              else={
                <Text variant="meta" tone="muted">
                  {t("appPeerGuardOff")}
                </Text>
              }
            >
              {(group) => (
                <>
                  <Section title={t("btGuardEvidenceSummary")}>
                    <Row title={t("btGuardPeerAction")} value={actionText(peer().guard)} />
                    <Row title={t("btGuardPeerSuspicion")} value={enumText("btGuardSuspicion", peer().guard.suspicion)} />
                    <If when={peer().guard.rules.length > 0}>
                      <Row
                        title={t("btGuardPeerRules")}
                        description={peer()
                          .guard.rules.map((rule) => enumText("btGuardRule", rule))
                          .join(" · ")}
                      />
                    </If>
                    <Row title={t("btGuardPeerGroup")} value={group()} />
                    <Row title={t("btGuardPeerUploaded")} value={fmt.bytes(peer().guard.groupDeliveredBytes)} />
                  </Section>
                  <EvidenceList group={group()} />
                  <Section title={t("btGuardPeerAction")} description={t("appPeerGuardScope", { host: hosts.name(session.hostId()), group: group() })}>
                    <Each of={COMMANDS} key={(item) => item.id}>
                      {(item) => (
                        <Row
                          title={t(item().label)}
                          accessory="none"
                          tone={item().command.kind === "ban" ? "destructive" : "default"}
                          busy={busy() === item().id}
                          readOnly={session.readonly()}
                          onPress={() => void run(item().id, () => runCommand(group(), item().command))}
                        />
                      )}
                    </Each>
                    <If when={peer().client !== ""}>
                      <Row
                        title={t("btGuardPeerBanClient")}
                        description={peer().client}
                        accessory="none"
                        tone="destructive"
                        busy={busy() === "client"}
                        readOnly={session.readonly()}
                        onPress={() => void run("client", () => banClient(peer()))}
                      />
                    </If>
                  </Section>
                </>
              )}
            </If>
          </View>
        )}
      </If>
    </Sheet>
  );
}

const traffic = (bytes: number, bps: number): string => (bps > 0 ? `${fmt.bytes(bytes)} · ${fmt.speed(bps)}` : fmt.bytes(bytes));

/** 展开时才查询；换一个对端后收起。 */
function EvidenceList(props: { group: string }): JSX.Element {
  const open = signal(false);
  const loaded = signal<{ entries: Evidence[]; events: Evidence[] } | null>(null);
  const failure = signal<string | null>(null);
  effect(() => {
    if (!open()) return;
    const { group } = props;
    const host = untracked(() => hosts.current().name);
    let alive = true;
    loaded.set(null);
    failure.set(null);
    loadEvidence(group).then(
      (result) => {
        if (alive) loaded.set(result);
      },
      (error: unknown) => {
        if (alive) failure.set(reasonOf(error, host));
      },
    );
    return () => {
      alive = false;
    };
  });
  return (
    <Disclosure title={t("btGuardPeerViewEvidence")} open={open()} onOpenChange={(next) => open.set(next)}>
      <If when={failure()}>
        {(text) => <Banner tone="error" title={t("btGuardEvidenceFailed")} message={text()} />}
      </If>
      <If when={loaded() === null && failure() === null}>
        <View class="items-center py-4">
          <Spinner accessibilityLabel={t("btGuardLoading")} />
        </View>
      </If>
      <If when={loaded()}>
        {(result) => (
          <If
            when={result().entries.length + result().events.length > 0}
            else={
              <Text variant="meta" tone="muted">
                {t("btGuardEvidenceNone")}
              </Text>
            }
          >
            <View class="gap-4">
              <Facts title={t("btGuardEvidenceEntries")} items={result().entries} />
              <Facts title={t("btGuardEvidenceEvents")} items={result().events} />
            </View>
          </If>
        )}
      </If>
    </Disclosure>
  );
}

function Facts(props: { title: string; items: readonly Evidence[] }): JSX.Element {
  return (
    <If when={props.items.length > 0}>
      <Section title={props.title}>
        <Each of={props.items} key={(item) => item.id}>
          {(item) => <Row title={item().title} description={item().detail || undefined} />}
        </Each>
      </Section>
    </If>
  );
}
