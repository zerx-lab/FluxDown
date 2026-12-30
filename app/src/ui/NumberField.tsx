// 数字输入，可带单位选择。对外的值始终是基本单位的值，空值为 null。
import type { JSX, ViewRef } from "nsh";
import { computed, signal, View } from "nsh";
import { Button as BaseButton, NumberInput } from "nsh/base";
import { FieldFrame, type FieldFrameProps, InputBox } from "./FieldFrame";
import { Icon } from "./Icon";
import { describeTrigger } from "./ios/menusTrigger";
import { ActionMenu } from "./menus";
import { uiStrings } from "./strings";
import { Text } from "./Text";
import { bestUnit, type NumberUnit, toBase, toShown } from "./units";

export type { NumberUnit };

export interface NumberFieldProps extends FieldFrameProps {
  /** 基本单位的值；null = 没有填。 */
  value: number | null;
  onChange: (value: number | null) => void;
  /** 离开输入框或按下回车时的最终值（已夹到范围内）；写设置放在这里。 */
  onCommit?: (value: number | null) => void;
  /** 可选单位，第一个是默认；一个单位只作后缀显示。 */
  units?: readonly NumberUnit[];
  /** 范围，基本单位。 */
  min?: number;
  max?: number;
  /** 没有单位时允许的小数位，默认 0。 */
  decimals?: number;
  /** 空值的含义，如「不限」。 */
  placeholder?: string;
  disabled?: boolean;
  readOnly?: boolean;
  autoFocus?: boolean;
  testID?: string;
}

/** 用户正在编辑的状态：只在它换算出的值仍是当前值时有效，外部改动会使它失效。 */
interface Draft {
  shown: number | null;
  unit: NumberUnit;
  base: number | null;
}

export function NumberField(props: NumberFieldProps): JSX.Element {
  const line = signal<ViewRef | null>(null);
  const draft = signal<Draft | null>(null);
  const units = (): readonly NumberUnit[] =>
    props.units && props.units.length > 0 ? props.units : [{ key: "", label: "", factor: 1, decimals: props.decimals ?? 0 }];

  const current = computed((): Draft => {
    const editing = draft();
    if (editing && editing.base === props.value && units().some((unit) => unit.key === editing.unit.key)) return editing;
    const unit = bestUnit(units(), props.value);
    return { shown: props.value === null ? null : toShown(props.value, unit), unit, base: props.value };
  });

  /** 上次提交之后改过；回车后紧接着失焦只提交一次。 */
  let dirty = false;

  const edit = (shown: number | null, unit: NumberUnit) => {
    const base = shown === null ? null : toBase(shown, unit);
    draft.set({ shown, unit, base });
    if (base === props.value) return;
    dirty = true;
    props.onChange(base);
  };

  const commit = (base: number | null) => {
    if (!dirty) return;
    dirty = false;
    const held = base === null ? null : Math.min(Math.max(base, props.min ?? base), props.max ?? base);
    if (held !== base) props.onChange(held);
    props.onCommit?.(held);
  };

  const chooseUnit = (unit: NumberUnit) => {
    // 换单位保留输入的数字：先写 10、再选 MB/s，得到 10 MB/s。
    const { shown } = current();
    edit(shown, unit);
    commit(shown === null ? null : toBase(shown, unit));
  };

  const lower = (unit: NumberUnit) => (props.min === undefined ? undefined : toShown(props.min, unit));
  const upper = (unit: NumberUnit) => (props.max === undefined ? undefined : toShown(props.max, unit));

  return (
    <FieldFrame label={props.label} hideLabel={props.hideLabel} hint={props.hint} error={props.error} describe={(view) => line.set(view)}>
      <InputBox class="items-center" error={props.error} disabled={props.disabled}>
        <NumberInput
          ref={(input) => {
            if (props.autoFocus) input.focus();
          }}
          value={current().shown}
          onChange={({ value }) => edit(value, current().unit)}
          onSubmit={() => commit(props.value)}
          onBlur={() => commit(props.value)}
          min={lower(current().unit)}
          max={upper(current().unit)}
          disabled={props.disabled}
          readonly={props.readOnly}
          placeholder={props.placeholder}
          accessibilityLabel={current().unit.label === "" ? props.label : `${props.label} ${current().unit.label}`}
          accessibilityDescribedBy={line()}
          testID={props.testID}
          class="min-w-0 flex-1 flex-row self-stretch"
          inputClass="min-w-0 flex-1 px-3 py-3 text-body tabular-nums text-foreground placeholder:text-muted-foreground caret-primary"
          decrementButtonClass="hidden"
          incrementButtonClass="hidden"
        />
        <If
          when={units().length > 1 && !props.readOnly}
          else={
            <If when={current().unit.label}>
              {(label) => (
                <View class="pr-3" accessibilityElementsHidden>
                  <Text tone="muted">{label()}</Text>
                </View>
              )}
            </If>
          }
        >
          <ActionMenu
            trigger={<UnitButton field={props.label} unit={current().unit.label} disabled={props.disabled === true} />}
            items={units().map((unit) => ({
              id: unit.key,
              label: unit.label,
              checked: unit.key === current().unit.key,
              onSelect: () => chooseUnit(unit),
            }))}
          />
        </If>
      </InputBox>
    </FieldFrame>
  );
}

function UnitButton(props: { field: string; unit: string; disabled: boolean }): JSX.Element {
  // 一页常有上传、下载两个限速，读屏要听得出是哪一个的单位。
  const label = () => `${props.field} ${uiStrings().unit} ${props.unit}`;
  describeTrigger(() => ({ label: label(), disabled: props.disabled }));
  return (
    <BaseButton
      disabled={props.disabled}
      hasPopup
      accessibilityLabel={label()}
      class="min-h-12 flex-row items-center gap-1 rounded-control px-3 transition-colors duration-120 active:bg-border"
    >
      <Text weight="medium">{props.unit}</Text>
      <Icon name="chevrons-up-down" size={16} tone="muted" />
    </BaseButton>
  );
}
