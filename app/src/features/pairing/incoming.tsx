// 别的设备请求与当前主机配对：核对数字后允许或拒绝。手机自己不接受配对，请求只来自远程主机。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import type { LinkPairingRequestDto } from "../../shared/protocol";
import { localDeadlineMs } from "../../shared/settings";
import { router, type SheetControl, type Sheets, toast, usePageHost } from "../../shell";
import { session } from "../../store";
import type { HostSession } from "../../store/hostSession";
import { Banner, Button, Sheet, SheetAsks, Text } from "../../ui";
import { Digits, TimeLeft } from "./parts";
import { pairingErrorText } from "./text";

declare module "../../shell/routes" {
  interface Sheets {
    /** 核对别的设备发来的配对请求。 */
    pairingRequest: { sessionId: string };
  }
}

const NONE: readonly LinkPairingRequestDto[] = [];

/** 收到时刻起算的截止时刻，不受两台设备时钟偏差影响。 */
const deadlines = new Map<string, number>();

/** 停在一台主机上的这段时间里每个请求弹出一次，换走再换回来时重新弹；已有面板时排在它后面。 */
export function watchRequests(): void {
  const shown = new Set<string>();
  let from: HostSession | null = null;
  effect(() => {
    const current = session.current();
    if (current !== from) {
      from = current;
      shown.clear();
    }
    for (const request of current.data.agentField("linkPairingRequests") ?? NONE) {
      if (shown.has(request.sessionId)) continue;
      shown.add(request.sessionId);
      // 重新弹出时接着原来的倒计时。
      if (!deadlines.has(request.sessionId)) deadlines.set(request.sessionId, localDeadlineMs(request, Date.now()));
      untracked(() => {
        Haptics.notification("warning");
        router.present({ name: "pairingRequest", sessionId: request.sessionId });
      });
    }
  });
}

export function RequestSheet(props: { params: Sheets["pairingRequest"]; sheet: SheetControl }): JSX.Element {
  const source = usePageHost();
  const request = () => source.data.agentField("linkPairingRequests")?.find((item) => item.sessionId === props.params.sessionId);
  /** 请求撤回后仍要说得出是谁。 */
  const device = signal(untracked(request)?.peerName ?? "");
  const answering = signal<"accept" | "reject" | null>(null);
  const failure = signal<string | null>(null);
  const host = untracked(() => source.name());

  const answer = async (accept: boolean) => {
    const { sessionId } = props.params;
    if (untracked(answering) !== null) return;
    failure.set(null);
    answering.set(accept ? "accept" : "reject");
    try {
      await source.rpc.agent.link.approve({ sessionId, accept });
      Haptics.notification(accept ? "success" : "warning");
      const name = untracked(device);
      toast.show({ text: accept ? t("appRequestAllowed", { device: name }) : t("appRequestRejected", { device: name }) });
      props.sheet.onClose();
    } catch (error) {
      Haptics.notification("error");
      answering.set(null);
      failure.set(pairingErrorText(error));
    }
  };

  /** 不作决定就关闭视为拒绝，不把请求悬在那里：主机答复后才关。请求已结束、只读或上次没有发成时直接关。 */
  const rejects = () => request() !== undefined && !source.data.readonly() && failure() === null;
  const close = () => {
    if (untracked(rejects)) void answer(false);
    else props.sheet.onClose();
  };

  const blocked = () => source.data.readonly() || answering() !== null;
  const footer = () =>
    request() === undefined && answering() === null ? (
      <Button block label={t("close")} onPress={() => props.sheet.onClose()} testID="request-close" />
    ) : (
      <View class="gap-2">
        <Button
          block
          label={request()?.requestsControl ? t("linkControlApprove") : t("incomingPairingAccept")}
          busy={answering() === "accept"}
          disabled={blocked()}
          onPress={() => void answer(true)}
          testID="request-accept"
        />
        <Button
          block
          variant="secondary"
          label={t("incomingPairingReject")}
          busy={answering() === "reject"}
          disabled={blocked()}
          onPress={() => void answer(false)}
          testID="request-reject"
        />
      </View>
    );

  return (
    <SheetAsks.Provider value={rejects}>
      <Sheet {...props.sheet} onClose={close} title={t("appRequestTitle", { device: device(), host })} footer={footer()} testID="request-sheet">
        <If
          when={request()}
          else={
            <If when={answering() === null}>
              <Banner tone="info" title={t("appRequestGone")} message={t("appRequestGoneMessage")} />
            </If>
          }
        >
          {(item) => (
            <View class="gap-4">
              <Text>{t("appRequestCompare", { device: item().peerName })}</Text>
              <Digits sas={item().sas} />
              <TimeLeft deadline={deadlines.get(item().sessionId) ?? 0} />
              <If when={item().requestsControl}>
                <Banner tone="warning" title={t("linkControlRequestTag")} message={t("appRequestControl", { device: item().peerName, host })} />
              </If>
              <Text variant="meta" tone="muted">
                {t("appRequestMismatch", { device: item().peerName })}
              </Text>
            </View>
          )}
        </If>
        <If when={failure()}>{(message) => <Banner tone="error" title={t("localPairingFailed")} message={message()} />}</If>
      </Sheet>
    </SheetAsks.Provider>
  );
}
