// 验证码与配对码：固定位数，系统短信填充可用。
import type { JSX, ViewRef } from "nsh";
import { signal } from "nsh";
import { OtpInput } from "nsh/base";
import { FieldFrame, type FieldFrameProps } from "./FieldFrame";

export interface OtpFieldProps extends FieldFrameProps {
  value: string;
  onChange: (value: string) => void;
  /** 填满最后一位时触发一次。 */
  onComplete?: (value: string) => void;
  /** 位数，默认 6。 */
  length?: number;
  /** 默认只收数字；配对码含字母时用 `alphanumeric`。 */
  accept?: "numeric" | "alphanumeric";
  disabled?: boolean;
  autoFocus?: boolean;
  testID?: string;
}

export function OtpField(props: OtpFieldProps): JSX.Element {
  const line = signal<ViewRef | null>(null);
  return (
    <FieldFrame label={props.label} hideLabel={props.hideLabel} hint={props.hint} error={props.error} describe={(view) => line.set(view)}>
      <OtpInput
        ref={(input) => {
          if (props.autoFocus) input.focus();
        }}
        length={props.length ?? 6}
        validationType={props.accept ?? "numeric"}
        value={props.value}
        onChange={({ value }) => props.onChange(value)}
        onComplete={({ value }) => props.onComplete?.(value)}
        disabled={props.disabled}
        accessibilityLabel={props.label}
        accessibilityDescribedBy={line()}
        testID={props.testID}
        class="self-stretch disabled:opacity-40"
        groupClass="flex-1 flex-row gap-2"
        cellClass={`h-14 min-w-0 max-w-14 flex-1 items-center justify-center rounded-control border bg-muted text-heading font-semibold tabular-nums text-foreground focus:border-primary ${props.error ? "border-destructive" : "border-transparent"}`}
        caretClass="h-6 w-0.5 bg-primary"
      />
    </FieldFrame>
  );
}
