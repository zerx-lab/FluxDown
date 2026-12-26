// 应用更新（CONTRACT §3.9）：安卓完整版在应用内下载、交给系统安装；其余写明去哪里更新。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { launch } from "../../../bridge";
import { t } from "../../../i18n";
import { openOutside, usePageActive, usePageState } from "../../../shell";
import { prefs } from "../../../store";
import { Banner, Button, Card, Disclosure, Page, ProgressLine, Row, Section, Segmented, Spinner, Text } from "../../../ui";
import { ReleaseNotes } from "../../devices/ReleaseNotes";
import { SettingItem } from "./focus";
import { LINKS } from "./links";
import { PrefSwitch, Problem } from "./rows";
import { loadUpdate, selfUpdating, setUpdateChannel, updateFailure, updateRunning, updateStatus } from "./update";
import { type UpdateView, updateView } from "./updateView";

export const AUTO_CHECK = "mobile.update_auto_check";
export const WIFI_ONLY = "mobile.update_wifi_only";
export const CHANNEL = "mobile.update_channel";

export function UpdatePage(): JSX.Element {
  return (
    <Page title={t("mobileUpdateChannelName")} variant="pushed">
      {selfUpdating ? <SelfUpdate /> : <ManagedUpdate />}
    </Page>
  );
}

function SelfUpdate(): JSX.Element {
  const active = usePageActive();
  effect(() => {
    if (active()) untracked(() => void loadUpdate());
  });
  const view = () => {
    const now = updateStatus();
    return now === null ? null : updateView(now, updateRunning());
  };
  return (
    <>
      <If when={view()}>
        {(shown) => (
          <If when={shown().failed} else={<StatusCard view={shown()} />}>
            <Banner tone="error" title={shown().title} message={shown().detail} detail={shown().raw} actions={shown().actions} />
          </If>
        )}
      </If>
      <Problem text={updateFailure()} />
      <Notes />
      <Section title={t("appUpdateAutomatic")}>
        <PrefSwitch name={AUTO_CHECK} initial title={t("autoCheckUpdate")} description={t("appUpdateAutoCheckDetail")} />
        <PrefSwitch
          name={WIFI_ONLY}
          initial
          title={t("mobileUpdateWifiOnly")}
          description={t(prefs.get(AUTO_CHECK, true) ? "mobileUpdateWifiOnlyDesc" : "appUpdateWifiOnlyIdle")}
          readOnly={!prefs.get(AUTO_CHECK, true)}
        />
      </Section>
      <Channel />
    </>
  );
}

/** 当前版本始终在最上面，下面是这一刻的状态与动作。 */
function StatusCard(props: { view: UpdateView }): JSX.Element {
  return (
    <Card padding="md" testID="update-status">
      <View class="flex-row items-start gap-3">
        <View class="min-w-0 flex-1 gap-1" accessibilityLiveRegion="polite">
          <Text variant="meta" tone="muted" numeric>
            {t("appUpdateCurrent", { version: launch.appVersion })}
          </Text>
          <Text variant="heading" numeric>
            {props.view.title}
          </Text>
          <If when={props.view.detail}>
            {(detail) => (
              <Text variant="meta" tone="muted" numeric>
                {detail()}
              </Text>
            )}
          </If>
        </View>
        <If when={props.view.busy}>
          <Spinner size={24} accessibilityLabel={null} />
        </If>
      </View>
      <If when={props.view.progress !== undefined}>
        <ProgressLine value={props.view.progress ?? 0} accessibilityLabel={props.view.title} />
      </If>
      <If when={props.view.actions.length > 0}>
        <View class="gap-2 self-stretch">
          <Each of={props.view.actions} key={(action) => action.label}>
            {(action, index) => (
              <Button
                block
                variant={index() === 0 && props.view.progress === undefined ? "primary" : "secondary"}
                label={action().label}
                icon={action().icon}
                busy={action().busy}
                onPress={() => action().onPress()}
              />
            )}
          </Each>
        </View>
      </If>
    </Card>
  );
}

/** 有新版本时直接展开：决定要不要更新靠它。 */
function Notes(): JSX.Element {
  const open = usePageState("notes", () => true);
  const notes = () => (updateStatus()?.hasUpdate ? (updateStatus()?.notes ?? []) : []);
  return (
    <If when={notes().length > 0}>
      <Disclosure title={t("mobileUpdateNotesTitle")} open={open()} onOpenChange={(next) => open.set(next)}>
        <Card padding="md">
          <ReleaseNotes notes={notes()} />
        </Card>
      </Disclosure>
    </If>
  );
}

function Channel(): JSX.Element {
  /** 换渠道时外壳会立即检查，等它回答期间先显示新的选择。 */
  const wanted = signal<string | null>(null);
  const change = async (channel: string) => {
    wanted.set(channel);
    await setUpdateChannel(channel);
    wanted.set(null);
  };
  return (
    <SettingItem id={CHANNEL}>
      <Section title={t("updateChannel")} description={t("setUpdateChannelDesc")} plain>
        <Segmented
          options={[
            { key: "stable", label: t("updateChannelStable") },
            { key: "frontier", label: t("updateChannelFrontier") },
          ]}
          selected={wanted() ?? updateStatus()?.channel ?? "stable"}
          onSelect={(channel) => void change(channel)}
          disabled={updateStatus() === null || updateRunning() !== null}
          accessibilityLabel={t("updateChannel")}
        />
      </Section>
    </SettingItem>
  );
}

/** 商店版与侧载版不能替换自己：写明在哪里更新。 */
function ManagedUpdate(): JSX.Element {
  const store = launch.flavor === "store";
  return (
    <>
      <Section footer={t(store ? "appUpdateFromStore" : "appUpdateSideload")}>
        <Row title={t("currentVersion")} value={`v${launch.appVersion}`} />
      </Section>
      <If when={!store}>
        <Button block label={t("updateFailedOpenSite")} icon="external-link" onPress={() => void openOutside(LINKS.site)} />
      </If>
    </>
  );
}
