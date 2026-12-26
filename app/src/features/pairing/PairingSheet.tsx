// 配对面板。进度在 `flow.ts`，面板只显示它：关掉再打开，看到的还是同一次配对。
import type { JSX } from "nsh";
import { cleanup, effect, signal, untracked, View } from "nsh";
import { t } from "../../i18n";
import type { LinkDeviceInfo } from "../../shared/protocol";
import { normalizePairingCode } from "../../shared/settings";
import { router, settingsPage, type SheetControl, type Sheets, switchHost, UPDATE_PAGE } from "../../shell";
import { hostUpdate } from "../../store";
import { Banner, Button, OtpField, Sheet, SheetAsks, Text } from "../../ui";
import { useDiscovery } from "../devices/discovery";
import { asking, askNow, panelOpen } from "./answer";
import { type Choice, ChooseDevice, needsRepair } from "./ChooseDevice";
import {
  beginPairing,
  cancelPairing,
  confirmDigits,
  connectPaired,
  openHost,
  pairing,
  pairingOpen,
  pairingRunning,
  type PairingState,
  resetPairing,
  retryPaired,
} from "./flow";
import { localDevice, type LocalLink, openLocal } from "./local";
import { Digits, Progress, TimeLeft } from "./parts";
import { rosterAddress, useRosterRefresh } from "./roster";
import { isWrongAddress } from "./save";
import { pairingErrorText, versionText } from "./text";

type Step = PairingState["step"];

function at<S extends Step>(step: S): Extract<PairingState, { step: S }> | null {
  const state = pairing();
  return state.step === step ? (state as Extract<PairingState, { step: S }>) : null;
}

export function PairingSheet(props: { params: Sheets["pairing"]; sheet: SheetControl }): JSX.Element {
  const { fingerprint: wanted, address: givenAddress } = untracked(() => props.params);
  // 带着指定的对方打开，或上次的结果已经告知过：从头开始。
  const last = untracked(pairing).step;
  if (wanted !== undefined || givenAddress !== undefined || last === "done" || last === "outdated") resetPairing();

  const choice = signal<Choice | null>(null);
  const code = signal("");
  /** 对方不接受管理时改为只发送下载。 */
  const control = signal(true);
  const leaving = signal(false);
  const engineError = signal<string | null>(null);
  /** 只知道对方是谁，还不知道地址。 */
  const seeking = signal<string | null>(givenAddress === undefined ? (wanted ?? null) : null);
  /** 名册已经取到，认得出已配对的设备。 */
  const ready = signal(false);

  panelOpen.set(true);
  let local: LocalLink | null = null;
  let closed = false;
  const connect = async () => {
    engineError.set(null);
    try {
      const opened = await openLocal();
      if (closed) opened.close();
      else {
        local = opened;
        ready.set(true);
        if (givenAddress !== undefined && pairing().step === "idle") {
          choose({ name: hostName(givenAddress), address: givenAddress, fingerprint: wanted ?? null });
        }
      }
    } catch (error) {
      engineError.set(pairingErrorText(error));
    }
  };
  void connect();
  cleanup(() => {
    closed = true;
    panelOpen.set(false);
    local?.close();
    resetPairing();
  });

  const choosing = () => pairing().step === "idle" && choice() === null;
  const discovery = useDiscovery(() => props.sheet.open && choosing() && engineError() === null);

  /** 配对仍然有效、可以直接连接的那一台。 */
  function reusable(fingerprint: string | null): LinkDeviceInfo | undefined {
    const known = fingerprint === null ? undefined : localDevice(fingerprint);
    return known?.controllable === true && !needsRepair(known.fingerprint) ? known : undefined;
  }

  function choose(next: Choice): void {
    // 手动填的地址也当作要找的那一台：身份由引擎核对。
    const known = untracked(() => reusable(next.fingerprint ?? seeking()));
    if (known !== undefined) {
      const others = untracked(() => addressesOf(known.fingerprint)).filter((address) => address !== next.address);
      if (connectPaired(known, [next.address, ...others])) return;
    }
    code.set("");
    choice.set(next);
  }

  /** 现在知道的地址：局域网里发现的，和名册里确认过的；核对过不是它的除外。 */
  function addressesOf(target: string): string[] {
    const found = discovery.devices().filter(({ fingerprint, address }) => fingerprint === target && !isWrongAddress(target, address));
    const known = reusable(target);
    const confirmed = known === undefined ? null : rosterAddress(known);
    return [...new Set([...(confirmed === null ? [] : [confirmed]), ...found.map(({ address }) => address)])];
  }

  // 只知道对方是谁：先得到地址的那条路算数，选中后其余的都停下。
  effect(() => {
    const target = seeking();
    if (target === null || !ready() || !choosing()) return;
    const [address] = addressesOf(target);
    if (address === undefined) return;
    const name = discovery.devices().find((device) => device.fingerprint === target)?.name ?? localDevice(target)?.name ?? address;
    untracked(() => {
      seeking.set(null);
      choose({ name, address, fingerprint: target });
    });
  });
  useRosterRefresh(() => props.sheet.open && ready() && choosing() && reusable(seeking()) !== undefined);
  const findAgain = (fingerprint: string) => {
    choice.set(null);
    seeking.set(fingerprint);
    resetPairing();
  };

  // 已经走完就没有什么可以取消的了。
  effect(() => {
    if (!pairingOpen()) leaving.set(false);
  });

  const close = () => (untracked(pairingOpen) ? leaving.set(true) : props.sheet.onClose());
  const begin = (value: string) => {
    const target = untracked(choice);
    if (target !== null) beginPairing(target, value, untracked(control));
  };
  const restart = () => {
    code.set("");
    resetPairing();
  };

  const title = () => {
    if (leaving()) return t("appPairLeaveTitle");
    if (at("compare")) return t("localPairingSasTitle");
    const target = choice();
    return pairing().step === "idle" && target !== null ? t("appPairWith", { device: target.name }) : t("appPairTitle");
  };

  const footer = (): JSX.Element | undefined => {
    if (leaving()) {
      return (
        <View class="gap-2">
          <Button block label={t("appPairBackground")} onPress={() => props.sheet.onClose()} testID="pairing-background" />
          <CancelButton onCancel={() => props.sheet.onClose()} />
        </View>
      );
    }
    const state = pairing();
    switch (state.step) {
      case "compare":
        return (
          <View class="gap-2">
            <Button block label={t("appPairMatch")} onPress={confirmDigits} testID="pairing-match" />
            <Button block variant="secondary" label={t("appPairMismatch")} onPress={() => cancelPairing("mismatch")} testID="pairing-mismatch" />
          </View>
        );
      case "connecting":
      case "waiting":
        return <CancelButton onCancel={() => choice.set(null)} />;
      case "unanswered":
        return (
          <View class="gap-2">
            <Button block label={t("appPairAskAgain")} busy={asking()} onPress={askNow} testID="pairing-ask-again" />
            <CancelButton onCancel={() => choice.set(null)} />
          </View>
        );
      case "done": {
        const { hostId, name } = state;
        const finish = <Button block variant={hostId === null ? "primary" : "ghost"} label={t("mobileViewDone")} onPress={close} testID="pairing-done" />;
        if (hostId === null) return finish;
        const go = () => {
          close();
          void switchHost(hostId);
        };
        return (
          <View class="gap-2">
            <Button block label={t("appPairSwitchTo", { device: name })} onPress={go} testID="pairing-switch" />
            {finish}
          </View>
        );
      }
      case "outdated": {
        const { hostId } = state;
        const view = () => {
          close();
          openHost(hostId);
        };
        const updateApp = () => {
          close();
          router.open({ name: "settings", page: UPDATE_PAGE }, "settings");
        };
        const appOlder = hostUpdate.of(hostId)?.stage === "appOlder";
        return (
          <View class="gap-2">
            <If
              when={appOlder}
              else={<Button block label={t("appPairViewUpdate")} onPress={view} testID="pairing-view-update" />}
            >
              <If when={settingsPage(UPDATE_PAGE) !== undefined}>
                <Button block label={t("appUpdateApp")} onPress={updateApp} testID="pairing-update-app" />
              </If>
            </If>
            <Button block variant="ghost" label={t("mobileViewDone")} onPress={close} testID="pairing-done" />
          </View>
        );
      }
      case "later":
        return (
          <View class="gap-2">
            <If when={!state.wrongDevice}>
              <Button block label={t("mobileRetry")} onPress={() => retryPaired(state.fingerprint)} testID="pairing-retry" />
            </If>
            <Button
              block
              variant={state.wrongDevice ? "primary" : "secondary"}
              label={t("appPairFindAgain")}
              onPress={() => findAgain(state.fingerprint)}
              testID="pairing-find-again"
            />
          </View>
        );
      case "mismatch":
      case "unknown":
      case "failed":
        return <Button block label={t("appPairRestart")} onPress={restart} testID="pairing-restart" />;
      default:
        return undefined;
    }
  };

  const back = () => leaving() || (pairing().step === "idle" && choice() !== null);
  const goBack = () => (leaving() ? leaving.set(false) : choice.set(null));

  return (
    <SheetAsks.Provider value={pairingOpen}>
      <Sheet
        {...props.sheet}
        onClose={close}
        title={title()}
        leading={back() ? { id: "pairing-back", icon: "arrow-left", label: t("back"), onPress: goBack } : undefined}
        footer={footer()}
        testID="pairing-sheet"
      >
        <If when={leaving()} else={<Body />}>
          <Text tone="muted">{t("appPairLeaveMessage")}</Text>
        </If>
      </Sheet>
    </SheetAsks.Provider>
  );

  function Body(): JSX.Element {
    return (
      <View class="gap-4">
        <If when={engineError()}>
          {(message) => (
            <Banner tone="error" title={t("appPairEngine")} message={message()} actions={[{ label: t("mobileRetry"), onPress: () => void connect() }]} />
          )}
        </If>
        <If when={choosing() && engineError() === null}>
          <ChooseDevice discovery={discovery} seeking={reusable(seeking())?.name ?? null} onChoose={choose} />
          <Text variant="meta" tone="muted">
            {t("appPairFromHere")}
          </Text>
        </If>
        <If when={pairing().step === "idle" ? choice() : null}>
          {(target) => (
            <>
              <Text variant="meta" tone="muted">
                {target().address}
              </Text>
              <OtpField
                label={t("localPairingCodeLabel")}
                hint={t("localPairingCodeHint")}
                value={code()}
                onChange={(value) => code.set(normalizePairingCode(value))}
                onComplete={begin}
                autoFocus
                testID="pairing-code"
              />
              <If when={!control()}>
                <Text variant="meta" tone="muted">
                  {t("appPairSendOnly")}
                </Text>
              </If>
            </>
          )}
        </If>
        <If when={at("connecting")}>{(state) => <Progress text={t("appPairConnecting", { device: state().name })} />}</If>
        <If when={at("compare")}>
          {(state) => (
            <>
              <Text>{t("appPairCompare", { device: state().name })}</Text>
              <Digits sas={state().sas} />
              <TimeLeft deadline={state().deadline} />
            </>
          )}
        </If>
        <If when={at("waiting")}>
          {(state) => (
            <>
              <Progress text={t("appPairWaiting", { device: state().name })} detail={t("appPairWaitingHint")} />
              <If when={state().sas}>{(sas) => <Digits sas={sas()} />}</If>
              <TimeLeft deadline={state().deadline} />
            </>
          )}
        </If>
        <If when={at("unanswered")}>
          {(state) => (
            <Banner
              tone="warning"
              title={t("appPairUnanswered", { device: state().name })}
              message={t("appPairUnansweredHint", { device: state().name })}
            />
          )}
        </If>
        <If when={at("unknown")}>
          {(state) => (
            <Banner tone="warning" title={t("appPairUnknown", { device: state().name })} message={t("appPairUnknownHint", { device: state().name })} />
          )}
        </If>
        <If when={at("saving")}>{(state) => <Progress text={t("appPairSaving", { device: state().name })} />}</If>
        <If when={at("done")}>
          {(state) => (
            <Banner
              tone="success"
              title={t("localPairingPaired", { device: state().name })}
              message={state().hostId === null ? t("appPairDoneSendOnly") : t("appPairDoneHost")}
            />
          )}
        </If>
        <If when={at("outdated")}>
          {(state) => <Banner tone="warning" title={t("appPairOutdated", { device: state().name })} message={versionText(state().hostId)} />}
        </If>
        <If when={at("later")}>
          {(state) => <Banner tone="warning" title={t("appPairLater", { device: state().name })} message={`${state().reason}\n${t("appPairLaterHint")}`} />}
        </If>
        <If when={at("mismatch")}>
          {(state) => (
            <Banner tone="error" title={t("appPairMismatchTitle", { device: state().name })} message={t("appPairMismatchMessage", { device: state().name })} />
          )}
        </If>
        <If when={at("failed")}>
          {(state) => (
            <Banner
              tone="error"
              title={t("appPairFailedWith", { device: state().name })}
              message={state().reason}
              actions={state().controlUnsupported && control() ? [{ label: t("appPairSendOnlyAction"), onPress: sendOnly }] : []}
            />
          )}
        </If>
      </View>
    );
  }

  function sendOnly(): void {
    control.set(false);
    restart();
  }
}

function CancelButton(props: { onCancel: () => void }): JSX.Element {
  const cancel = () => {
    cancelPairing();
    props.onCancel();
  };
  return <Button block variant="secondary" label={t("appPairCancel")} onPress={cancel} testID="pairing-cancel" />;
}

const hostName = (address: string): string => address.replace(/^\w+:\/\//, "").replace(/[/?#].*$/, "");

/** 打开配对面板；已经在配对时看到的是那一次。 */
export const showPairing = (): void => {
  router.present(untracked(pairingRunning) ? { name: "pairing" } : { name: "addHost", purpose: "pair" });
};
