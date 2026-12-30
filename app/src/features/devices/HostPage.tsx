// 主机页（DESIGN §8）：连得怎样、版本与更新、连接信息、有哪些功能、怎样改名与移除。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { launch, LOCAL_HOST_ID } from "../../bridge";
import { fmt, t } from "../../i18n";
import {
  CAPABILITY_AGENT_DEVICE_LINK,
  CAPABILITY_AGENT_GATEWAY,
  CAPABILITY_AGENT_REMOTE_TASKS,
  CAPABILITY_AGENT_SYNC,
} from "../../shared/protocol";
import {
  activeComputed,
  confirm,
  hostErrorText,
  reasonOf,
  router,
  type Routes,
  settingsPage,
  toast,
  UPDATE_PAGE,
  useClosePage,
  usePageActive,
} from "../../shell";
import { type HostEntry, hosts, hostUpdate, session } from "../../store";
import { Banner, type BannerProps, Button, type ButtonAction, EmptyState, Page, Row, Section, StatusDot, Text } from "../../ui";
import { parseEndpoint } from "../pairing/endpoint";
import { copyText } from "../task/fields";
import { crossesInternet } from "./address";
import { CONNECTION_TONES, connectionOf, connectionText } from "./connection";
import { isSameMachine, targetsOf } from "./dispatch";
import { HostUpdateSection } from "./HostUpdateSection";
import { hostInfo, readInfo, rememberInfo } from "./info";
import { useLatency } from "./latency";
import { type HostLink, useHostLink } from "./link";
import { LocalNetworkDenied } from "./LocalNetworkNotice";
import { PairedDevices } from "./PairedDevices";
import { type Phone, usePhone } from "./phone";
import { useHostSwitch } from "./switching";
import { updateProblem, useUpdateResults } from "./updateRuns";

export function HostPage(props: { params: Routes["host"] }): JSX.Element {
  /** 正在移除：这一页滑走的途中仍显示它，不闪出「已经移除」。 */
  const leaving = signal(false);
  let last: HostEntry | undefined;
  const host = () => {
    const found = hosts.get(props.params.hostId);
    if (found !== undefined) last = found;
    return found ?? (leaving() ? last : undefined);
  };
  return (
    <Page variant="pushed" title={host()?.name ?? t("appDevicesHosts")}>
      <If
        when={host()}
        else={<EmptyState icon="server" title={t("appHostGone")} actions={[{ label: t("back"), onPress: () => router.pop() }]} />}
      >
        {(current) => <Content host={current()} onLeave={(value) => leaving.set(value)} />}
      </If>
    </Page>
  );
}

function Content(props: { host: HostEntry; onLeave: (leaving: boolean) => void }): JSX.Element {
  const active = usePageActive();
  const hostId = () => props.host.id;
  const link = useHostLink(hostId, active);
  useUpdateResults(hostId, active, link);
  effect(() => {
    const data = link.data();
    if (hostId() === LOCAL_HOST_ID || data === null || data.readonly()) return;
    const info = readInfo(data);
    if (info !== null) untracked(() => rememberInfo(hostId(), info));
  });
  const local = () => hostId() === LOCAL_HOST_ID;
  return (
    <View class="gap-6">
      <Status host={props.host} link={link} />
      <If when={local()} else={<HostUpdateSection host={props.host} link={link} />}>
        <AppVersion />
      </If>
      <ConnectionInfo host={props.host} link={link} />
      <Features link={link} />
      <If when={!local()}>
        <Remote host={props.host} link={link} onLeave={props.onLeave} />
      </If>
    </View>
  );
}

/** 只有别的主机才有的部分：与它配对的设备，以及在这部手机上怎样管理它。 */
function Remote(props: { host: HostEntry; link: HostLink; onLeave: (leaving: boolean) => void }): JSX.Element {
  const phone = usePhone(usePageActive());
  return (
    <>
      <PairedDevices host={props.host} link={props.link} phone={phone} />
      <Manage host={props.host} phone={phone} onLeave={props.onLeave} />
    </>
  );
}

function Status(props: { host: HostEntry; link: HostLink }): JSX.Element {
  const active = usePageActive();
  const switcher = useHostSwitch(active);
  const id = () => props.host.id;
  const connection = () => connectionOf(id(), props.link);
  const current = () => session.hostId() === id();
  const switching = () => session.switching() === id();
  const switchable = () => !current() && (switching() || connection() === "connected");
  const banner = (): BannerProps | null => problemOf(props.host, props.link);
  return (
    <View class="gap-4">
      <View class="flex-row flex-wrap items-center gap-2" accessibilityLiveRegion="polite" testID="host-status">
        <View class="max-w-full flex-row items-center gap-2">
          <StatusDot status={CONNECTION_TONES[connection()]} />
          <Text weight="medium" class="min-w-0 shrink">
            {connectionText(id(), connection())}
          </Text>
        </View>
        <If when={current()}>
          <Text variant="meta" tone="muted">
            {t("mobileHostCurrent")}
          </Text>
        </If>
      </View>
      <If when={banner()}>{(shown) => <Banner {...shown()} />}</If>
      <LocalNetworkDenied unreachable={connection() === "offline"} />
      <If when={switchable()}>
        <View class="gap-2">
          <Button block icon="arrow-right" label={t("appHostSwitch")} busy={switching()} onPress={() => void switcher.run(id())} testID="host-switch" />
          <If when={switcher.failure(id())}>
            {(reason) => (
              <Text variant="meta" tone="destructive">
                {reason()}
              </Text>
            )}
          </If>
        </View>
      </If>
    </View>
  );
}

/** 连不上的原因与做法。版本不同、更新中的说明在「版本与更新」里。 */
function problemOf(host: HostEntry, link: HostLink): BannerProps | null {
  const error = link.error();
  if (error === null || hostUpdate.of(host.id) !== null) return null;
  const retry: ButtonAction = { label: t("mobileRetry"), icon: "refresh-cw", onPress: () => link.retry() };
  const edit = (label: string): ButtonAction => ({
    label,
    icon: "pencil",
    onPress: () => router.present({ name: "editHost", hostId: host.id }),
  });
  const { linkFingerprint, name, endpoint } = host;
  switch (connectionOf(host.id, link)) {
    case "refused":
      if (linkFingerprint !== null) {
        const repair = () => router.present({ name: "pairing", fingerprint: linkFingerprint, address: endpoint });
        return {
          tone: "warning",
          title: t("appHostPairingLost"),
          message: t("mobileHostRepairNeeded"),
          actions: [{ label: t("mobileHostRepair"), icon: "link", onPress: repair }],
        };
      }
      return { tone: "warning", title: t("appHostKeyExpired"), message: t("appHostKeyExpiredHint"), actions: [edit(t("appHostChangeKey"))] };
    case "offline":
      if (updateProblem(host.id)?.kind === "timedOut") return null;
      return {
        tone: "error",
        title: t("appHostUnreachable", { name }),
        message: t("appHostUnreachableHint"),
        actions: [retry, edit(t("appHostEditAddress"))],
      };
    case "mismatch":
    case "failed":
      return { tone: "error", title: t("mobileHostConnFailed"), message: hostErrorText(host.id, error), actions: [retry] };
    default:
      return null;
  }
}

/** 本机跟随应用更新，不单独更新。 */
function AppVersion(): JSX.Element {
  return (
    <Section title={t("appHostVersionSection")}>
      <Row title={t("currentVersion")} value={`v${launch.appVersion}`} />
      <If when={settingsPage(UPDATE_PAGE)}>
        {(page) => (
          <Row
            title={page().title()}
            icon={page().icon}
            onPress={() => router.open({ name: "settings", page: UPDATE_PAGE }, "settings")}
            testID="host-app-update"
          />
        )}
      </If>
    </Section>
  );
}

function ConnectionInfo(props: { host: HostEntry; link: HostLink }): JSX.Element {
  const latency = useLatency(props.link, usePageActive());
  const local = () => props.host.id === LOCAL_HOST_ID;
  const free = () => props.link.data()?.daemonField("runtimeStats")?.diskFreeBytes ?? null;
  const exposed = () => {
    const parsed = parseEndpoint(props.host.endpoint);
    return parsed !== null && parsed.cleartext && crossesInternet(parsed.host);
  };
  return (
    <If when={!local() || free() !== null}>
      <Section title={local() ? undefined : t("settingsTabConnection")} footer={exposed() ? t("mobileHostCleartext") : undefined} testID="host-connection">
        <If when={!local()}>
          <Row
            title={t("mobileHostAddress")}
            description={props.host.endpoint}
            accessory="none"
            onPress={() => void copyText(props.host.endpoint)}
            accessibilityHint={t("apiServiceCopy")}
          />
          <Row title={t("appHostMethod")} value={t(props.host.linkFingerprint === null ? "mobileAddHostModeKey" : "mobileAddHostModePair")} />
          <Row title={t("appHostLatency")} value={latency() === null ? "—" : `${latency()} ms`} />
        </If>
        <If when={free() !== null}>
          <Row title={t("mobileDevicesStatDisk")} value={fmt.bytes(free() ?? 0)} />
        </If>
      </Section>
    </If>
  );
}

const FEATURES: readonly { capability: string; label: () => string }[] = [
  { capability: CAPABILITY_AGENT_GATEWAY, label: () => t("settingsCatApiService") },
  { capability: CAPABILITY_AGENT_SYNC, label: () => t("appHostSync") },
  { capability: CAPABILITY_AGENT_REMOTE_TASKS, label: () => t("remoteTasksGroup") },
  { capability: CAPABILITY_AGENT_DEVICE_LINK, label: () => t("mobileAddHostModePair") },
];

/** 不同的主机提供的功能不同；没有的在设置里也不出现，这里说清楚为什么。 */
function Features(props: { link: HostLink }): JSX.Element {
  return (
    <If when={props.link.data()?.hello()}>
      {(hello) => (
        <Section title={t("appHostFeatures")} testID="host-features">
          <Each of={FEATURES} key={(feature) => feature.capability}>
            {(feature) => (
              <Row
                title={feature().label()}
                value={t(hello().capabilities.includes(feature().capability) ? "appHostSupported" : "appHostUnsupported")}
              />
            )}
          </Each>
        </Section>
      )}
    </If>
  );
}

function Manage(props: { host: HostEntry; phone: Phone; onLeave: (leaving: boolean) => void }): JSX.Element {
  const closePage = useClosePage();
  const removing = signal(false);
  const id = () => props.host.id;
  const paired = () => props.host.linkFingerprint !== null;
  /** 同一台机器也在「可下发」的名单里：远程任务与配对在它的设备页。 */
  const target = activeComputed(() => {
    const data = props.phone.data();
    const info = hostInfo(id());
    return data === null ? null : (targetsOf(data).find((item) => isSameMachine(item, props.host, info))?.value ?? null);
  });

  const remove = async () => {
    const { name } = props.host;
    const lines = [t(paired() ? "appHostRemovePaired" : "mobileHostRemoveMessage")];
    if (session.hostId() === id()) lines.push(t("appHostRemoveCurrent", { name: hosts.name(LOCAL_HOST_ID) }));
    const choice = await confirm({
      title: t("mobileHostRemoveTitle", { name }),
      message: lines.join("\n"),
      actions: [{ id: "remove", label: t("appHostRemove"), destructive: true }],
    });
    if (choice === null) return;
    removing.set(true);
    props.onLeave(true);
    try {
      await hosts.remove(untracked(id));
      closePage();
      toast.show({ text: t("mobileHostRemoved", { name }) });
    } catch (error) {
      props.onLeave(false);
      removing.set(false);
      Haptics.notification("error");
      toast.show({ tone: "error", text: reasonOf(error) });
    }
  };

  return (
    <Section title={t("appDeviceManage")}>
      <Row
        title={t("linkedDeviceRename")}
        description={t("appHostRenameHint")}
        icon="pencil"
        onPress={() => router.present({ name: "renameHost", hostId: id() })}
        testID="host-rename"
      />
      <Row
        title={t(paired() ? "appHostEditAddress" : "appHostEdit")}
        icon="key-round"
        onPress={() => router.present({ name: "editHost", hostId: id() })}
        testID="host-edit"
      />
      <If when={target()}>
        {(value) => (
          <Row
            title={t("appHostAsDevice")}
            description={t("appHostAsDeviceHint")}
            icon="send"
            onPress={() => router.push({ name: "device", target: value() })}
            testID="host-as-device"
          />
        )}
      </If>
      <Row
        title={t("appHostRemove")}
        icon="trash-2"
        tone="destructive"
        accessory="none"
        busy={removing()}
        onPress={() => void remove()}
        testID="host-remove"
      />
    </Section>
  );
}
