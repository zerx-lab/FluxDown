// 登录了这个账号的一台设备：信息、改名、让其下线、移出账号。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { t } from "../../i18n";
import { canDisconnectDevice, cloudPresenceKnown, onlineLimitWaiting } from "../../shared/settings";
import { confirm, type SheetControl, toast, usePageHost } from "../../shell";
import { Button, EmptyState, Field, Text } from "../../ui";
import { AccountSheet, trackUser } from "./AccountSheet";
import { deviceActivity, platformText } from "./deviceText";
import { accountBlocked, createForm, hostLeft } from "./form";

const MAX_NAME = 64;

export function DeviceSheet(props: { params: { id: string }; sheet: SheetControl }): JSX.Element {
  trackUser(() => props.sheet.onClose());
  const { id } = props.params;
  const host = usePageHost();
  const { data } = host;
  const rpc = host.rpc.agent.device;
  const blocked = accountBlocked(host);
  const form = createForm(props.sheet, () => t("accountDeviceRenameTitle"));
  const device = () => data.agentField("cloudDevices")?.find((item) => item.id === id);
  const original = untracked(device)?.name ?? "";
  const name = signal(original);
  let asking = false;

  const canDisconnect = () => {
    const current = device();
    const connection = data.agentField("cloudConnection");
    const ready = !data.readonly();
    return current !== undefined && canDisconnectDevice(current, cloudPresenceKnown(connection, ready), onlineLimitWaiting(connection, ready));
  };

  const rename = async () => {
    const wanted = name().trim();
    const length = [...wanted].length;
    if (!form.check({ nickname: length < 1 || length > MAX_NAME ? t("accountDeviceRenameInvalid") : null })) return;
    const save = async () => {
      if (wanted !== device()?.name) await rpc.rename({ id, name: wanted });
    };
    if (await form.run("submit", save, { fields: ["nickname"] })) props.sheet.onClose();
  };
  const disconnect = async () => {
    const label = device()?.name ?? original;
    const options = { name: t("accountDeviceDisconnectAction"), fields: [] };
    const done = await form.run("disconnect", async () => void (await rpc.disconnect({ id })), options);
    if (!done) return;
    toast.show({ tone: "success", text: t("appAccountDeviceOffline", { name: label }) });
    props.sheet.onClose();
  };
  const remove = async () => {
    if (asking) return;
    asking = true;
    const chosen = await confirm({
      title: t("appAccountDeviceRemoveTitle", { name: device()?.name ?? original }),
      message: t("appAccountDeviceRemoveMessage"),
      actions: [{ id: "remove", label: t("appAccountDeviceRemove"), destructive: true }],
    });
    asking = false;
    const name = t("appAccountDeviceRemove");
    if (chosen === null || hostLeft(host, name) || form.late.closed()) return;
    if (await form.run("remove", async () => void (await rpc.delete({ id })), { name, fields: [] })) props.sheet.onClose();
  };

  const facts = () => {
    const current = device();
    if (current === undefined) return [];
    return [
      { label: t("accountDeviceFieldPlatform"), value: platformText(current.platform) },
      { label: t("accountDeviceFieldAppVersion"), value: current.appVersion },
      { label: t("accountDeviceFieldLastSeenAt"), value: deviceActivity(current.lastSeenAt) },
      { label: t("accountDeviceFieldCreatedAt"), value: deviceActivity(current.createdAt) },
      { label: t("accountDeviceFieldLastIp"), value: current.lastIp },
    ].filter((fact) => Boolean(fact.value));
  };

  return (
    <AccountSheet
      sheet={props.sheet}
      title={t("accountDeviceDetailTitle")}
      form={form}
      action={t("queueSaveAction")}
      disabled={device() === undefined || name().trim() === device()?.name}
      dirty={device() !== undefined && name().trim() !== original}
      onSubmit={() => void rename()}
      testID="account-device"
    >
      <If when={device()} else={<EmptyState icon="monitor-smartphone" title={t("appAccountDeviceGone")} />}>
        <Field
          label={t("appAccountDeviceName")}
          value={name()}
          onChange={(value) => {
            name.set(value);
            form.clear("nickname");
          }}
          error={form.error("nickname")}
          disabled={form.running() !== null}
          returnKey="done"
          onSubmit={() => void rename()}
          testID="account-device-name"
        />
        <View class="gap-2 self-stretch">
          <Each of={facts()} key={(fact) => fact.label}>
            {(fact) => (
              <View class="flex-row justify-between gap-4" accessible accessibilityLabel={`${fact().label}, ${fact().value}`}>
                <Text variant="meta" tone="muted">
                  {fact().label}
                </Text>
                <Text variant="meta" numeric align="end" class="min-w-0 shrink">
                  {fact().value}
                </Text>
              </View>
            )}
          </Each>
        </View>
        <If when={!device()?.isCurrent}>
          <View class="gap-2 self-stretch">
            <If when={canDisconnect()}>
              <Button
                variant="secondary"
                block
                label={t("accountDeviceDisconnectAction")}
                busy={form.running() === "disconnect"}
                disabled={blocked() || form.running() !== null}
                onPress={() => void disconnect()}
                testID="account-device-disconnect"
              />
            </If>
            <Button
              variant="ghost"
              block
              icon="trash-2"
              label={t("appAccountDeviceRemove")}
              busy={form.running() === "remove"}
              disabled={blocked() || form.running() !== null}
              onPress={() => void remove()}
              testID="account-device-remove"
            />
          </View>
        </If>
      </If>
    </AccountSheet>
  );
}
