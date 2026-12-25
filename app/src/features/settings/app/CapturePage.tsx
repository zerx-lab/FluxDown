// 浏览器接管：别的应用怎样把下载交过来、收到后怎样处理。
// 登记为外部下载器、磁贴与读剪贴板只有安卓有；iOS 只经链接唤起，页名也随之不同。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { native } from "../../../bridge";
import { t } from "../../../i18n";
import { CAPTURE_DEVICE_RULES_PREF } from "../../../shared/settings";
import { reasonOf, usePageHost } from "../../../shell";
import { hosts, session } from "../../../store";
import { Page, Row, Section } from "../../../ui";
import { onThisPhone } from "../../downloads/actions/files";
import { HostPart, hostUnknown } from "../HostSettings";
import { ToggleSetting } from "../services/rows";
import { CaptureRules } from "./CaptureRules";
import { onAndroid, openSystemSettings } from "./device";
import { SettingItem } from "./focus";
import { HostMissing, lines, PrefSwitch, useHostNote } from "./rows";

export const SILENT = "download.silent_download";
export const AUTO_CATEGORY = "download.silent_auto_category";
export const SKIP_CHOICES = "download.silent_skip_selection";
export const READ_CLIPBOARD = "mobile.clipboard_on_new";
/** 由系统管理、没有对应偏好的两项。 */
export const DEFAULT_LINKS = "default_links";
export const TILE = "quick_settings_tile";

export const captureTitle = (): string => t(onAndroid ? "appCaptureTitle" : "appCaptureTitleIos");

/** 「免打扰下载」对别的主机多一层后果：浏览器的登录状态不经确认就离开这部手机。 */
export const silentSignInNote = (): string | undefined =>
  onThisPhone() ? undefined : t("appCaptureSilentSignIn", { host: hosts.name(session.hostId()) });

export function CapturePage(): JSX.Element {
  return (
    <Page title={captureTitle()} variant="pushed">
      <If when={onAndroid}>
        <Browsers />
      </If>
      <HostPart>{() => <Handling />}</HostPart>
      <If when={onAndroid}>
        <Shortcuts />
      </If>
    </Page>
  );
}

function Browsers(): JSX.Element {
  return (
    <Section title={t("appCaptureBrowsers")}>
      <Row title={t("appCaptureExtension")} description={t("appCaptureExtensionDetail")} />
      <Row title="Firefox" description={t("appCaptureFirefoxDetail")} />
      <Row title={t("appCaptureShare")} description={t("appCaptureShareDetail")} />
      <SettingItem id={DEFAULT_LINKS}>
        <Row
          title={t("appCaptureDefault")}
          description={t("appCaptureDefaultDetail")}
          accessory="external"
          onPress={() => void openSystemSettings("defaultLinks")}
          testID="capture-default"
        />
      </SettingItem>
    </Section>
  );
}

/** 收到后怎样处理，都存在当前主机上。 */
function Handling(): JSX.Element {
  return (
    <If
      when={!hostUnknown()}
      else={
        <Section title={t("appCaptureArrival")}>
          <HostMissing id={[SILENT, AUTO_CATEGORY, SKIP_CHOICES, CAPTURE_DEVICE_RULES_PREF]} />
        </Section>
      }
    >
      <Arrival />
      <CaptureRules />
    </If>
  );
}

function Arrival(): JSX.Element {
  const { settings } = usePageHost();
  const note = useHostNote(SILENT, AUTO_CATEGORY, SKIP_CHOICES);
  const silent = () => settings.flag(SILENT);
  return (
    <Section title={t("appCaptureArrival")} description={note()}>
      <ToggleSetting
        name={SILENT}
        title={t("silentDownload")}
        description={lines(t("appCaptureSilentDetail"), silentSignInNote())}
      />
      <ToggleSetting
        name={AUTO_CATEGORY}
        title={t("silentAutoCategory")}
        description={t(silent() ? "appCaptureAutoCategoryDetail" : "appCaptureNeedsSilent")}
        disabled={!silent()}
      />
      <ToggleSetting
        name={SKIP_CHOICES}
        title={t("silentSkipSelection")}
        description={t(silent() ? "appCaptureSkipDetail" : "appCaptureNeedsSilent")}
        disabled={!silent()}
      />
    </Section>
  );
}

function Shortcuts(): JSX.Element {
  return (
    <Section title={t("appCaptureCopied")}>
      <PrefSwitch
        name={READ_CLIPBOARD}
        initial={false}
        title={t("appCaptureClipboard")}
        description={t("appCaptureClipboardDetail")}
      />
      <TileRow />
    </Section>
  );
}

/** 系统支持时直接请求添加；旧系统，或用户没有同意时，写出手动添加的步骤。 */
function TileRow(): JSX.Element {
  const state = signal<"idle" | "asking" | "added" | "manual">("idle");
  const failure = signal<string | null>(null);
  const add = async () => {
    if (untracked(state) === "asking") return;
    state.set("asking");
    failure.set(null);
    try {
      const { result } = await native.tile.request();
      state.set(result === "added" || result === "alreadyAdded" ? "added" : "manual");
    } catch (error) {
      failure.set(reasonOf(error));
      state.set("manual");
    }
  };
  const detail = () => {
    const name = t("appTileDownloadCopied");
    return state() === "manual" ? t("appCaptureTileManual", { name }) : t("appCaptureTileDetail");
  };
  return (
    <SettingItem id={TILE}>
      <Row
        title={t("appCaptureTile")}
        description={detail()}
        value={state() === "added" ? t("appCaptureTileAdded") : undefined}
        accessory="none"
        busy={state() === "asking"}
        error={failure()}
        onPress={state() === "added" ? undefined : () => void add()}
        testID="capture-tile"
      />
    </SettingItem>
  );
}
