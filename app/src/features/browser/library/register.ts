// 登记浏览器设置页，并让历史在应用退到后台前存好。
import { t } from "../../../i18n";
import { registerSettingsPage, type SettingsKeyword } from "../../../shell";
import { ENGINES } from "../address";
import { COMMUNITY_RULES, VIDEO_BUTTON } from "../rules/sync";
import { PAGE_SCRIPTS } from "../scripts/controls";
import { CLEAR_ON_EXIT } from "./clearing";
import { SEARCH_ENGINE, searchEngine } from "./engine";
import { saveVisitsInBackground } from "./history";
import { BROWSER_ICON, BrowserSettingsPage, CLEAR_NOW, DEFAULT_BROWSER, POPUPS, THIRD_PARTY_COOKIES } from "./SettingsPage";

/** 设置页的 id：`router.push({ name: "settings", page: BROWSER_SETTINGS_PAGE })`。 */
export const BROWSER_SETTINGS_PAGE = "webBrowser";

const aliases = (text: string, focus: string): SettingsKeyword[] => text.split(",").map((each) => ({ text: each, focus }));

/** 由浏览器域的 `register()` 调用。`available`：这台手机有没有可用的系统 WebView，没有时设置页不出现。 */
export function registerLibrary(available: () => boolean): void {
  saveVisitsInBackground();
  registerSettingsPage({
    id: BROWSER_SETTINGS_PAGE,
    scope: "app",
    group: "app",
    order: 4,
    title: () => t("appBrowserSettings"),
    icon: "globe",
    keywords: () => [
      { text: t("appBrowserDefault"), focus: DEFAULT_BROWSER },
      { text: t("appBrowserIcon"), focus: BROWSER_ICON },
      { text: t("appBrowserEngine"), focus: SEARCH_ENGINE },
      ...aliases(Object.values(ENGINES).map((engine) => t(engine.label)).join(","), SEARCH_ENGINE),
      { text: t("appBrowserVideoButton"), focus: VIDEO_BUTTON },
      { text: t("appBrowserCommunityRules"), focus: COMMUNITY_RULES },
      { text: t("appBrowserScripts"), focus: PAGE_SCRIPTS },
      { text: t("appBrowserThirdParty"), focus: THIRD_PARTY_COOKIES },
      { text: t("appBrowserPopups"), focus: POPUPS },
      { text: t("appBrowserClearOnExit"), focus: CLEAR_ON_EXIT },
      { text: t("appBrowserClearNow"), focus: CLEAR_NOW },
      ...aliases(t("appBrowserClearAliases"), CLEAR_NOW),
    ],
    shown: available,
    value: () => t(ENGINES[searchEngine()].label),
    component: BrowserSettingsPage,
  });
}
