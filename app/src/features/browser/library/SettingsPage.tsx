// 内置浏览器的设置：搜索引擎、资源识别、插件页面脚本、拦截与清除，都只存在这部手机上。
import type { JSX } from "nsh";
import { batch, effect, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { type BrowserEntry, native } from "../../../bridge";
import { t } from "../../../i18n";
import { appVisible, confirm, reasonOf, toast, usePageActive } from "../../../shell";
import { prefs } from "../../../store";
import { Button, Card, Checkbox, Page, Row, Section, Text } from "../../../ui";
import { SettingItem } from "../../settings/app/focus";
import { OptionList, PrefSwitch, Problem } from "../../settings/app/rows";
import { ENGINE_IDS, type EngineId, ENGINES } from "../address";
import { COMMUNITY_RULES, VIDEO_BUTTON } from "../rules/sync";
import { ScriptsSection } from "../scripts/controls";
import { CLEAR_ON_EXIT, clearBrowsing, type ClearChoice } from "./clearing";
import { SEARCH_ENGINE, searchEngine } from "./engine";
import { loadVisits, visits } from "./history";

/** 外壳读这两个键，缺省都是拦截（CONTRACT §3.11）。 */
export const THIRD_PARTY_COOKIES = "mobile.browser_third_party_cookies";
export const POPUPS = "mobile.browser_popups";
/** 「清除浏览数据」没有对应的偏好。 */
export const CLEAR_NOW = "browser_clear_now";

/** 状态在系统里，没有对应的偏好。 */
export const DEFAULT_BROWSER = "browser_default";
export const BROWSER_ICON = "browser_icon";

export function BrowserSettingsPage(): JSX.Element {
  return (
    <Page title={t("appBrowserSettings")} variant="pushed">
      <SystemEntry />
      <Engine />
      <Section title={t("appBrowserSniffing")}>
        <PrefSwitch name={VIDEO_BUTTON} initial={true} title={t("appBrowserVideoButton")} description={t("appBrowserVideoButtonDetail")} />
        <PrefSwitch name={COMMUNITY_RULES} initial={true} title={t("appBrowserCommunityRules")} description={t("appBrowserCommunityRulesDetail")} />
      </Section>
      <ScriptsSection />
      <Section title={t("appAboutPrivacy")}>
        <PrefSwitch name={THIRD_PARTY_COOKIES} initial={false} title={t("appBrowserThirdParty")} description={t("appBrowserThirdPartyDetail")} />
        <PrefSwitch name={POPUPS} initial={false} title={t("appBrowserPopups")} description={t("appBrowserPopupsDetail")} />
        <PrefSwitch name={CLEAR_ON_EXIT} initial={false} title={t("appBrowserClearOnExit")} description={t("appBrowserClearOnExitDetail")} />
      </Section>
      <ClearNow />
    </Page>
  );
}

/** 默认浏览器与桌面图标。用户可能在系统设置里改，每次回到这一页都重新读。 */
function SystemEntry(): JSX.Element {
  const entry = signal<BrowserEntry | null>(null);
  /** 读当前状态失败也写在这一行。 */
  const browserFailure = signal<string | null>(null);
  const iconFailure = signal<string | null>(null);
  const active = usePageActive();
  const follow = async (failure: typeof browserFailure, change: () => Promise<BrowserEntry>) => {
    failure.set(null);
    try {
      entry.set(await change());
    } catch (error) {
      failure.set(reasonOf(error));
    }
  };
  effect(() => {
    if (active() && appVisible()) untracked(() => void follow(browserFailure, native.browser.entry));
  });
  return (
    <Section title={t("appBrowserSystem")}>
      <SettingItem id={DEFAULT_BROWSER}>
        <Row
          title={t("appBrowserDefault")}
          description={entry()?.isDefault ? t("appBrowserIsDefault") : t("appBrowserDefaultDetail")}
          accessory={entry()?.isDefault ? "check" : "chevron"}
          readOnly={entry()?.isDefault === true}
          onPress={() => void follow(browserFailure, native.browser.requestDefault)}
          error={browserFailure()}
          testID={DEFAULT_BROWSER}
        />
      </SettingItem>
      <SettingItem id={BROWSER_ICON}>
        <Row
          title={t("appBrowserIcon")}
          description={t("appBrowserIconDetail")}
          toggle={{ checked: entry()?.icon === true, onChange: (on) => void follow(iconFailure, () => native.browser.setIcon({ on })) }}
          readOnly={entry() === null}
          error={iconFailure()}
          testID={BROWSER_ICON}
        />
      </SettingItem>
    </Section>
  );
}

function Engine(): JSX.Element {
  const failed = signal(false);
  const choose = async (id: EngineId) => {
    failed.set(false);
    if (!(await prefs.save(SEARCH_ENGINE, id))) failed.set(true);
  };
  return (
    <SettingItem id={SEARCH_ENGINE}>
      <OptionList
        title={t("appBrowserEngine")}
        description={t("appBrowserEngineDetail")}
        options={ENGINE_IDS.map((id) => ({ id, label: t(ENGINES[id].label) }))}
        selected={searchEngine()}
        onSelect={(id) => void choose(id)}
        error={failed() ? t("appSaveFailed") : null}
        testID={SEARCH_ENGINE}
      />
    </SettingItem>
  );
}

function ClearNow(): JSX.Element {
  // 还没进过浏览器时历史没有读，读完才知道有几条。
  void loadVisits();
  // 登录状态丢了要重新登录，默认不选。
  const choice = signal<ClearChoice>({ history: true, sites: false, cache: true });
  const busy = signal(false);
  const failure = signal<string | null>(null);
  const none = () => !Object.values(choice()).includes(true);
  const pick = (part: Partial<ClearChoice>) => choice.update((before) => ({ ...before, ...part }));

  const clear = async () => {
    const chosen = untracked(choice);
    const answer = await confirm({
      title: t("appBrowserClearAsk"),
      message: [chosen.sites ? t("appBrowserDataSitesDetail") : "", t("appBrowserClearAskMessage")].filter(Boolean).join("\n"),
      actions: [{ id: "clear", label: t("backdropImageClear"), destructive: true }],
    });
    if (answer === null) return;
    batch(() => {
      busy.set(true);
      failure.set(null);
    });
    try {
      await clearBrowsing(chosen);
      Haptics.notification("success");
      toast.show({ text: t("appBrowserCleared") });
    } catch (error) {
      Haptics.notification("error");
      failure.set(reasonOf(error));
    } finally {
      busy.set(false);
    }
  };

  return (
    <SettingItem id={CLEAR_NOW}>
      <Section title={t("appBrowserClearNow")} plain>
        <Card>
          <View class="py-1">
            <Choice
              label={t("appBrowserDataHistory")}
              detail={t("appBrowserDataHistoryDetail", { n: visits().length })}
              checked={choice().history}
              onChange={(history) => pick({ history })}
              testID="clear-history"
            />
            <Choice
              label={t("appBrowserDataSites")}
              detail={t("appBrowserDataSitesDetail")}
              checked={choice().sites}
              onChange={(sites) => pick({ sites })}
              testID="clear-sites"
            />
            <Choice
              label={t("appBrowserDataCache")}
              detail={t("appBrowserDataCacheDetail")}
              checked={choice().cache}
              onChange={(cache) => pick({ cache })}
              testID="clear-cache"
            />
          </View>
        </Card>
        <Button
          variant="secondary"
          block
          label={t("appBrowserClearSelected")}
          disabled={none()}
          busy={busy()}
          onPress={() => void clear()}
          testID="clear-selected"
        />
        <Problem text={failure()} />
      </Section>
    </SettingItem>
  );
}

/** 要清除的一项，说明写在下面、与文字对齐。 */
function Choice(props: { label: string; detail: string; checked: boolean; onChange: (checked: boolean) => void; testID: string }): JSX.Element {
  return (
    <View class="px-4 pb-2">
      <Checkbox label={props.label} checked={props.checked} onChange={props.onChange} testID={props.testID} />
      <Text variant="meta" tone="muted" class="-mt-1 pl-9">
        {props.detail}
      </Text>
    </View>
  );
}
