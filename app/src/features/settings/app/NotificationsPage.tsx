// 通知与后台：能不能通知、什么时候通知、下载时显示什么，以及离开应用后怎样继续。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { type BackgroundStatus, native } from "../../../bridge";
import { t } from "../../../i18n";
import { reasonOf, toast } from "../../../shell";
import { prefs, settings } from "../../../store";
import { Banner, Page, Row, Section } from "../../../ui";
import { onThisPhone } from "../../downloads/actions/files";
import { reportFailure } from "../../downloads/actions/outcome";
import { type DeviceState, onAndroid, openSystemSettings, useDeviceState } from "./device";
import { SettingItem } from "./focus";
import { type Permission, usePermission } from "./permission";
import { HostToggle, lines, PrefSwitch } from "./rows";

export const COMPLETE = "download.notify_on_complete";
export const SOUND_ONLY = "mobile.notify_complete_sound_only";
export const BUTTONS = "mobile.notify_actions";
/** Android 点按通知直接打开文件，按钮因此与 iOS 不同。 */
export const BUTTONS_TITLE = onAndroid ? "appNotifyButtonsTitleAndroid" : "mobileNotifActions";
export const FAILED = "mobile.notify_on_fail";
export const TASK_CARDS = "mobile.notify_task_progress";
export const CONTINUE = "mobile.bg_continue";
/** 由系统管理、没有对应偏好的几项。 */
export const PERMISSION = "notification_permission";
export const LIVE_UPDATE = "live_update";
export const BATTERY = "battery_optimization";

export function NotificationsPage(): JSX.Element {
  const permission = usePermission("notifications", "notifications");
  const background = useDeviceState(() => native.system.background());
  return (
    <Page title={t("appNotifyTitle")} variant="pushed">
      <Allowed permission={permission} />
      <Results />
      <If when={onAndroid}>
        <Running background={background} />
      </If>
      <AfterLeaving background={background} />
    </Page>
  );
}

function Allowed(props: { permission: Permission }): JSX.Element {
  const state = () => props.permission.state();
  return (
    <SettingItem id={PERMISSION}>
      <If when={state() === "granted"}>
        <Section>
          <Row
            title={t("mobileNotifPermOnTitle")}
            description={t(onAndroid ? "appNotifySystemAndroid" : "appNotifySystem")}
            accessory="external"
            onPress={() => void openSystemSettings("notifications")}
            testID="notify-system"
          />
          <TestNotice />
        </Section>
      </If>
      <If when={state() === "denied" || state() === "undetermined"}>
        <Ask permission={props.permission} />
      </If>
    </SettingItem>
  );
}

function Ask(props: { permission: Permission }): JSX.Element {
  const denied = () => props.permission.state() === "denied";
  const blocked = () => props.permission.blocked();
  return (
    <Banner
      tone={denied() ? "warning" : "info"}
      title={t(denied() ? "mobileNotifPermDeniedTitle" : "mobileNotifPermAskTitle")}
      message={t(blocked() ? "mobileNotifPermDeniedDetail" : "mobileNotifPermAskDetail")}
      actions={[
        {
          label: t(blocked() ? "doctorActionOpenSettings" : "mobileNotifAllow"),
          icon: blocked() ? "settings" : "bell",
          busy: props.permission.busy(),
          onPress: () => void props.permission.allow(),
        },
      ]}
    />
  );
}

function TestNotice(): JSX.Element {
  const busy = signal(false);
  const failure = signal<string | null>(null);
  /** 权限已有仍没发出：安卓是「下载完成」这一类被关了。 */
  const blocked = () =>
    onAndroid
      ? t("appNotifyTestBlocked", { category: t("mobileNotifChannelCompleted") })
      : t("mobileNotifTestFailed");
  const send = async () => {
    if (untracked(busy)) return;
    busy.set(true);
    failure.set(null);
    try {
      const { delivered } = await native.notify.test();
      if (delivered) toast.show({ text: t("doctorTestNotificationSent") });
      else failure.set(blocked());
    } catch (error) {
      failure.set(reasonOf(error));
    } finally {
      busy.set(false);
    }
  };
  return (
    <Row
      title={t("doctorActionTestNotification")}
      tone="primary"
      accessory="none"
      busy={busy()}
      error={failure()}
      onPress={() => void send()}
      testID="notify-test"
    />
  );
}

function Results(): JSX.Element {
  /** 「完成通知」存在主机上：连着别的主机时，这部手机自己的下载是否通知不由它决定。 */
  const completeOff = () => onThisPhone() && !settings.flag(COMPLETE);
  const soundOnly = () => onAndroid && prefs.get(SOUND_ONLY, false);
  const buttonsReason = () => {
    if (completeOff()) return t("appNotifyNeedsComplete");
    return soundOnly() ? t("appNotifyNoButtons") : null;
  };
  return (
    <Section
      title={t("appNotifyWhen")}
      footer={lines(t("appNotifyMerged"), t(onAndroid ? "appNotifyTapAndroid" : "appNotifyTap"))}
    >
      <HostToggle name={COMPLETE} title={t("notifyOnComplete")} />
      <If when={onAndroid}>
        <PrefSwitch
          name={SOUND_ONLY}
          initial={false}
          title={t("appNotifySoundOnly")}
          description={t(completeOff() ? "appNotifyNeedsComplete" : "appNotifySoundOnlyDetail")}
          readOnly={completeOff()}
        />
      </If>
      <PrefSwitch
        name={BUTTONS}
        initial
        title={t(BUTTONS_TITLE)}
        description={buttonsReason() ?? t(onAndroid ? "appNotifyButtonsAndroid" : "mobileNotifActionsDesc")}
        readOnly={buttonsReason() !== null}
      />
      <PrefSwitch name={FAILED} initial title={t("notifyOnFailure")} description={t("appNotifyFailureDetail")} />
      <Row title={t("appNotifySelection")} description={t("appNotifySelectionDetail")} testID="notify-selection" />
    </Section>
  );
}

function Running(props: { background: DeviceState<BackgroundStatus> }): JSX.Element {
  const live = () => props.background.value()?.promoted;
  const LIVE_TEXT = { on: "mobileNotifReadoutOn", off: "mobileNotifReadoutOff" } as const;
  const liveValue = () => {
    const state = live();
    return state === "on" || state === "off" ? t(LIVE_TEXT[state]) : undefined;
  };
  return (
    <Section title={t("appNotifyRunning")} footer={t("appNotifyRunningFooter")}>
      <PrefSwitch name={TASK_CARDS} initial title={t("appNotifyTaskCards")} description={t("appNotifyTaskCardsDetail")} />
      <SettingItem id={LIVE_UPDATE}>
        <Row
          title={t("appNotifyLive")}
          description={t(live() === "unsupported" ? "appNotifyLiveUnsupported" : "appNotifyLiveDetail")}
          value={liveValue()}
          accessory={live() === "off" ? "external" : "none"}
          onPress={live() === "off" ? () => void openSystemSettings("promoted") : undefined}
          testID="live-update"
        />
      </SettingItem>
    </Section>
  );
}

function AfterLeaving(props: { background: DeviceState<BackgroundStatus> }): JSX.Element {
  const status = () => props.background.value();
  return (
    <>
      <If when={status()?.restricted === true}>
        <Banner
          tone="warning"
          title={t(onAndroid ? "mobileDiagAndBgRestricted" : "mobileDiagBgRefreshOff")}
          message={t(onAndroid ? "mobileDiagAndBgRestrictedHint" : "mobileDiagBgRefreshOffHint")}
          actions={[
            { label: t("doctorActionOpenSettings"), icon: "settings", onPress: () => void openSystemSettings("app") },
          ]}
        />
      </If>
      <Section title={t("appBackgroundTitle")}>
        <If when={onAndroid} else={<Continue supported={status()?.continuedProcessing !== false} />}>
          <Battery />
        </If>
      </Section>
    </>
  );
}

/** iOS：系统较新时在锁屏与灵动岛显示进度，否则只给很短的时间。 */
function Continue(props: { supported: boolean }): JSX.Element {
  return (
    <PrefSwitch
      name={CONTINUE}
      initial
      title={t("mobileGeneralBgContinue")}
      description={t(props.supported ? "appBackgroundContinued" : "appBackgroundShort")}
    />
  );
}

function Battery(): JSX.Element {
  const battery = useDeviceState(async () => (await native.permission.status({ name: "batteryUnrestricted" })).state);
  const busy = signal(false);
  const free = () => battery.value() === "granted";
  const change = async () => {
    if (untracked(busy)) return;
    busy.set(true);
    try {
      battery.adopt((await native.permission.request({ name: "batteryUnrestricted" })).state);
    } catch (error) {
      reportFailure(error);
    } finally {
      busy.set(false);
    }
  };
  return (
    <SettingItem id={BATTERY}>
      <Row
        title={t("mobileGeneralBatteryOpt")}
        value={battery.value() === null ? undefined : t(free() ? "mobileGeneralBatteryUnrestricted" : "mobileNotifReadoutOn")}
        description={t(free() ? "appBatteryFreeDetail" : "appBatteryHint")}
        accessory={free() ? "none" : "external"}
        busy={busy()}
        onPress={free() ? undefined : () => void change()}
        testID="battery"
      />
    </SettingItem>
  );
}
