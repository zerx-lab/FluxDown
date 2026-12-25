// 有常用值的数值设置：常用值直接选，其余的自定义。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { daemonConfigField } from "../../../shared/protocol";
import { usePageHost, usePageState } from "../../../shell";
import { session } from "../../../store";
import { CommitNumber, type CommitNumberRef, Row, SelectSheet } from "../../../ui";
import { SettingItem } from "../app/focus";
import type { SettingRowProps } from "../services/rows";
import { saveError } from "../services/text";
import { useSaver } from "./saver";

export interface PresetNumberProps extends SettingRowProps {
  presets: readonly { value: number; label: string; detail?: string }[];
  /** 自定义输入框的名称与说明。 */
  customTitle: string;
  customHint?: string;
  /** 写入前确认，常用值与自定义都会问；返回 false 时保持原值。 */
  approve?: (next: number) => Promise<boolean>;
}

const CUSTOM = "custom";

/** 选「自定义」只展开输入框，填好才写入。 */
export function PresetNumber(props: PresetNumberProps): JSX.Element {
  const host = usePageHost();
  const saver = useSaver();
  const choosing = signal(false);
  const expanded = usePageState(`custom:${props.name}`, () => false);
  let input: CommitNumberRef | undefined;
  const value = () => host.settings.number(props.name);
  const preset = () => props.presets.find((entry) => entry.value === value());
  const custom = () => expanded() || preset() === undefined;
  const readOnly = () => host.data.readonly() || props.disabled === true;

  /** 确认后写入；返回 false 表示用户没有同意。 */
  const submit = async (next: number, leaving = false): Promise<boolean> => {
    if (next === untracked(value)) return true;
    if (props.approve !== undefined) {
      // 已经换了主机，不能再替旧主机弹出确认。
      if (leaving && untracked(() => session.hostId()) !== host.hostId) {
        saver.tell(props.title, t("appHostSetUnconfirmed"));
        return false;
      }
      if (!(await props.approve(next))) return false;
    }
    void saver.set(props.name, props.title, next);
    return true;
  };
  const choose = async (key: string) => {
    input?.discard();
    if (key === CUSTOM) expanded.set(true);
    else if (await submit(Number(key))) expanded.set(false);
  };

  return (
    <>
      <SettingItem id={props.name}>
        <Row
          title={props.title}
          description={props.description}
          value={preset()?.label ?? t("customThreads")}
          accessory="menu"
          onPress={() => choosing.set(true)}
          error={custom() ? null : saveError(host, props.name)}
          readOnly={readOnly()}
          testID={`preset-${props.name}`}
        />
        <SelectSheet
          open={choosing()}
          onClose={() => choosing.set(false)}
          title={props.title}
          options={[
            ...props.presets.map(({ value: each, label, detail }) => ({ key: String(each), label, detail })),
            { key: CUSTOM, label: t("customThreads") },
          ]}
          selected={custom() ? CUSTOM : String(value())}
          onSelect={(key) => void choose(key)}
        />
      </SettingItem>
      <If when={custom()}>
        <CommitNumber
          name={props.name}
          label={props.customTitle}
          hint={props.customHint}
          min={1}
          max={daemonConfigField(props.name)?.max}
          value={value()}
          error={saveError(host, props.name)}
          disabled={props.disabled}
          readOnly={host.data.readonly()}
          onSave={(next, leaving) => void submit(next, leaving)}
          ref={(handle) => {
            input = handle;
          }}
          testID={`setting-${props.name}`}
        />
      </If>
    </>
  );
}
