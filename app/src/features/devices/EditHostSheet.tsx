// 修改地址与访问密钥：先用新值真实连接，连上才替换；失败时原来的设置不动。主机关着时可以选择直接保存。
import type { InputRef, JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { t } from "../../i18n";
import { type SheetControl, type Sheets, useUnsaved } from "../../shell";
import { hosts } from "../../store";
import { Banner, type BannerProps, Button, Field, Sheet, Text } from "../../ui";
import { parseEndpoint } from "../pairing/endpoint";
import { addressHint, connectBanner } from "./address";
import { isUnreachable } from "./connection";
import { LocalNetworkDenied } from "./LocalNetworkNotice";
import { useHostSave } from "./saving";

export function EditHostSheet(props: { params: Sheets["editHost"]; sheet: SheetControl }): JSX.Element {
  const { hostId, retry } = untracked(() => props.params);
  const host = untracked(() => hosts.get(hostId));
  /** 配对添加的主机用对方发的凭据，没有密钥可改。 */
  const paired = host?.linkFingerprint != null;
  const before = () => hosts.get(hostId)?.endpoint ?? "";
  const { busy, locked, problem, resumed, edited, start } = useHostSave(hostId, {
    visible: () => props.sheet.open,
    settled: (outcome) => {
      if ("host" in outcome) props.sheet.onClose();
    },
  });
  const entered = resumed ?? retry;
  const address = signal(entered?.address ?? untracked(before));
  const key = signal("");
  const malformed = signal(false);
  let keyInput: InputRef | undefined;

  const clear = () => {
    malformed.set(false);
    edited();
  };
  const changed = () => (parseEndpoint(address())?.endpoint ?? address()) !== (parseEndpoint(before())?.endpoint ?? before()) || key().trim() !== "";
  const title = () => t(paired ? "appHostEditAddress" : "appHostEdit");
  // 正在连接的关掉面板后继续，结果用提示条说明。
  useUnsaved(() => !busy() && changed(), title);

  const save = (verify: boolean) => {
    const parsed = parseEndpoint(untracked(address));
    if (parsed === null) {
      malformed.set(true);
      return;
    }
    if (!untracked(changed)) return;
    start({ hostId, address: untracked(address), endpoint: parsed.endpoint, accessKey: untracked(key).trim(), verify });
  };

  const refused = () => problem()?.code === "unauthorized";
  const banner = (): BannerProps | null => {
    const error = problem();
    if (error === null || (refused() && !paired)) return null;
    if (refused()) return { tone: "error", title: t("appHostPairingLost"), message: `${t("mobileHostRepairNeeded")}\n${t("appHostKept")}` };
    const mismatch = error.code === "protocolIncompatible";
    const anyway = { label: t(mismatch ? "appAddSaveMismatch" : "appHostSaveOffline"), busy: busy(), onPress: () => save(false) };
    const shown = connectBanner(error, mismatch || isUnreachable(error) ? [anyway] : []);
    return mismatch ? { ...shown, message: t("appHostEditMismatch") } : { ...shown, message: `${t("appHostKept")}\n${shown.message ?? ""}` };
  };

  return (
    <Sheet
      {...props.sheet}
      title={title()}
      footer={
        <Button
          block
          label={t("localPairingConnect")}
          busy={busy()}
          disabled={!changed() || address().trim() === ""}
          onPress={() => save(true)}
          testID="edit-host-save"
        />
      }
      testID="edit-host-sheet"
    >
      <View class="gap-5">
        <Field
          label={t("mobileHostAddress")}
          value={address()}
          onChange={(value) => {
            address.set(value);
            clear();
          }}
          kind="url"
          hint={addressHint(address())}
          error={malformed() ? t("localPairingAddressInvalid") : null}
          disabled={locked()}
          clearable
          returnKey={paired ? "done" : "next"}
          onSubmit={() => (paired ? save(true) : keyInput?.focus())}
          testID="edit-host-address"
        />
        <If when={!paired} else={<Text variant="meta" tone="muted">{t("appHostKeyPaired")}</Text>}>
          <Field
            ref={(input) => {
              keyInput = input;
            }}
            label={t("webAccessKey")}
            value={key()}
            onChange={(value) => {
              key.set(value);
              clear();
            }}
            secret
            kind="code"
            autoComplete="current-password"
            hint={t(entered?.keyed ? "appHostKeyAgain" : "appHostKeyKeep")}
            error={refused() ? `${t("webLoginInvalidKey")} ${t("appHostKept")}` : null}
            disabled={locked()}
            returnKey="go"
            onSubmit={() => save(true)}
            testID="edit-host-key"
          />
        </If>
        <If when={banner()}>{(shown) => <Banner {...shown()} />}</If>
        <LocalNetworkDenied unreachable={problem() !== null && isUnreachable(problem()!)} />
      </View>
    </Sheet>
  );
}
