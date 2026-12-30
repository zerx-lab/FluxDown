// 一个对端：流量、防吸血判定、证据与处置。
import type { JSX } from "nsh";
import { cleanup, effect, signal, untracked, View } from "nsh";
import { fmt, t } from "../../../i18n";
import { type PeerRow, transportLabel } from "../../../shared/downloads";
import { type PeerGuardCommand } from "../../../shared/settings";
import { reasonOf, toast } from "../../../shell";
import { hosts, session } from "../../../store";
import { Banner, Disclosure, Row, Section, Sheet, Spinner, Text } from "../../../ui";
import { CopyRow } from "../../devices/CopyRow";
import { actionText, banClient, enumText, type Evidence, loadEvidence, runCommand } from "./guard";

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
  const failure = signal<{ id: string; reason: string } | null>(null);
  // 换主机会重建整页：之后回来的原因只能用提示条说。
  let gone = false;
  cleanup(() => {
    gone = true;
  });
  const run = async (id: string, action: (report: (reason: string) => void) => Promise<boolean>) => {
    if (busy() !== null) return;
    busy.set(id);
    failure.set(null);
    const done = await action((reason) => {
      if (!gone && untracked(() => props.open)) failure.set({ id, reason });
      // 等答复时面板已经关掉。
      else toast.show({ text: reason, tone: "error" });
    });
    busy.set(null);
    if (done) props.onClose();
  };
  const failureOf = (id: string) => (failure()?.id === id ? failure()?.reason : undefined);
  return (
    <Sheet
      open={props.open}
      onClose={() => props.onClose()}
      onExited={() => failure.set(null)}
      title={props.peer === null ? t("btTabPeers") : props.peer.client || t("appPeerUnknownClient")}
      description={props.peer === null ? undefined : transportLabel(props.peer.transport)}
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
                          error={failureOf(item().id)}
                          readOnly={session.readonly()}
                          onPress={() => void run(item().id, (report) => runCommand(group(), item().command, report))}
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
                        error={failureOf("client")}
                        readOnly={session.readonly()}
                        onPress={() => void run("client", (report) => banClient(peer(), report))}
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
