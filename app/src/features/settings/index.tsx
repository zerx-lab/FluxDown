// 设置首页与 `settings` 路由（DESIGN §9）。内容全部来自登记表，这里不认识具体的页。
import type { JSX } from "nsh";
import { computed, untracked, View } from "nsh";
import { t } from "../../i18n";
import {
  HostBanner,
  HostTag,
  registerRoute,
  registerTab,
  router,
  type Routes,
  SETTINGS_GROUPS,
  type SettingsPageEntry,
  type SettingsScope,
  settingsPage,
  settingsPages,
  usePageState,
} from "../../shell";
import { type ButtonAction, Card, EmptyState, Page, Row, SearchField, Text } from "../../ui";
import { AccountCard } from "./app/AccountCard";
import { SettingsFocus } from "./app/focus";
import { openFirst, scopeTitle, SettingsResults } from "./app/SettingsSearch";
import { updateWaiting } from "./app/update";
import { HostSettings, hostUnknown } from "./HostSettings";
import { type Unavailable, unavailable } from "./unavailable";

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerTab("settings", { page: SettingsHome, badge: updateWaiting });
  registerRoute("settings", SettingsRoute);
}

function SettingsHome(): JSX.Element {
  const query = usePageState("query", () => "");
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
        <Scope scope="app" />
        <Scope scope="host" />
      </If>
    </Page>
  );
}

/** 一个作用范围：标题写明影响谁，每组一个容器。 */
function Scope(props: { scope: SettingsScope }): JSX.Element {
  const scope = untracked(() => props.scope);
  const groups = computed(() => {
    const pages = settingsPages(scope);
    return SETTINGS_GROUPS[scope]
      .map((group) => pages.filter((entry) => entry.group === group))
      .filter((entries) => entries.length > 0);
  });
  return (
    <If when={groups().length > 0}>
      <View class="gap-3 self-stretch" testID={`settings-scope-${props.scope}`}>
        <Text variant="heading" header class="px-1">
          {scopeTitle(props.scope)}
        </Text>
        <Each of={groups()} key="index">
          {(entries) => (
            <Card>
              <Each of={entries()} key={(entry) => entry.id}>
                {(entry) => <PageRow entry={entry()} />}
              </Each>
            </Card>
          )}
        </Each>
      </View>
    </If>
  );
}

function PageRow(props: { entry: SettingsPageEntry }): JSX.Element {
  const blocked = computed(() => unavailable(props.entry, settingsPage));
  const known = () => blocked() === null && !(props.entry.scope === "host" && hostUnknown());
  /** 点按打开的页；不能用、也没有别的页可去时没有。 */
  const target = () => {
    const now = blocked();
    return now === null ? props.entry : now.instead;
  };
  const selected = () => {
    const detail = router.detail();
    return detail?.name === "settings" && detail.page === props.entry.id;
  };
  return (
    <Row
      title={props.entry.title()}
      icon={props.entry.icon}
      value={known() ? props.entry.value?.() : undefined}
      description={blocked()?.reason}
      readOnly={target() === undefined}
      selected={selected()}
      onPress={() => {
        const page = target();
        if (page !== undefined) router.open({ name: "settings", page: page.id });
      }}
      testID={`settings-${props.entry.id}`}
    />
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

const insteadActions = ({ instead }: Unavailable): ButtonAction[] =>
  instead === undefined
    ? []
    : [
        {
          label: t("appSettingOpen", { page: instead.title() }),
          onPress: () => router.push({ name: "settings", page: instead.id }),
        },
      ];
