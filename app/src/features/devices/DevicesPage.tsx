// 设备首页（DESIGN §8）：按「能做什么」分两组，每台机器只出现一次。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import { activeComputed, router, usePageActive } from "../../shell";
import { type HostEntry, hosts, session } from "../../store";
import { animateNextUpdate } from "../../theme";
import { Badge, Page, Row, Section, Skeleton, StatusDot, Text } from "../../ui";
import { platformIcon } from "../pairing/parts";
import { pendingHosts, PendingHostRows } from "../pairing/pending";
import { failureText, presenceText } from "../remote/device";
import { CONNECTION_TONES, connectionOf, hostLine } from "./connection";
import { type DispatchDevice, dispatchDevices } from "./dispatch";
import { checkHosts, hostInfo, useHostChecks } from "./info";
import { LocalNetworkDenied } from "./LocalNetworkNotice";
import { type Phone, usePhone } from "./phone";
import { refreshDevices } from "./refresh";

export function DevicesPage(): JSX.Element {
  const active = usePageActive();
  const phone = usePhone(active);
  useHostChecks(active);
  useHostRowMotion(active);

  const refreshing = signal(false);
  const refresh = async () => {
    refreshing.set(true);
    await Promise.all([checkHosts(true), refreshDevices(phone)]);
    refreshing.set(false);
  };
  const unreachable = () => hosts.list().some((host) => connectionOf(host.id) === "offline");

  return (
    <Page
      title={t("mobileNavDevices")}
      refreshing={refreshing()}
      onRefresh={() => void refresh()}
    >
      <LocalNetworkDenied unreachable={unreachable()} />
      <Hosts />
      <Dispatch phone={phone} />
    </Page>
  );
}

/** 「主机」一组只随用户的添加、移除与配对的进展增减，所以名册载入之后的增减都带过渡。 */
function useHostRowMotion(active: () => boolean): void {
  let before: string | null = null;
  effect(() => {
    const rows = [...hosts.list().map((host) => host.id), ...pendingHosts().map((host) => host.fingerprint)];
    const now = hosts.loaded() ? rows.join() : null;
    if (before !== null && now !== before && untracked(active)) animateNextUpdate();
    before = now;
  });
}

function Hosts(): JSX.Element {
  const alone = () => hosts.list().length === 1 && pendingHosts().length === 0;
  return (
    <Section title={t("appDevicesHosts")} description={alone() ? t("appDevicesHostsEmpty") : t("appDevicesHostsHint")} testID="devices-hosts">
      <Each of={hosts.list()} key={(host) => host.id}>
        {(host) => <HostRow host={host()} />}
      </Each>
      <PendingHostRows />
    </Section>
  );
}

/** 平板右栏正显示这一页。 */
function isOpen(name: "host" | "device", id: string): boolean {
  const route = router.detail();
  return route !== null && route.name === name && (route.name === "host" ? route.hostId : route.name === "device" ? route.target : "") === id;
}

function HostRow(props: { host: HostEntry }): JSX.Element {
  const id = () => props.host.id;
  const line = () => (session.hostId() === id() ? `${t("mobileHostCurrent")} · ${hostLine(id())}` : hostLine(id()));
  const latest = () => (id() === LOCAL_HOST_ID ? null : (hostInfo(id())?.latest ?? null));
  return (
    <Row
      title={props.host.name}
      titleLines={2}
      description={line()}
      leading={<StatusDot status={CONNECTION_TONES[connectionOf(id())]} />}
      trailing={latest() === null ? undefined : <Badge tone="primary" icon="arrow-up" label={`v${latest()}`} />}
      accessibilityHint={latest() === null ? undefined : t("appHostUpdateTo", { version: latest() ?? "" })}
      selected={isOpen("host", id())}
      onPress={() => router.open({ name: "host", hostId: id() })}
      testID={`device-host:${props.host.id}`}
    />
  );
}

function Dispatch(props: { phone: Phone }): JSX.Element {
  const data = () => props.phone.data();
  /** 取到过名单；断线后仍是最后一份。 */
  const known = () => data()?.agentField("linkedDevices") !== undefined;
  const loading = () => !known() && props.phone.error() === null;
  const devices = activeComputed((): readonly DispatchDevice[] => {
    const current = data();
    if (current === null) return [];
    return dispatchDevices(current, hosts.list(), hostInfo, new Set(pendingHosts().map((host) => host.fingerprint)));
  });
  /** 登录在当前主机上进行；当前主机是别的机器时只能说明去哪里登录。 */
  const signedOut = () => data()?.agentField("session") === null;
  const note = () => {
    if (!known()) return null;
    if (signedOut() && session.hostId() !== LOCAL_HOST_ID) return t("appDevicesSignInElsewhere");
    return devices().length === 0 && !signedOut() ? t("appDevicesSendToEmpty") : null;
  };
  return (
    <Section title={t("appDevicesSendTo")} description={t("appDevicesSendToHint")} testID="devices-dispatch">
      <If when={loading()}>
        <Placeholder />
      </If>
      <If when={known() ? null : props.phone.error()}>
        {(error) => (
          <Row
            title={t("appDevicesEngineFailed")}
            error={failureText(error())}
            icon="refresh-cw"
            accessory="none"
            accessibilityHint={t("mobileRetry")}
            onPress={() => props.phone.retry()}
          />
        )}
      </If>
      <Each of={devices()} key={(device) => device.value}>
        {(device) => <DeviceRow device={device()} />}
      </Each>
      <If when={signedOut() && session.hostId() === LOCAL_HOST_ID}>
        <Row
          title={t("addDeviceAccountLabel")}
          description={t("appDevicesSignInHint")}
          icon="log-in"
          onPress={() => router.present({ name: "signIn" })}
          testID="devices-sign-in"
        />
      </If>
      <If when={note()}>
        {(text) => (
          <View class="px-4 py-3">
            <Text variant="meta" tone="muted">
              {text()}
            </Text>
          </View>
        )}
      </If>
    </Section>
  );
}

function DeviceRow(props: { device: DispatchDevice }): JSX.Element {
  const line = () => {
    const { revoked, online, viaAccount, viaLan, active } = props.device;
    if (revoked) return t("linkedDeviceRevokedTag");
    return [
      presenceText(online),
      viaAccount ? t("appDeviceViaAccount") : "",
      viaLan ? t("appDeviceViaLan") : "",
      active > 0 ? t("appDeviceActive", { n: active }) : "",
    ]
      .filter((part) => part !== "")
      .join(" · ");
  };
  return (
    <Row
      title={props.device.name}
      titleLines={2}
      description={line()}
      icon={platformIcon(props.device.platform)}
      selected={isOpen("device", props.device.value)}
      onPress={() => router.open({ name: "device", target: props.device.value })}
      testID={`device:${props.device.value}`}
    />
  );
}

/** 与真实的两行同高。 */
function Placeholder(): JSX.Element {
  return (
    <View class="gap-6 p-4">
      <Skeleton width="45%" height={20} />
      <Skeleton width="60%" height={20} />
    </View>
  );
}
