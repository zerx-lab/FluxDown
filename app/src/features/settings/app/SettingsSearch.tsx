// 设置首页的搜索结果：匹配规则与全局搜索相同，每项写出所在的页面与作用范围。
import type { JSX } from "nsh";
import { computed } from "nsh";
import { t } from "../../../i18n";
import { router, settingsPages, type SettingsScope } from "../../../shell";
import { hosts, session } from "../../../store";
import { Card, EmptyState, Row } from "../../../ui";
import { rank, type SettingCandidate, settingCandidates } from "../../search/model";

const LIMIT = 40;

const candidates = (): SettingCandidate[] => settingCandidates([...settingsPages("app"), ...settingsPages("host")]);

export const scopeTitle = (scope: SettingsScope): string =>
  scope === "app" ? t("appSettingsApp") : t("appSettingsHost", { host: hosts.name(session.hostId()) });

function open({ opens }: SettingCandidate): void {
  if (opens !== null) router.open({ name: "settings", ...opens });
}

/** 键盘上的「搜索」：打开第一个能用的结果；要改去别的页时，留给用户看过说明再点。 */
export function openFirst(query: string): void {
  const first = rank(candidates(), query).find(({ reason }) => reason === null);
  if (first !== undefined) open(first);
}

export function SettingsResults(props: { query: string }): JSX.Element {
  const all = computed(candidates);
  const hits = () => rank(all(), props.query).slice(0, LIMIT);
  return (
    <If
      when={hits().length > 0}
      else={
        <EmptyState
          icon="search"
          title={t("appSettingsNoMatch", { query: props.query.trim() })}
          message={t("appSettingsNoMatchHint")}
          actions={[{ label: t("appSettingsSearchAll"), icon: "search", onPress: () => router.open({ name: "search", query: props.query.trim() }) }]}
        />
      }
    >
      <Card testID="settings-results">
        <Each of={hits()} key={(hit) => hit.key}>
          {(hit) => <Hit hit={hit()} />}
        </Each>
      </Card>
    </If>
  );
}

function Hit(props: { hit: SettingCandidate }): JSX.Element {
  const place = () => {
    const { focus, page } = props.hit;
    const scope = scopeTitle(page.scope);
    const where = focus === undefined ? scope : `${page.title()} · ${scope}`;
    return props.hit.note === undefined ? where : `${props.hit.note}\n${where}`;
  };
  return (
    <Row
      title={props.hit.title}
      icon={props.hit.page.icon}
      description={props.hit.reason ?? place()}
      readOnly={props.hit.opens === null}
      onPress={() => open(props.hit)}
      testID={`settings-hit-${props.hit.key}`}
    />
  );
}
