// 设置页共用的行：开关、并列选项、单选列表，以及作用范围与云同步的说明。
// 写入先生效；没有保存成功时值已恢复，原因写在这一行里。
import type { Accessor, JSX } from "nsh";
import { signal } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../../i18n";
import { prefSyncKey } from "../../../shared/settings";
import { findScopeItem } from "../../../shared/sync";
import { hostProblem, offlineReason, usePageActive, usePageHost } from "../../../shell";
import { hosts, prefs, session } from "../../../store";
import { Row, type RowProps, Section, Segmented, type SegmentedOption, Text } from "../../../ui";
import { onThisPhone } from "../../downloads/actions/files";
import { useSync } from "../../sync/data";
import { HostPart, hostUnknown } from "../HostSettings";
import { type SettingRowProps, ToggleSetting } from "../services/rows";
import { SettingItem, type SettingItemProps } from "./focus";

type SwitchText = Pick<RowProps, "title" | "description" | "readOnly" | "testID">;

export interface PrefSwitchProps extends SwitchText {
  /** 偏好键，也是定位用的 id。 */
  name: string;
  /** 没有存过时的值。 */
  initial: boolean;
}

/** 只存在这部手机上的开关。 */
export function PrefSwitch(props: PrefSwitchProps): JSX.Element {
  const failed = signal(false);
  const change = async (checked: boolean) => {
    failed.set(false);
    if (!(await prefs.save(props.name, checked))) failed.set(true);
  };
  return (
    <SettingItem id={props.name}>
      <Row
        title={props.title}
        description={props.description}
        toggle={{ checked: prefs.get(props.name, props.initial), onChange: (checked) => void change(checked) }}
        readOnly={props.readOnly}
        error={failed() ? t("appSaveFailed") : null}
        testID={props.testID ?? props.name}
      />
    </SettingItem>
  );
}

type HostToggleProps = Omit<SettingRowProps, "disabled">;

/** 应用页里存在当前主机上的一个开关；存在哪里、为什么不能改写在说明后面。 */
export function HostToggle(props: HostToggleProps): JSX.Element {
  return <HostPart>{() => <HostToggleRow {...props} />}</HostPart>;
}

function HostToggleRow(props: HostToggleProps): JSX.Element {
  const note = useHostNote(props.name);
  return (
    <If when={!hostUnknown()} else={<HostMissing id={props.name} title={props.title} />}>
      <ToggleSetting name={props.name} title={props.title} description={lines(props.description, note())} />
    </If>
  );
}

export interface HostMissingProps {
  /** 被代替的条目，搜索仍能定位到这里。 */
  id: SettingItemProps["id"];
  /** 只代替一项时给出它的名称。 */
  title?: string;
}

/** 从没连上过当前主机时代替它的设置：读到的只有默认值，不能当成它的设置。 */
export function HostMissing(props: HostMissingProps): JSX.Element {
  const { name } = usePageHost();
  const missing = () => t("appHostNeverConnected", { name: name() });
  const reason = () => hostProblem()?.message ?? t("mobileHostConnConnecting");
  return (
    <SettingItem id={props.id}>
      <Row
        title={props.title ?? missing()}
        description={props.title === undefined ? reason() : lines(missing(), reason())}
        testID="host-missing"
      />
    </SettingItem>
  );
}

export interface PrefChoiceProps<T extends string> {
  name: string;
  title: string;
  description?: string;
  options: readonly SegmentedOption<T>[];
  selected: T;
}

/** 只存在这部手机上的 2 到 4 个并列选项。 */
export function PrefChoice<T extends string>(props: PrefChoiceProps<T>): JSX.Element {
  const failed = signal(false);
  const choose = async (value: T) => {
    failed.set(false);
    if (!(await prefs.save(props.name, value))) failed.set(true);
  };
  return (
    <SettingItem id={props.name}>
      <Section title={props.title} description={props.description} plain testID={props.name}>
        <Segmented
          options={props.options}
          selected={props.selected}
          onSelect={(value) => void choose(value)}
          accessibilityLabel={props.title}
        />
        <Problem text={failed() ? t("appSaveFailed") : null} />
      </Section>
    </SettingItem>
  );
}

export interface ListOption<T extends string> {
  id: T;
  label: string;
  detail?: string;
  /** 现在不能选的原因，代替 `detail`。 */
  blocked?: string;
}

export interface OptionListProps<T extends string> {
  title?: string;
  description?: string;
  footer?: string;
  /** 选项之前的内容，如预览。 */
  lead?: JSX.Element;
  options: readonly ListOption<T>[];
  selected: T;
  /** 正在切换到的一项。 */
  busy?: T | null;
  onSelect: (id: T) => void;
  error?: string | null;
  testID: string;
}

/** 每项一行的单选；选项要解释，或多于四个时用。 */
export function OptionList<T extends string>(props: OptionListProps<T>): JSX.Element {
  return (
    <Section title={props.title} description={props.description} footer={props.footer} testID={props.testID}>
      {props.lead}
      <Each of={props.options} key={(option) => option.id}>
        {(option) => (
          <Row
            title={option().label}
            description={option().blocked ?? option().detail}
            selected={option().id === props.selected}
            readOnly={option().blocked !== undefined}
            busy={option().id === props.busy}
            error={option().id === props.selected ? props.error : null}
            accessory={option().id === props.selected ? "check" : "none"}
            onPress={() => {
              if (option().id === props.selected) return;
              Haptics.selection();
              props.onSelect(option().id);
            }}
            testID={`${props.testID}-${option().id}`}
          />
        )}
      </Each>
    </Section>
  );
}

/** 分组下方的失败原因；行内放不下时用。 */
export function Problem(props: { text: string | null }): JSX.Element {
  return (
    <If when={props.text}>
      {(text) => (
        <Text variant="meta" tone="destructive" class="px-1">
          {text()}
        </Text>
      )}
    </If>
  );
}

/** 存在主机上的设置：连着别的主机时写出是哪一台。 */
export const hostScope = (): string | undefined =>
  onThisPhone() ? undefined : t("appSettingOnHost", { host: hosts.name(session.hostId()) });

/** 云同步标记：已登录、已开启同步，并且这些键里至少有一个确实在同步时才给出。在 `HostPart` 里调用。 */
export function useSyncNote(...keys: readonly string[]): Accessor<string | undefined> {
  const { scope, syncing } = useSync();
  const names = keys.map(prefSyncKey).filter((name) => name !== undefined);
  const active = usePageActive();
  scope.follow(() => names.length > 0 && active() && syncing());
  return () => {
    if (!syncing()) return undefined;
    const tree = scope.data();
    return names.some((name) => findScopeItem(tree, name)?.synced === true) ? t("appSettingSynced") : undefined;
  };
}

/** 存在当前主机上的设置的说明：断开时写为什么不能改，否则写出是哪台主机；再加云同步标记。在 `HostPart` 里调用。 */
export function useHostNote(...keys: readonly string[]): Accessor<string | undefined> {
  const host = usePageHost();
  const synced = useSyncNote(...keys);
  return () => lines(offlineReason(host)?.title ?? hostScope(), synced());
}

/** 几条说明各占一行；都没有时不显示。 */
export const lines = (...parts: readonly (string | undefined)[]): string | undefined =>
  parts.filter((part) => part !== undefined).join("\n") || undefined;
