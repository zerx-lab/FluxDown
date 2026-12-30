// 设备页「主机」分组里的未完成配对：正在后台配对的，和「已配对，待连接」的。
import type { JSX } from "nsh";
import { cleanup, computed, effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import { confirm, router, toast, usePageActive } from "../../shell";
import { ActionMenu, IconButton, Row } from "../../ui";
import { rowsOpen } from "./answer";
import { pairing, pairingOpen, pairingRunning, type PairingState } from "./flow";
import { openLocal } from "./local";
import { dropRecord, type PairingRecord, records } from "./records";
import { saveAttempt, savedHost, saveHost, saveMisdirected, saveRefused } from "./save";
import { pairingErrorText, saveErrorText } from "./text";

/** 已保存过的主机重新配对时，它本来就在列表里。 */
const waiting = computed(() => records().filter((record) => record.state === "paired" && savedHost(record.fingerprint) === undefined));

/** 正在进行的那一次；问不到结论的也留在这里，等用户看过说明。 */
const ongoing = computed(() => {
  const state = pairing();
  return (pairingOpen() || state.step === "unknown") && "name" in state ? state : null;
});

function progressText({ step, name }: PairingState & { name: string }): string {
  switch (step) {
    case "compare":
      return t("appPairRowCompare");
    case "waiting":
      return t("appPairWaiting", { device: name });
    case "unanswered":
      return t("appPairUnanswered", { device: name });
    case "unknown":
      return t("appPairUnknown", { device: name });
    default:
      return t("mobileHostConnConnecting");
  }
}

/** 还没有保存为主机的已配对设备，以及正在配对、已知身份的那一台。 */
export const pendingHosts = computed((): readonly { fingerprint: string; name: string }[] => {
  const state = ongoing();
  const rows = waiting().map(({ fingerprint, name }) => ({ fingerprint, name }));
  return state === null || !("fingerprint" in state) ? rows : [...rows, { fingerprint: state.fingerprint, name: state.name }];
});

export function PendingHostRows(): JSX.Element {
  const active = usePageActive();
  effect(() => rowsOpen.set(active()));
  cleanup(() => rowsOpen.set(false));
  return (
    <>
      <If when={ongoing()}>
        {(state) => (
          <Row
            title={state().name}
            description={progressText(state())}
            icon="link"
            onPress={() => router.present({ name: "pairing" })}
            testID="pairing-ongoing"
          />
        )}
      </If>
      <Each of={waiting()} key={(record) => record.fingerprint}>
        {(record) => <PendingRow record={record()} />}
      </Each>
    </>
  );
}

function PendingRow(props: { record: PairingRecord }): JSX.Element {
  const attempt = () => saveAttempt(props.record.fingerprint);
  const reason = () => attempt()?.error ?? null;
  /** 对方撤销了权限，再连也没有用。 */
  const refused = () => saveRefused(props.record.fingerprint);
  /** 那个地址上是别的设备，要换地址。 */
  const misdirected = () => saveMisdirected(props.record.fingerprint);
  /** 解除请求要等对方答复几秒。 */
  const removing = signal(false);
  const remove = async () => {
    if (untracked(removing)) return;
    await unpair(untracked(() => props.record), () => removing.set(true));
    removing.set(false);
  };
  const retry = async () => {
    if (untracked(removing)) return;
    Haptics.impact("light");
    if ((await saveHost(untracked(() => props.record))) === null) Haptics.notification("error");
  };
  return (
    <Row
      title={props.record.name}
      description={attempt()?.busy ? t("mobileHostConnConnecting") : refused() || misdirected() ? undefined : t("appPairPending")}
      error={reason() === null ? null : saveErrorText(reason(), props.record.name)}
      icon="link"
      busy={attempt()?.busy || removing()}
      accessory="none"
      onPress={() => (refused() || misdirected() ? findAgain(props.record) : void retry())}
      accessibilityHint={refused() ? t("mobileHostRepair") : misdirected() ? t("appPairFindAgain") : t("mobileRetry")}
      control={
        <ActionMenu
          title={props.record.name}
          trigger={<IconButton icon="ellipsis" tone="muted" label={t("appPairMore", { device: props.record.name })} />}
          items={[
            ...(refused()
              ? [{ id: "repair", label: t("mobileHostRepair"), icon: "link" as const, onSelect: () => findAgain(props.record) }]
              : [
                  { id: "retry", label: t("mobileRetry"), icon: "refresh-cw" as const, onSelect: () => void retry() },
                  { id: "address", label: t("appPairFindAgain"), icon: "search" as const, onSelect: () => findAgain(props.record) },
                ]),
            "divider" as const,
            { id: "remove", label: t("linkedDeviceRemove"), icon: "trash-2", destructive: true, onSelect: () => void remove() },
          ]}
        />
      }
      testID={`pairing-pending:${props.record.fingerprint}`}
    />
  );
}

/** 对方换了地址：重新找到它，配对仍然有效。 */
function findAgain({ fingerprint }: PairingRecord): void {
  if (untracked(pairingRunning)) router.present({ name: "pairing" });
  else router.present({ name: "pairing", fingerprint });
}

async function unpair({ fingerprint, name }: PairingRecord, started: () => void): Promise<void> {
  const choice = await confirm({
    title: t("appUnpairTitle", { device: name }),
    message: t("linkedDeviceRemoveDesc", { name }),
    actions: [{ id: "remove", label: t("linkedDeviceRemove"), destructive: true }],
  });
  if (choice === null) return;
  started();
  try {
    const local = await openLocal();
    try {
      await local.link.remove({ fingerprint });
    } finally {
      local.close();
    }
    dropRecord(fingerprint);
  } catch (error) {
    Haptics.notification("error");
    toast.show({ tone: "error", text: pairingErrorText(error) });
  }
}
