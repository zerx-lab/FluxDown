// 打开一页设置的行：首页的分类，与父页里的子页入口。右侧是当前值；用不了时写明原因。
import type { JSX } from "nsh";
import { computed } from "nsh";
import { router, type SettingsPageEntry, settingsPage } from "../../shell";
import { Row } from "../../ui";
import { hostUnknown } from "./HostSettings";
import { pageTrail } from "./place";
import { unavailable } from "./unavailable";

export interface PageRowProps {
  entry: SettingsPageEntry;
  description?: string;
}

/** 首页里的一个分类。双栏时，打开着它或它的子页都算选中。 */
export function PageRow(props: PageRowProps): JSX.Element {
  const selected = () => {
    const detail = router.detail();
    const shown = detail?.name === "settings" ? settingsPage(detail.page) : undefined;
    return shown !== undefined && pageTrail(shown).some(({ id }) => id === props.entry.id);
  };
  return <EntryRow entry={props.entry} description={props.description} selected={selected()} />;
}

/** 父页里的子页入口；那一页没有登记或现在不该出现时不显示。 */
export function SubpageRow(props: { page: string; description?: string }): JSX.Element {
  return (
    <If when={settingsPage(props.page)}>
      {(entry) => <EntryRow entry={entry()} description={props.description} nested />}
    </If>
  );
}

function EntryRow(props: PageRowProps & { selected?: boolean; nested?: boolean }): JSX.Element {
  const blocked = computed(() => unavailable(props.entry, settingsPage));
  const known = () => blocked() === null && !(props.entry.scope === "host" && hostUnknown());
  /** 点按打开的页；不能用、也没有别的页可去时没有。父页里的入口不指回父页自己。 */
  const opens = () => {
    const now = blocked();
    if (now === null) return { page: props.entry.id };
    return props.nested && now.opens?.page === props.entry.parent ? undefined : now.opens;
  };
  const open = () => {
    const target = opens();
    if (target === undefined) return;
    if (props.nested) router.push({ name: "settings", ...target });
    else router.open({ name: "settings", ...target });
  };
  return (
    <Row
      title={props.entry.title()}
      icon={props.nested ? undefined : props.entry.icon}
      value={known() ? props.entry.value?.() : undefined}
      description={blocked()?.reason ?? props.description}
      readOnly={opens() === undefined}
      selected={props.selected}
      onPress={open}
      testID={`settings-${props.entry.id}`}
    />
  );
}
