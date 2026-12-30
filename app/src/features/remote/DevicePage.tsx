// 设备页：能不能下发、发过去的任务、它是谁、怎样移除。
import type { JSX } from "nsh";
import { effect, type Signal, signal, untracked, View } from "nsh";
import { bridge } from "../../bridge";
import { fmt, t } from "../../i18n";
import { parseTimestampSecs } from "../../shared/downloads";
import { activeComputed, folderName, isAppFolder, router, type Routes, useClosePage, usePageActive } from "../../shell";
import { logFailure } from "../../store/log";
import { Banner, Button, EmptyState, Page, Row, Section, StatusDot, Text } from "../../ui";
import { type Phone, usePhone } from "../devices/phone";
import { copyText } from "../group/actions";
import { platformIcon, platformName } from "../pairing/parts";
import { savedHost } from "../pairing/save";
import { offlineDispatch } from "./commands";
import { type Device, failureText, findDevice, presenceText, tasksOf } from "./device";
import { deleteCloud, reconnectCloud, unpair } from "./manage";
import { TaskRow } from "./TaskRow";

/** 设备页里先列这么多，其余在单独一页。 */
const PREVIEW = 5;

export function DevicePage(props: { params: Routes["device"] }): JSX.Element {
  const active = usePageActive();
  const closePage = useClosePage();
  const phone = usePhone(active);
  // 会话关掉又打开时留着上一份，页面不闪。
  let last: Device | null | undefined;
  const device = activeComputed(() => {
    const next = findDevice(phone.data(), props.params.target);
    return next === undefined ? last : (last = next);
  });

  // 直连设备的在线状态要主动探测；每次打开这一页问一次。
  effect(() => {
    if (!active() || phone.data()?.readonly() !== false) return;
    untracked(() => {
      if (findDevice(phone.data(), props.params.target)?.link === undefined) return;
      phone.rpc()?.agent.link.refresh().catch((error: unknown) => logFailure(bridge, "agent.link.refresh", error));
    });
  });

  return (
    <Page variant="pushed" title={device()?.name ?? t("accountDeviceDetailTitle")}>
      <If when={phone.error()}>
        {(error) => <Banner tone="error" title={failureText(error())} actions={[{ label: t("mobileRetry"), onPress: () => phone.retry() }]} />}
      </If>
      <If when={device() === null}>
        <EmptyState
          icon="monitor"
          title={t("mobileDeviceGone")}
          message={t("appDeviceGoneMessage")}
          actions={[{ label: t("back"), onPress: () => router.pop() }]}
        />
      </If>
      <If when={device()}>{(current) => <Content phone={phone} device={current()} target={props.params.target} onRemoved={closePage} />}</If>
    </Page>
  );
}

/** 正在移除：请求要等对方答复几秒，期间不能再点。 */
type Removing = Signal<"unpair" | "delete" | null>;

function Content(props: { phone: Phone; device: Device; target: string; onRemoved: () => void }): JSX.Element {
  const removing: Removing = signal(null);
  return (
    <View class="gap-6">
      <Status phone={props.phone} device={props.device} target={props.target} removing={removing} onRemoved={props.onRemoved} />
      <If when={props.device.target !== null}>
        <Tasks phone={props.phone} device={props.device} target={props.target} />
      </If>
      <Info device={props.device} />
      <Manage phone={props.phone} device={props.device} target={props.target} removing={removing} onRemoved={props.onRemoved} />
    </View>
  );
}

function Status(props: { phone: Phone; device: Device; target: string; removing: Removing; onRemoved: () => void }): JSX.Element {
  const online = () => props.device.target?.online ?? null;
  const ways = () =>
    [props.device.cloud === undefined ? "" : t("appDeviceViaAccount"), props.device.target?.linkFingerprint == null ? "" : t("appDeviceViaLan")]
      .filter((way) => way !== "")
      .join(" · ");
  /** 账号连接断开时，设备在不在线无从得知。 */
  const cloudLost = () =>
    props.device.cloud !== undefined && online() === null && props.phone.data()?.readonly() === false;
  const revoked = () => (props.device.link?.revoked === true ? props.device.link : undefined);
  const forget = async (link: NonNullable<Device["link"]>) => {
    const { removing } = props;
    if (untracked(removing) !== null) return;
    if (await unpair(props.phone, props.device.name, link, () => removing.set("unpair"))) props.onRemoved();
    removing.set(null);
  };
  return (
    <If
      when={revoked()}
      else={
        <View class="gap-4">
          <View class="flex-row flex-wrap items-center gap-2">
            <StatusDot status={online() === true ? "success" : "idle"} />
            <Text weight="medium">{presenceText(online())}</Text>
            <Text variant="meta" tone="muted">
              {ways()}
            </Text>
          </View>
          <If when={cloudLost()}>
            <Banner
              tone="warning"
              title={t("cloudConnectionDisconnected")}
              message={t("cloudConnectionStatusHint")}
              actions={[{ label: t("cloudConnectionRetry"), onPress: () => void reconnectCloud(props.phone) }]}
            />
          </If>
          <View class="gap-2">
            <Button
              block
              icon="send"
              label={t("mobileDeviceDispatchAction")}
              disabled={offlineDispatch(props.device.target) === "blocked" || props.phone.data()?.readonly() !== false}
              onPress={() => router.present({ name: "dispatch", target: props.target })}
              testID="device-dispatch"
            />
            <If when={offlineDispatch(props.device.target)}>
              {(offline) => (
                <Text variant="meta" tone="muted" align="center">
                  {offline() === "queued" ? t("downloadToOfflineHint") : t("appRemoteOffline", { device: props.device.name })}
                </Text>
              )}
            </If>
          </View>
        </View>
      }
    >
      {(link) => (
        <Banner
          tone="warning"
          title={t("linkedDeviceRevokedTag")}
          message={t("linkedDeviceRevokedDesc")}
          actions={[
            { label: t("mobileHostRepair"), onPress: () => router.present({ name: "pairing", fingerprint: link().fingerprint }) },
            { label: t("appDeviceForget"), busy: props.removing() === "unpair", onPress: () => void forget(link()) },
          ]}
        />
      )}
    </If>
  );
}

function Tasks(props: { phone: Phone; device: Device; target: string }): JSX.Element {
  const tasks = () => tasksOf(props.phone.data(), props.device);
  const note = () => {
    if (props.device.target?.kind === "link") return t("appRemoteLinkOnly", { device: props.device.name });
    return tasks().length === 0 ? t("mobileRemoteTasksDeviceEmpty") : undefined;
  };
  return (
    <Section title={t("remoteTasksGroup")} description={note()} plain={tasks().length === 0}>
      <Each of={tasks().slice(0, PREVIEW)} key={(task) => task.id}>
        {(task, index) => <TaskRow phone={props.phone} device={props.device} target={props.target} task={task()} first={index() === 0} />}
      </Each>
      <If when={tasks().length > PREVIEW}>
        <Row
          title={t("appRemoteAll", { n: tasks().length })}
          onPress={() => router.push({ name: "remoteTasks", target: props.target })}
          testID="device-all-tasks"
        />
      </If>
    </Section>
  );
}

function Info(props: { device: Device }): JSX.Element {
  const platform = () => props.device.cloud?.platform || props.device.link?.platform || "";
  const version = () => props.device.cloud?.appVersion || props.device.link?.appVersion || "";
  const saveDir = () => props.device.target?.defaultSaveDir ?? "";
  const copyable = () => saveDir() !== "" && !isAppFolder(saveDir());
  const seen = () => Math.max(parseTimestampSecs(props.device.cloud?.lastSeenAt ?? ""), props.device.link?.lastSeenAt ?? 0);
  return (
    <Section title={t("accountDeviceDetailTitle")}>
      <If when={platform()}>
        {(value) => <Row title={t("accountDeviceFieldPlatform")} icon={platformIcon(value())} value={platformName(value())} />}
      </If>
      <If when={version()}>{(value) => <Row title={t("mobileDevicesStatVersion")} value={value()} />}</If>
      <Row
        title={t("accountDeviceFieldSaveDir")}
        description={folderName(saveDir()) || t("appDeviceNoDir")}
        accessory="none"
        onPress={copyable() ? () => void copyText(saveDir()) : undefined}
        accessibilityHint={copyable() ? t("apiServiceCopy") : undefined}
      />
      <If when={seen() > 0 && props.device.target?.online !== true}>
        <Row title={t("accountDeviceFieldLastSeenAt")} value={fmt.relative(seen())} />
      </If>
      <If when={parseTimestampSecs(props.device.cloud?.createdAt ?? "") > 0}>
        <Row title={t("accountDeviceFieldCreatedAt")} value={fmt.date(parseTimestampSecs(props.device.cloud?.createdAt ?? ""))} />
      </If>
      <If when={props.device.link}>
        {(link) => (
          <>
            <Row title={t("mobileDeviceFieldPairedAt")} value={fmt.date(link().pairedAt)} />
            <Row title={t("mobileDeviceFieldFingerprint")} description={link().fingerprint} accessory="none" onPress={() => void copyText(link().fingerprint)} accessibilityHint={t("apiServiceCopy")} />
          </>
        )}
      </If>
    </Section>
  );
}

function Manage(props: { phone: Phone; device: Device; target: string; removing: Removing; onRemoved: () => void }): JSX.Element {
  const link = () => (props.device.link?.revoked === false ? props.device.link : undefined);
  const host = () => (link() === undefined ? undefined : savedHost(link()!.fingerprint));
  const readonly = () => props.phone.data()?.readonly() !== false;
  // 设备一移除这一段就卸载，先取出来。
  const { onRemoved, removing } = untracked(() => ({ onRemoved: props.onRemoved, removing: props.removing }));

  const onUnpair = async (paired: NonNullable<Device["link"]>) => {
    if (untracked(removing) !== null) return;
    const only = props.device.cloud === undefined;
    if ((await unpair(props.phone, props.device.name, paired, () => removing.set("unpair"))) && only) onRemoved();
    removing.set(null);
  };
  const onDelete = async (cloud: NonNullable<Device["cloud"]>) => {
    if (untracked(removing) !== null) return;
    if (await deleteCloud(props.phone, props.device.name, cloud, link() !== undefined, () => removing.set("delete"))) onRemoved();
    removing.set(null);
  };

  return (
    <If when={props.device.target !== null}>
      <Section title={t("appDeviceManage")}>
        <If when={host()}>
          {(saved) => (
            <Row title={t("appDeviceOpenHost")} description={t("appDeviceOpenHostHint")} icon="server" onPress={() => router.push({ name: "host", hostId: saved().id })} />
          )}
        </If>
        <If when={host() === undefined && link()?.controllable === true ? link() : undefined}>
          {(paired) => (
            <Row
              title={t("mobileHostAdd")}
              description={t("appDeviceAddHostHint")}
              icon="server"
              onPress={() => router.present({ name: "pairing", fingerprint: paired().fingerprint })}
              testID="device-add-host"
            />
          )}
        </If>
        <Row
          title={t("linkedDeviceRename")}
          icon="pencil"
          readOnly={readonly()}
          onPress={() => router.present({ name: "renameDevice", target: props.target })}
          testID="device-rename"
        />
        <If when={link()}>
          {(paired) => (
            <Row
              title={t("linkedDeviceRemove")}
              description={host() === undefined ? t("appDeviceUnpairHint") : t("appDeviceUnpairHostHint")}
              icon="unlink"
              tone="destructive"
              accessory="none"
              readOnly={readonly()}
              busy={removing() === "unpair"}
              onPress={() => void onUnpair(paired())}
              testID="device-unpair"
            />
          )}
        </If>
        <If when={props.device.cloud}>
          {(cloud) => (
            <Row
              title={t("accountDeviceDeleteAction")}
              description={t("appDeviceDeleteHint")}
              icon="trash-2"
              tone="destructive"
              accessory="none"
              readOnly={readonly()}
              busy={removing() === "delete"}
              onPress={() => void onDelete(cloud())}
              testID="device-delete"
            />
          )}
        </If>
      </Section>
    </If>
  );
}
