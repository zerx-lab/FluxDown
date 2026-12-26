// 应用自己的设置，以及「下载」「系统」里由这台设备负责的几页。次序与电脑端设置相同。
import { launch } from "../../../bridge";
import { t } from "../../../i18n";
import { registerSettingsPage, registerSheet, type SettingsKeyword, UPDATE_PAGE } from "../../../shell";
import { appearance, prefs } from "../../../store";
import { ACCENT_SCHEME_KEY } from "../../../theme";
import { onThisPhone } from "../../downloads/actions/files";
import { AboutPage } from "./AboutPage";
import { WALLPAPER_KEY } from "./AccentPicker";
import {
  AppearancePage,
  ICON_PACK,
  STATUS_FILTER,
  TEXT_SIZE,
  THEME_MODE,
  themeValue,
} from "./AppearancePage";
import { CapturePage, DEFAULT_LINKS, READ_CLIPBOARD, TILE } from "./CapturePage";
import { CaptureRuleSheet, DeviceRulesPage, deviceRulesValue } from "./CaptureRules";
import { DiagnosticsPage, EXPORT_LOGS, SHARED_LOGS } from "./DiagnosticsPage";
import { onAndroid } from "./device";
import { exportOn, ExportPage, MODE, TREE, TREE_LABEL } from "./ExportPage";
import { followExports } from "./exports";
import {
  ANALYTICS,
  AUTO_RESUME,
  DELETE_BEHAVIOR,
  GeneralPage,
  KEEP_AWAKE,
  OPEN_STATUS,
  SIZE_UNITS,
  SPEED_UNIT,
} from "./GeneralPage";
import { LANGUAGE, LanguagePage, languageValue } from "./LanguagePage";
import {
  BATTERY,
  BUTTONS,
  BUTTONS_TITLE,
  COMPLETE,
  CONTINUE,
  FAILED,
  LIVE_UPDATE,
  NotificationsPage,
  PERMISSION,
  SOUND_ONLY,
  TASK_CARDS,
} from "./NotificationsPage";
import { followAppUpdate, selfUpdating, updateWaiting } from "./update";
import { AUTO_CHECK, CHANNEL, UpdatePage, WIFI_ONLY } from "./UpdatePage";

/** 逗号分隔的别名，都定位到同一项。 */
const aliases = (text: string, focus?: string): SettingsKeyword[] => text.split(",").map((each) => ({ text: each, focus }));

/** 登记本域的页面与扩展点。 */
export function register(): void {
  followAppUpdate();
  followExports();
  registerSheet("captureRule", CaptureRuleSheet, { hostScoped: true });
  registerApp();
  registerDownload();
  registerSystem();
}

function registerApp(): void {
  registerSettingsPage({
    id: "general",
    scope: "app",
    group: "app",
    order: 1,
    title: () => t("setPageGeneral"),
    icon: "sliders-horizontal",
    keywords: () => [
      { text: t("setFileSizeUnits"), focus: SIZE_UNITS },
      { text: t("mobileSpeedUnit"), focus: SPEED_UNIT },
      ...aliases("Mbps,MB/s,bit", SPEED_UNIT),
      { text: t("setAutoResumeOnStart"), focus: AUTO_RESUME },
      { text: t("appHabitsFilter"), focus: OPEN_STATUS },
      { text: t("appHabitsAwake"), focus: KEEP_AWAKE },
      { text: t("appHabitsDelete"), focus: DELETE_BEHAVIOR },
      { text: t("setAnalyticsEnabled"), focus: ANALYTICS },
      { text: t("appHabitsGestures") },
    ],
    component: GeneralPage,
  });
  registerSettingsPage({
    id: "language",
    scope: "app",
    parent: "general",
    order: 1,
    title: () => t("language"),
    icon: "languages",
    // 看不懂当前语言的人也要能搜到。
    keywords: () => aliases("Language,语言,語言,言語,언어,Sprache,Langue,Idioma,Язык", LANGUAGE),
    value: languageValue,
    component: LanguagePage,
  });
  registerSettingsPage({
    id: "appearance",
    scope: "app",
    group: "app",
    order: 2,
    title: () => t("setPageAppearance"),
    icon: "palette",
    keywords: () => [
      { text: t("setThemeMode"), focus: THEME_MODE },
      ...aliases(t("appAppearanceAliases"), THEME_MODE),
      { text: t("setThemeColor"), focus: ACCENT_SCHEME_KEY },
      ...(appearance.wallpaper() !== null ? [{ text: t("mobileDynamicColor"), focus: WALLPAPER_KEY }] : []),
      { text: t("setFileIconPack"), focus: ICON_PACK },
      { text: t("mobileSystemTextSize"), focus: TEXT_SIZE },
      { text: t("appStatusFilter"), focus: STATUS_FILTER },
    ],
    value: themeValue,
    component: AppearancePage,
  });
  registerSettingsPage({
    id: "notify",
    scope: "app",
    group: "app",
    order: 3,
    title: () => t("appNotifyTitle"),
    icon: "bell",
    keywords: () => [
      { text: t("mobileNotifPermTitle"), focus: PERMISSION },
      { text: t("notifyOnComplete"), focus: COMPLETE },
      { text: t("notifyOnFailure"), focus: FAILED },
      { text: t(BUTTONS_TITLE), focus: BUTTONS },
      ...(onAndroid
        ? [
            { text: t("appNotifySoundOnly"), focus: SOUND_ONLY },
            { text: t("appNotifyTaskCards"), focus: TASK_CARDS },
            { text: t("appNotifyLive"), focus: LIVE_UPDATE },
            ...aliases(t("appNotifyLiveAliases"), LIVE_UPDATE),
            { text: t("mobileGeneralBatteryOpt"), focus: BATTERY },
          ]
        : [{ text: t("mobileGeneralBgContinue"), focus: CONTINUE }, ...aliases(t("appBackgroundAliases"), CONTINUE)]),
    ],
    component: NotificationsPage,
  });
}

function registerDownload(): void {
  registerSettingsPage({
    id: "deviceRules",
    scope: "host",
    parent: "files",
    order: 2,
    title: () => t("setSubDeviceRules"),
    icon: "monitor-smartphone",
    keywords: () => [{ text: t("appCaptureRules") }],
    value: deviceRulesValue,
    component: DeviceRulesPage,
  });
  if (!onAndroid) return;
  registerSettingsPage({
    id: "capture",
    scope: "app",
    group: "download",
    order: 1,
    title: () => t("setPageCapture"),
    icon: "app-window",
    keywords: () => [
      { text: t("appCaptureTitle") },
      { text: t("appCaptureDefault"), focus: DEFAULT_LINKS },
      { text: t("appCaptureClipboard"), focus: READ_CLIPBOARD },
      { text: t("appCaptureTile"), focus: TILE },
      ...aliases("Firefox,Edge,Chrome"),
    ],
    component: CapturePage,
  });
  registerSettingsPage({
    id: "export",
    scope: "app",
    parent: "files",
    order: 3,
    title: () => t("appCopyTitle"),
    icon: "folder-output",
    keywords: () => [
      { text: t("appCopyFolder"), focus: TREE },
      ...aliases(t("appCopyAliases"), TREE),
      { text: t("appCopyMode"), ...(exportOn() ? { focus: MODE } : { focus: TREE, note: t("appCopyFolderFirst") }) },
    ],
    available: () => (onThisPhone() ? null : t("appCopyLocalOnly")),
    value: () => (exportOn() ? prefs.get(TREE_LABEL, "") : t("mobileNotifReadoutOff")),
    component: ExportPage,
  });
}

function registerSystem(): void {
  registerSettingsPage({
    id: "doctor",
    scope: "app",
    group: "system",
    order: 3,
    title: () => t("setPageDoctor"),
    icon: "activity",
    keywords: () => [
      { text: t("logExport"), focus: EXPORT_LOGS },
      { text: t("mobileDiagShareReport") },
      { text: t("feedbackTitle") },
      ...(onAndroid ? [{ text: t("appSharedLogs"), focus: SHARED_LOGS }] : []),
    ],
    component: DiagnosticsPage,
  });
  registerSettingsPage({
    id: "about",
    scope: "app",
    group: "system",
    order: 4,
    title: () => t("setPageAbout"),
    icon: "info",
    keywords: () => [
      { text: t("currentVersion") },
      { text: t("mobilePrivacyPolicy") },
      { text: t("mobileOpenSource") },
      { text: t("officialWebsite") },
    ],
    value: () => (updateWaiting() ? t("updateTitleAvailable") : undefined),
    component: AboutPage,
  });
  registerSettingsPage({
    id: UPDATE_PAGE,
    scope: "app",
    parent: "about",
    order: 1,
    title: () => t("mobileUpdateChannelName"),
    icon: "refresh-cw",
    keywords: () => [
      { text: t("checkUpdate") },
      ...(selfUpdating
        ? [
            { text: t("autoCheckUpdate"), focus: AUTO_CHECK },
            { text: t("mobileUpdateWifiOnly"), focus: WIFI_ONLY },
            { text: t("updateChannel"), focus: CHANNEL },
          ]
        : []),
    ],
    value: () => (updateWaiting() ? t("updateTitleAvailable") : `v${launch.appVersion}`),
    component: UpdatePage,
  });
}
