// 一行对应一个配置键：改动立即保存，没有保存成功时恢复原值，并在这一行写明原因。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { daemonConfigField } from "../../../shared/protocol";
import { HostTag, OfflineNotice, type PageHost, usePageHost } from "../../../shell";
import {
  type BarAction,
  CommitNumber,
  CommitText,
  type FieldKind,
  type NumberUnit,
  Page,
  Row,
  type SelectOption,
  SelectSheet,
} from "../../../ui";
import { SettingItem } from "../app/focus";
import { useSaver } from "../host/saver";
import { saveError, wordOf } from "./text";

export interface HostSettingsPageProps {
  title: string;
  actions?: readonly BarAction[];
  footer?: JSX.Element;
  children?: JSX.Element;
}

/** 当前主机的一页设置：写明是哪台主机；断开时保留内容，说明暂时不能改。 */
export function HostSettingsPage(props: HostSettingsPageProps): JSX.Element {
  return (
    <Page title={props.title} variant="pushed" tag={<HostTag />} actions={props.actions} footer={props.footer}>
      <OfflineNotice />
      {props.children}
    </Page>
  );
}

export interface SettingRowProps {
  /** 配置键，也是搜索定位用的 `focus`。 */
  name: string;
  title: string;
  description?: string;
  /** 依赖的开关没有打开；原因写在 `description` 或同组的说明里。 */
  disabled?: boolean;
}

const locked = (host: PageHost, props: { disabled?: boolean }): boolean => host.data.readonly() || props.disabled === true;

export function ToggleSetting(props: SettingRowProps): JSX.Element {
  const host = usePageHost();
  return (
    <SettingItem id={props.name}>
      <Row
        title={props.title}
        description={props.description}
        toggle={{ checked: host.settings.flag(props.name), onChange: (on) => void host.settings.set(props.name, on) }}
        error={saveError(host, props.name)}
        readOnly={locked(host, props)}
        testID={`setting-${props.name}`}
      />
    </SettingItem>
  );
}

/** 协议目录里的全部取值；词条为 `prefix` 加取值，说明为再加 `Desc`。 */
export const enumOptions = (name: string, prefix: string): SelectOption[] =>
  (daemonConfigField(name)?.options ?? []).map((key) => ({
    key,
    label: wordOf(prefix, key) ?? key,
    detail: wordOf(prefix, `${key}Desc`) ?? undefined,
  }));

export interface ChoiceSettingProps extends SettingRowProps {
  options: readonly SelectOption[];
  /** 选中之后、保存之前再问一次；返回 false 时不改。 */
  approve?: (next: string) => Promise<boolean>;
}

export function ChoiceSetting(props: ChoiceSettingProps): JSX.Element {
  const host = usePageHost();
  const choosing = signal(false);
  const value = () => host.settings.text(props.name);
  const choose = async (next: string) => {
    if (next === untracked(value)) return;
    if (props.approve === undefined || (await props.approve(next))) await host.settings.set(props.name, next);
  };
  return (
    <SettingItem id={props.name}>
      <Row
        title={props.title}
        description={props.description}
        value={props.options.find((option) => option.key === value())?.label ?? value()}
        accessory="menu"
        onPress={() => choosing.set(true)}
        error={saveError(host, props.name)}
        readOnly={locked(host, props)}
        testID={`setting-${props.name}`}
      />
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={props.title}
        description={props.description}
        options={props.options}
        selected={value()}
        onSelect={(next) => void choose(next)}
      />
    </SettingItem>
  );
}

export interface NumberSettingProps extends SettingRowProps {
  units?: readonly NumberUnit[];
  /** 0 的含义，如「不限」；下限大于 0 的键不用给。 */
  zero?: string;
  decimals?: number;
}

export function NumberSetting(props: NumberSettingProps): JSX.Element {
  const host = usePageHost();
  const saver = useSaver();
  const range = () => daemonConfigField(props.name);
  return (
    <SettingItem id={props.name}>
      <CommitNumber
        name={props.name}
        label={props.title}
        hint={props.description}
        placeholder={props.zero}
        units={props.units}
        decimals={props.decimals}
        min={range()?.min}
        max={range()?.max}
        value={host.settings.number(props.name)}
        error={saveError(host, props.name)}
        disabled={props.disabled}
        readOnly={host.data.readonly()}
        onSave={(value) => void saver.set(props.name, props.title, value)}
        testID={`setting-${props.name}`}
      />
    </SettingItem>
  );
}

export interface TextSettingProps extends SettingRowProps {
  kind?: FieldKind;
  secret?: boolean;
  placeholder?: string;
}

export function TextSetting(props: TextSettingProps): JSX.Element {
  const host = usePageHost();
  const saver = useSaver();
  return (
    <SettingItem id={props.name}>
      <CommitText
        name={props.name}
        label={props.title}
        hint={props.description}
        placeholder={props.placeholder}
        kind={props.kind}
        secret={props.secret}
        value={host.settings.text(props.name)}
        error={saveError(host, props.name)}
        disabled={props.disabled}
        readOnly={host.data.readonly()}
        onSave={(value) => void saver.set(props.name, props.title, value)}
        testID={`setting-${props.name}`}
      />
    </SettingItem>
  );
}
