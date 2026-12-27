// 账户面板共用的小件：验证码输入、整表错误。
import type { JSX, Signal } from "nsh";
import { View } from "nsh";
import { t } from "../../i18n";
import { Banner, Button, OtpField, Text } from "../../ui";
import type { CodeClock, Form } from "./form";

export interface CodeInputProps {
  label?: string;
  value: Signal<string>;
  form: Form;
  clock: CodeClock;
  onResend: () => void;
  /** 填满六位时直接提交。 */
  onComplete?: () => void;
  autoFocus?: boolean;
  testID?: string;
}

/** 六位验证码，下面是有效期与重发。 */
export function CodeInput(props: CodeInputProps): JSX.Element {
  const resending = () => props.form.running() === "resend";
  return (
    <View class="gap-1 self-stretch">
      <OtpField
        label={props.label ?? t("accountFieldCode")}
        value={props.value()}
        onChange={(value) => {
          props.value.set(value);
          props.form.clear("code");
        }}
        onComplete={() => props.onComplete?.()}
        error={props.form.error("code")}
        disabled={props.form.running() === "submit"}
        autoFocus={props.autoFocus}
        testID={props.testID ?? "account-code"}
      />
      <View class="flex-row flex-wrap items-center justify-between gap-x-3">
        <Text variant="meta" tone="muted" numeric class="shrink">
          {props.clock.remaining() > 0 ? t("accountCodeExpireIn", { seconds: props.clock.remaining() }) : t("appAccountCodeExpired")}
        </Text>
        <Button
          variant="ghost"
          size="sm"
          label={props.clock.cooldown() > 0 ? t("accountResendCodeIn", { seconds: props.clock.cooldown() }) : t("accountResendCode")}
          busy={resending()}
          disabled={props.clock.cooldown() > 0 || props.form.running() !== null}
          onPress={() => props.onResend()}
          testID="account-resend"
        />
      </View>
    </View>
  );
}

/** 不属于某个输入框的失败。 */
export function FormError(props: { form: Form }): JSX.Element {
  return <If when={props.form.error("form")}>{(text) => <Banner tone="error" title={text()} />}</If>;
}
