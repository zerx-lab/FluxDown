// 这台设备上的应用设置。
import { launch } from "../../../bridge";
import { t } from "../../../i18n";
import { CAPTURE_DEVICE_RULES_PREF } from "../../../shared/settings";
import { registerSettingsPage, registerSheet, type SettingsKeyword, UPDATE_PAGE } from "../../../shell";
import { appearance, prefs } from "../../../store";
import { ACCENT_SCHEME_KEY } from "../../../theme";
import { onThisPhone } from "../../downloads/actions/files";
import { AboutPage, ANALYTICS } from "./AboutPage";
import { WALLPAPER_KEY } from "./AccentPicker";
import {
  AppearancePage,
  ICON_PACK,
  SIZE_UNITS,
  SPEED_UNIT,
  STATUS_FILTER,
  TEXT_SIZE,
  THEME_MODE,
  themeValue,
} from "./AppearancePage";
import {
  AUTO_CATEGORY,
  CapturePage,
  captureTitle,
  DEFAULT_LINKS,
  READ_CLIPBOARD,
  SILENT,
  SKIP_CHOICES,
  TILE,
} from "./CapturePage";
import { CaptureRuleSheet } from "./CaptureRules";
import { DiagnosticsPage, EXPORT_LOGS, SHARED_LOGS } from "./DiagnosticsPage";
import { onAndroid } from "./device";
import { exportOn, ExportPage, MODE, TREE, TREE_LABEL } from "./ExportPage";
import { followExports } from "./exports";
import { DELETE_BEHAVIOR, HabitsPage, KEEP_AWAKE, OPEN_STATUS } from "./HabitsPage";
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
  registerLook();
  registerBehavior();
  registerSystem();
}

function registerLook(): void {
  registerSettingsPage({
    id: "appearance",
    scope: "app",
    group: "look",
    order: 1,
    title: () => t("settingsCatAppearance"),
    icon: "palette",
    keywords: () => [
      { text: t("themeMode"), focus: THEME_MODE },
      ...aliases(t("appAppearanceAliases"), THEME_MODE),
      { text: t("themeColor"), focus: ACCENT_SCHEME_KEY },
      ...(appearance.wallpaper() !== null ? [{ text: t("mobileDynamicColor"), focus: WALLPAPER_KEY }] : []),
      { text: t("fileIconPack"), focus: ICON_PACK },
      { text: t("mobileSystemTextSize"), focus: TEXT_SIZE },
      { text: t("fileSizeUnits"), focus: SIZE_UNITS },
      { text: t("mobileSpeedUnit"), focus: SPEED_UNIT },
      ...aliases("Mbps,MB/s,bit", SPEED_UNIT),
      { text: t("appStatusFilter"), focus: STATUS_FILTER },
    ],
    value: themeValue,
    component: AppearancePage,
  });
  registerSettingsPage({
    id: "language",
    scope: "app",
    group: "look",
    order: 2,
    title: () => t("language"),
    icon: "languages",
    // 看不懂当前语言的人也要能搜到。
    keywords: () => aliases("Language,语言,語言,言語,언어,Sprache,Langue,Idioma,Язык", LANGUAGE),
    value: languageValue,
    component: LanguagePage,
  });
}

function registerBehavior(): void {
  registerSettingsPage({
    id: "notifications",
    scope: "app",
    group: "behavior",
    order: 1,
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
  registerSettingsPage({
    id: "browser",
    scope: "app",
    group: "behavior",
    order: 2,
    title: captureTitle,
    icon: "globe",
    keywords: () => [
      { text: t("silentDownload"), focus: SILENT },
      { text: t("silentAutoCategory"), focus: AUTO_CATEGORY },
      { text: t("silentSkipSelection"), focus: SKIP_CHOICES },
      { text: t("appCaptureRules"), focus: CAPTURE_DEVICE_RULES_PREF },
      ...(onAndroid
        ? [
            { text: t("appCaptureDefault"), focus: DEFAULT_LINKS },
            { text: t("appCaptureClipboard"), focus: READ_CLIPBOARD },
            { text: t("appCaptureTile"), focus: TILE },
            ...aliases("Firefox,Edge,Chrome"),
          ]
        : []),
    ],
    component: CapturePage,
  });
  registerSettingsPage({
    id: "gestures",
    scope: "app",
    group: "behavior",
    order: 3,
    title: () => t("appHabitsTitle"),
    icon: "hand",
    keywords: () => [
      { text: t("appHabitsDelete"), focus: DELETE_BEHAVIOR },
      { text: t("appHabitsFilter"), focus: OPEN_STATUS },
      { text: t("appHabitsAwake"), focus: KEEP_AWAKE },
    ],
    component: HabitsPage,
  });
  if (!onAndroid) return;
  registerSettingsPage({
    id: "export",
    scope: "app",
    group: "behavior",
    order: 4,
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
    id: UPDATE_PAGE,
    scope: "app",
    group: "system",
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
  registerSettingsPage({
    id: "diagnostics",
    scope: "app",
    group: "system",
    order: 2,
    title: () => t("settingsCatDoctor"),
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
    order: 3,
    title: () => t("settingsCatAbout"),
    icon: "info",
    keywords: () => [
      { text: t("currentVersion") },
      { text: t("analyticsEnabled"), focus: ANALYTICS },
      { text: t("mobilePrivacyPolicy") },
      { text: t("mobileOpenSource") },
      { text: t("officialWebsite") },
    ],
    component: AboutPage,
  });
}
