// 离开输入框才保存的文字与数字，给「改动立即保存」的设置用。放在 `Section` 或 `Card` 里。
import type { JSX } from "nsh";
import { untracked, View } from "nsh";
import { useFieldDraft } from "./draft";
import { Field, type FieldProps } from "./Field";
import { NumberField, type NumberFieldProps } from "./NumberField";
import { uiStrings } from "./strings";
import { bestUnit, toShown } from "./units";

interface CommitProps<T> {
  /** 在一页内不重复。没保存的输入按它保留：转屏不丢，也不会因此保存。 */
  name: string;
  /**
   * 离开输入框、按回车或离开页面时，改过才调用。
   * `leaving` 为 true 时界面已经看不见，保存失败要用提示条说。
   */
  onSave: (value: T, leaving: boolean) => void;
}

export interface CommitTextProps
  extends Omit<FieldProps, "value" | "onChange" | "returnKey" | "onSubmit" | "onBlur">,
    CommitProps<string> {
  /** 已保存的值。交给 `onSave` 的值已去掉首尾空白。 */
  value: string;
  draftRef?: (draft: CommitTextDraft) => void;
}

export interface CommitTextDraft {
  /** 取走没保存的输入，之后不再保存它；没有时为 `undefined`。 */
  take(): string | undefined;
  /** 放回输入框，仍算没保存。 */
  put(text: string): void;
}

/** 不合法的输入在行内说明、不保存，留在框里等用户改；离开页面时仍不合法，用提示条说明。 */
export interface CommitNumberProps extends Omit<NumberFieldProps, "value" | "onChange" | "onCommit">, CommitProps<number> {
  /** 已保存的值，基本单位。小于 `min` 时显示为空。 */
  value: number;
  /** 0 的含义，如「不限」。给了，0 显示为空，清空等于 0；不给就必须填数字。 */
  placeholder?: string;
  /** 保存失败的原因；输入不合法时先显示那一条。 */
  error?: string | null;
  ref?: (input: CommitNumberRef) => void;
}

export interface CommitNumberRef {
  /** 丢掉没保存的输入，例如改选了常用值。 */
  discard(): void;
}

export function CommitText(props: CommitTextProps): JSX.Element {
  const draft = useFieldDraft<string>(
    untracked(() => props.name),
    (value, leaving) => {
      if (value.trim() !== props.value) props.onSave(value.trim(), leaving);
    },
  );
  untracked(() => props.draftRef)?.({
    take: () => {
      const typed = untracked(() => draft.value());
      draft.discard();
      return typed?.trim();
    },
    put: (text) => draft.set(text),
  });
  return (
    <View class="px-4 py-3">
      <Field
        {...props}
        value={draft.value() ?? props.value}
        onChange={(value) => draft.set(value)}
        returnKey="done"
        onSubmit={() => draft.commit()}
        onBlur={() => draft.commit()}
      />
    </View>
  );
}

interface TypedNumber {
  value: number | null;
  /** 提交过一次，因为超出范围没有保存；再次修改前显示原因。 */
  refused: boolean;
}

export function CommitNumber(props: CommitNumberProps): JSX.Element {
  const min = () => props.min ?? 0;
  const optional = () => props.placeholder !== undefined;
  const stored = () => (props.value < min() || (props.value === 0 && optional()) ? null : props.value);

  const inUnit = (base: number): string => {
    if (props.units === undefined || props.units.length === 0) return String(base);
    const unit = bestUnit(props.units, base);
    return `${toShown(base, unit)} ${unit.label}`;
  };
  const problem = (value: number | null): string | null => {
    if (value === null) return optional() ? null : uiStrings().numberMissing;
    const { max } = props;
    if (value >= min() && (max === undefined || value <= max)) return null;
    return uiStrings().outOfRange(inUnit(min()), max === undefined ? null : inUnit(max));
  };

  const draft = useFieldDraft<TypedNumber>(
    untracked(() => props.name),
    ({ value }, leaving) => {
      // 本来就没有值，又没有填，等于没有改。
      if (value === null && stored() === null) return;
      const reason = problem(value);
      if (reason === null) {
        if (value !== stored()) props.onSave(value ?? 0, leaving);
      } else if (leaving) {
        draft.tell(props.label, reason);
      } else {
        draft.set({ value, refused: true });
      }
    },
  );
  untracked(() => props.ref)?.({ discard: () => draft.discard() });

  const shown = () => {
    const typed = draft.value();
    return typed === undefined ? stored() : typed.value;
  };
  const refusal = () => {
    const typed = draft.value();
    return typed?.refused ? problem(typed.value) : null;
  };

  return (
    <View class="px-4 py-3">
      {/* 范围不交给输入框：它会把超出的值改成边界值。 */}
      <NumberField
        {...props}
        min={undefined}
        max={undefined}
        value={shown()}
        error={refusal() ?? props.error}
        onChange={(value) => draft.set({ value, refused: false })}
        onCommit={() => draft.commit()}
      />
    </View>
  );
}
