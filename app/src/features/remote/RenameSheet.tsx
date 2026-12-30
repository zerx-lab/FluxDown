// 重命名：账号设备改的是账号里的名称；配对设备改的是备注，只在保存这份名册的主机上显示，缺省是这部手机。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import { hostErrorText, offlineReason, type SheetControl, type Sheets, toast, useUnsaved } from "../../shell";
import { hosts } from "../../store";
import { Button, Field, Sheet } from "../../ui";
import { useHostLink } from "../devices/link";
import { failureText, findDevice } from "./device";

const MAX = 64;

export function RenameSheet(props: { params: Sheets["renameDevice"]; sheet: SheetControl }): JSX.Element {
  const hostId = () => props.params.hostId ?? LOCAL_HOST_ID;
  const host = useHostLink(hostId, () => props.sheet.open);
  const device = () => findDevice(host.data(), props.params.target);
  /** 指定了主机时改的是它的配对名册，同一台设备在账号里的名称不动。 */
  const cloud = () => (props.params.hostId === undefined ? device()?.cloud : undefined);
  const name = signal<string | null>(null);
  const failure = signal<string | null>(null);
  const saving = signal(false);

  /** 打开时的名称。 */
  let stored = "";
  // 设备数据到了才知道原来的名称；之后以输入为准。
  effect(() => {
    const current = device();
    if (current && untracked(name) === null) {
      stored = cloud()?.name ?? current.link?.customName ?? "";
      name.set(stored);
    }
  });

  const value = () => (name() ?? "").trim();
  useUnsaved(
    () => !saving() && name() !== null && value() !== stored.trim(),
    () => t("accountDeviceRenameTitle"),
  );
  // 与主机一样按字符计，表情等算一个。
  const invalid = () => [...value()].length > MAX || /\p{Cc}/u.test(value()) || (cloud() !== undefined && value() === "");
  /** 留空时显示的名称；已有备注时，协议不给出对方原来的名称。 */
  const original = () => {
    const link = device()?.link;
    return cloud()?.name ?? (link?.customName === undefined ? link?.name : undefined);
  };
  /** 现在改不了的原因。 */
  const blocked = () => {
    const data = host.data();
    const error = host.error();
    if (data === null) return error === null ? null : hostErrorText(hostId(), error);
    return offlineReason({ hostId: hostId(), data })?.title ?? (device() === null ? t("mobileDeviceGone") : null);
  };
  const hint = () => {
    if (cloud() !== undefined) return t("appRenameCloudHint");
    if (props.params.hostId === undefined) return t("linkedDeviceRenameHint");
    return t("appHostPairedRenameHint", { host: hosts.name(hostId()) });
  };

  const save = async () => {
    const [current, account, rpc] = [untracked(device), untracked(cloud), untracked(() => host.rpc())];
    if (!current || rpc === null || untracked(invalid) || untracked(saving)) return;
    failure.set(null);
    saving.set(true);
    const next = untracked(value);
    try {
      if (account !== undefined) await rpc.agent.device.rename({ id: account.id, name: next });
      else if (current.link !== undefined) await rpc.agent.link.rename({ fingerprint: current.link.fingerprint, name: next || undefined });
      props.sheet.onClose();
    } catch (error) {
      const text = failureText(error, untracked(() => hosts.name(hostId())));
      failure.set(text);
      // 面板已经关掉，写在里面看不到。
      if (untracked(() => props.sheet.open)) return;
      Haptics.notification("error");
      toast.show({ tone: "error", text });
    } finally {
      saving.set(false);
    }
  };

  return (
    <Sheet
      {...props.sheet}
      title={t("accountDeviceRenameTitle")}
      footer={
        <Button
          block
          label={t("queueSaveAction")}
          busy={saving()}
          disabled={invalid() || !device() || host.data()?.readonly() !== false}
          onPress={() => void save()}
          testID="rename-save"
        />
      }
      testID="rename-sheet"
    >
      <Field
        label={t("taskInfoColumnName")}
        value={name() ?? ""}
        onChange={(next) => {
          name.set(next);
          failure.set(null);
        }}
        placeholder={original()}
        hint={hint()}
        error={failure() ?? blocked() ?? (name() !== null && invalid() ? t("accountDeviceRenameInvalid") : null)}
        clearable
        autoFocus
        returnKey="done"
        onSubmit={() => void save()}
        testID="rename-name"
      />
    </Sheet>
  );
}
