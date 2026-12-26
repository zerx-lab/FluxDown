// 设置首页与 `settings` 路由（DESIGN §9）。内容全部来自登记表，这里不认识具体的页。
import type { JSX } from "nsh";
import { computed, untracked } from "nsh";
import { t } from "../../i18n";
import {
  HostBanner,
  HostTag,
  registerRoute,
  registerTab,
  router,
  type Routes,
  SETTINGS_GROUPS,
  type SettingsGroup,
  type SettingsPageEntry,
  settingsPage,
  settingsPages,
  usePageState,
} from "../../shell";
import { type ButtonAction, EmptyState, Page, SearchField, Section } from "../../ui";
import { AccountCard } from "./app/AccountCard";
import { SettingsFocus } from "./app/focus";
import { hostScope } from "./app/rows";
import { openFirst, SettingsResults } from "./app/SettingsSearch";
import { updateWaiting } from "./app/update";
import { HostSettings } from "./HostSettings";
import { PageRow } from "./PageRow";
import { groupTitle } from "./place";
import { type Unavailable, unavailable } from "./unavailable";

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerTab("settings", { page: SettingsHome, badge: updateWaiting });
  registerRoute("settings", SettingsRoute);
}

function SettingsHome(): JSX.Element {
  const query = usePageState("query", () => "");
  const groups = computed(() => {
    const pages = settingsPages();
    return SETTINGS_GROUPS.map((group) => ({ group, entries: pages.filter((entry) => entry.group === group) })).filter(
      ({ entries }) => entries.length > 0,
    );
  });
  return (
    <Page title={t("settings")} tag={<HostTag />} banner={<HostBanner />}>
      <SearchField
        value={query()}
        onChange={(value) => query.set(value)}
        placeholder={t("appSettingsSearch")}
        onSubmit={() => openFirst(untracked(query))}
        testID="settings-search"
      />
      <If when={query().trim() === ""} else={<SettingsResults query={query()} />}>
        <AccountCard />
        <Each of={groups()} key={({ group }) => group}>
          {(each) => <Group group={each().group} entries={each().entries} />}
        </Each>
      </If>
    </Page>
  );
}

/** 一组分类。连着别的主机时，标题下写明存在哪台主机上，只管这台设备的几页在行里注明。 */
function Group(props: { group: SettingsGroup; entries: readonly SettingsPageEntry[] }): JSX.Element {
  const scope = () => (props.entries.some((entry) => entry.scope === "host") ? hostScope() : undefined);
  return (
    <Section title={groupTitle(props.group)} description={scope()} testID={`settings-group-${props.group}`}>
      <Each of={props.entries} key={(entry) => entry.id}>
        {(entry) => (
          <PageRow
            entry={entry()}
            description={scope() !== undefined && entry().scope === "app" ? t("appSettingOnDevice") : undefined}
          />
        )}
      </Each>
    </Section>
  );
}

/** 按 id 打开登记过的页。 */
function SettingsRoute(props: { params: Routes["settings"] }): JSX.Element {
  const entry = untracked(() => settingsPage(props.params.page));
  if (entry === undefined) {
    return (
      <Page title={t("settings")} variant="pushed">
        <EmptyState icon="circle-question-mark" title={t("appMissingTitle")} message={t("appMissingMessage")} />
      </Page>
    );
  }
  const content = () => <SettingsContent entry={entry} focus={props.params.focus} />;
  if (entry.scope !== "host") return content();
  return <HostSettings title={entry.title()}>{content}</HostSettings>;
}

/** 当前主机不能用时说明原因，能改去别的页时给出按钮。 */
function SettingsContent(props: { entry: SettingsPageEntry; focus: string | undefined }): JSX.Element {
  const entry = untracked(() => props.entry);
  const Content = entry.component;
  return (
    <If
      when={unavailable(entry, settingsPage)}
      else={
        <SettingsFocus focus={props.focus}>
          <Content focus={props.focus} />
        </SettingsFocus>
      }
    >
      {(blocked) => (
        <Page title={entry.title()} variant="pushed">
          <EmptyState
            icon={entry.icon}
            title={t("appSettingUnavailable")}
            message={blocked().reason}
            actions={insteadActions(blocked())}
          />
        </Page>
      )}
    </If>
  );
}

const insteadActions = ({ instead, opens }: Unavailable): ButtonAction[] =>
  instead === undefined || opens === undefined
    ? []
    : [{ label: t("appSettingOpen", { page: instead.title() }), onPress: () => router.push({ name: "settings", ...opens }) }];
