// 账户页的其余分组：云同步入口、安全、登录设备、退出与注销。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { fmt, t, translate } from "../../i18n";
import { sortedDevices } from "../../shared/account";
import type { AgentSessionDto, CloudUser } from "../../shared/protocol";
import { cloudConnectionLabelKey, cloudPresenceKnown, maxOnlineDevices, onlineLimitWaiting } from "../../shared/settings";
import { syncStateText } from "../../shared/sync";
import { confirm, router, toast, usePageHost } from "../../shell";
import { Badge, Banner, Button, Row, Section } from "../../ui";
import { deviceSummary, platformIcon } from "./deviceText";
import { leave } from "./expiry";
import { accountErrorText, hostLeft, lateFailureText } from "./form";

/** 手机上先列这么多台，其余展开后显示。 */
const DEVICES_SHOWN = 5;

const syncedAt = (date: Date): string => fmt.dateTime(date.getTime() / 1000);

export function CloudSection(): JSX.Element {
  const { data } = usePageHost();
  const status = () => {
    const sync = data.agentField("sync");
    // 没开启时不列同步内容：共用说明里有商店版没有的项目。
    return sync?.enabled ? syncStateText(translate, sync, syncedAt) : t("cloudSyncStatusDisabled");
  };
  return (
    <Section title={t("accountGroupCloudFeatures")}>
      <Row title={t("cloudSyncTitle")} description={status()} icon="cloud" onPress={() => router.push({ name: "sync" })} testID="account-sync" />
    </Section>
  );
}

export function SecuritySection(props: { user: CloudUser }): JSX.Element {
  const host = usePageHost();
  return (
    <Section title={t("accountSecurityGroup")}>
      <Row
        title={t("accountEmailPlaceholder")}
        description={props.user.email}
        icon="mail"
        readOnly={host.data.readonly()}
        onPress={() => router.present({ name: "accountEmail" })}
        testID="account-email"
      />
      <Row
        title={t("accountPasswordTitle")}
        description={props.user.hasPassword === false ? t("accountPasswordStatusNotSet") : t("accountPasswordStatusSet")}
        icon="key-round"
        readOnly={host.data.readonly()}
        onPress={() => router.present({ name: "accountPassword" })}
        testID="account-password"
      />
    </Section>
  );
}

export function DevicesSection(props: { session: AgentSessionDto }): JSX.Element {
  const host = usePageHost();
  const expanded = signal(false);
  const reconnecting = signal(false);
  const ready = () => !host.data.readonly();
  const connection = () => host.data.agentField("cloudConnection");
  const known = () => cloudPresenceKnown(connection(), ready());
  const waiting = () => onlineLimitWaiting(connection(), ready());
  const devices = () => sortedDevices(host.data.agentField("cloudDevices") ?? [], known());
  const shown = () => (expanded() ? devices() : devices().slice(0, DEVICES_SHOWN));
  const limitText = () => {
    const max = maxOnlineDevices(props.session.entitlements);
    return max === null ? t("cloudOnlineLimitNoticeNoMax") : t("cloudOnlineLimitNotice", { max });
  };
  const reconnect = async () => {
    if (reconnecting()) return;
    reconnecting.set(true);
    try {
      await host.rpc.agent.remote.reconnect();
    } catch (error) {
      toast.show({ tone: "error", text: lateFailureText(host, t("cloudConnectionRetry"), error, accountErrorText(error)) });
    } finally {
      reconnecting.set(false);
    }
  };
  return (
    <>
      <If when={waiting()}>
        <Banner tone="warning" title={limitText()} message={t("appAccountOnlineLimitHelp")} />
      </If>
      <Section
        title={t("appAccountDevicesTitle")}
        description={ready() && !known() && !waiting() ? translate(cloudConnectionLabelKey(connection(), ready())) : undefined}
        action={
          <If when={ready() && connection()?.state === "disconnected" && !waiting()}>
            <Button variant="ghost" size="sm" label={t("cloudConnectionRetry")} busy={reconnecting()} onPress={() => void reconnect()} />
          </If>
        }
      >
        <If when={devices().length === 0}>
          <Row title={t("accountDevicesEmpty")} />
        </If>
        <Each of={shown()} key={(device) => device.id}>
          {(device) => (
            <Row
              title={device().name}
              description={deviceSummary(device(), known())}
              icon={platformIcon(device().platform)}
              trailing={<If when={device().isCurrent}>{() => <Badge label={t("accountDeviceCurrent")} tone="primary" />}</If>}
              onPress={() => router.present({ name: "accountDevice", id: device().id })}
              testID={`account-device-${device().id}`}
            />
          )}
        </Each>
        <If when={!expanded() && devices().length > DEVICES_SHOWN}>
          <Row
            title={t("accountDevicesManageAll", { count: devices().length })}
            tone="primary"
            accessory="none"
            onPress={() => expanded.set(true)}
            testID="account-devices-all"
          />
        </If>
      </Section>
    </>
  );
}

export function LeaveSection(): JSX.Element {
  const host = usePageHost();
  const busy = signal(false);
  const signOut = async () => {
    if (busy()) return;
    busy.set(true);
    try {
      const chosen = await confirm({
        title: t("accountLogoutConfirmTitle"),
        message: t("appAccountSignOutMessage", { host: host.name() }),
        actions: [{ id: "signOut", label: t("accountLogout"), destructive: true }],
      });
      if (chosen === null || hostLeft(host, t("accountLogout"))) return;
      await leave(() => host.rpc.agent.auth.logout());
    } catch (error) {
      // 云端吊销失败时本机的登录也已清除，对用户来说就是退出了。
      if (untracked(() => host.data.agentField("session")) === null) return;
      Haptics.notification("error");
      toast.show({ tone: "error", text: lateFailureText(host, t("accountLogout"), error, accountErrorText(error)) });
    } finally {
      busy.set(false);
    }
  };
  return (
    <Section footer={t("accountDeleteRowFooter")}>
      <Row
        title={t("accountLogout")}
        icon="log-out"
        accessory="none"
        busy={busy()}
        readOnly={host.data.readonly()}
        onPress={() => void signOut()}
        testID="account-sign-out"
      />
      <Row
        title={t("accountDeleteRow")}
        icon="trash-2"
        tone="destructive"
        readOnly={host.data.readonly()}
        onPress={() => router.present({ name: "deleteAccount" })}
        testID="account-delete"
      />
    </Section>
  );
}
