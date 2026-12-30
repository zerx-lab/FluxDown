// 登录面板：密码、验证码、新设备验证、注册、找回密码在同一个面板里换步骤。
import type { JSX } from "nsh";
import { untracked, View } from "nsh";
import { LOCAL_HOST_ID, native } from "../../bridge";
import { t } from "../../i18n";
import { OfflineNotice, type SheetControl, usePageHost, useUnsaved } from "../../shell";
import { Banner, type BarAction, Button, Field, Segmented, Sheet, SheetAsks, Text } from "../../ui";
import { CodeInput, FormError } from "./parts";
import { createSignIn, type SignInFlow, type SignInStep } from "./signInFlow";

const PRIVACY_URL = "https://fluxdown.com/privacy";
const TERMS_URL = "https://fluxdown.com/terms";

const TITLES = {
  password: "accountLoginDialogTitle",
  code: "accountLoginDialogTitle",
  deviceCode: "accountDeviceVerifyTitle",
  register: "accountRegisterDialogTitle",
  registerCode: "accountRegisterVerifyTitle",
  reset: "accountPasswordResetTitle",
} as const satisfies Record<SignInStep, string>;

/** `stacked`：叠在别的账户面板上，不归面板队列管，用户关它时要自己问。 */
export function SignInSheet(props: { sheet: SheetControl; stacked?: boolean }): JSX.Element {
  const host = usePageHost();
  const flow = createSignIn(props.sheet);
  const { step } = flow;
  // 账号框预填了上次登录的账号，改过才算填了内容。
  const prefilled = untracked(flow.account);
  const dirty = () =>
    flow.form.running() !== "submit" &&
    (flow.account() !== prefilled ||
      [flow.password, flow.nickname, flow.code, flow.newPassword, flow.confirm].some((field) => field() !== ""));
  const leave = useUnsaved(dirty, () => t(TITLES[step()]));
  // 登录成功后的关闭不带事件，直接关。
  const close: SheetControl["onClose"] = (event) => {
    if (event !== undefined && props.stacked) leave(() => props.sheet.onClose(event));
    else props.sheet.onClose(event);
  };

  const submitLabel = () => {
    if (step() === "password") return t("accountLogin");
    if (step() === "register") return t("accountRegister");
    if (step() === "deviceCode" || step() === "registerCode") return t("accountVerifySubmit");
    if (!flow.codeSent()) return t("accountSendCode");
    return step() === "code" ? t("accountLogin") : t("accountPasswordResetTitle");
  };
  // 账户属于当前主机；连着别的机器时写出它的名字。
  const description = () =>
    host.hostId === LOCAL_HOST_ID ? undefined : t("appAccountSignInOn", { host: host.name() });
  const back = (): BarAction | undefined => {
    const target = flow.back();
    return (
      target && { id: "signin-back", icon: "arrow-left", label: t("back"), disabled: flow.form.running() !== null, onPress: () => flow.go(target) }
    );
  };

  return (
    <SheetAsks.Provider value={dirty}>
      <Sheet
        {...props.sheet}
        onClose={close}
        title={t(TITLES[step()])}
        description={description()}
        leading={back()}
        footer={
          <Button
            block
            label={submitLabel()}
            busy={flow.form.running() === "submit"}
            disabled={host.data.readonly() || flow.form.running() === "resend"}
            onPress={() => void flow.submit()}
            testID="signin-submit"
          />
        }
        testID="signin"
      >
        <OfflineNotice />
        <If when={flow.resetDone()}>
          <Banner tone="success" title={t("accountPasswordResetSuccess")} />
        </If>
        <If when={step() === "password" || step() === "code"}>
          <Credentials flow={flow} />
        </If>
        <If when={step() === "register"}>
          <Register flow={flow} />
        </If>
        <If when={step() === "deviceCode" || step() === "registerCode"}>
          <Verify flow={flow} />
        </If>
        <If when={step() === "reset"}>
          <Reset flow={flow} />
        </If>
        <FormError form={flow.form} />
      </Sheet>
    </SheetAsks.Provider>
  );
}

function Credentials(props: { flow: SignInFlow }): JSX.Element {
  const { flow } = props;
  const byPassword = () => flow.step() === "password";
  return (
    <>
      <Segmented
        accessibilityLabel={t("accountLoginDialogTitle")}
        options={[
          { key: "password", label: t("accountLoginTabPassword") },
          { key: "code", label: t("accountLoginTabCode") },
        ]}
        selected={byPassword() ? "password" : "code"}
        disabled={flow.form.running() !== null}
        onSelect={(next) => flow.go(next)}
      />
      <Field
        label={byPassword() ? t("accountLoginAccountPlaceholder") : t("accountEmailPlaceholder")}
        kind="email"
        autoComplete="username"
        value={flow.account()}
        onChange={(value) => {
          flow.account.set(value);
          flow.form.clear("account");
        }}
        error={flow.form.error("account")}
        disabled={flow.form.running() !== null}
        returnKey={byPassword() ? "next" : "send"}
        onSubmit={() => {
          if (!byPassword()) void flow.submit();
        }}
        testID="signin-account"
      />
      <If when={byPassword()}>
        <View class="gap-1 self-stretch">
          <PasswordField flow={flow} autoComplete="current-password" />
          <View class="-mx-3 flex-row flex-wrap justify-between">
            <Button
              variant="ghost"
              size="sm"
              label={t("accountRegister")}
              disabled={flow.form.running() !== null}
              onPress={() => flow.go("register")}
              testID="signin-register"
            />
            <Button
              variant="ghost"
              size="sm"
              label={t("accountForgotPassword")}
              disabled={flow.form.running() !== null}
              onPress={() => flow.go("reset")}
              testID="signin-forgot"
            />
          </View>
        </View>
      </If>
      <If when={!byPassword() && flow.codeSent()}>
        <CodeInput
          value={flow.code}
          form={flow.form}
          clock={flow.clock}
          autoFocus
          onResend={() => void flow.resend()}
          onComplete={() => void flow.submit()}
        />
      </If>
      <If when={!byPassword() && !flow.codeSent()}>
        <Text variant="meta" tone="muted">
          {t("appAccountCodeSignUp")}
        </Text>
      </If>
      <Legal />
    </>
  );
}

function PasswordField(props: { flow: SignInFlow; autoComplete: "current-password" | "new-password"; hint?: string }): JSX.Element {
  return (
    <Field
      label={t("accountPasswordPlaceholder")}
      secret
      autoComplete={props.autoComplete}
      value={props.flow.password()}
      onChange={(value) => {
        props.flow.password.set(value);
        props.flow.form.clear("password");
      }}
      hint={props.hint}
      error={props.flow.form.error("password")}
      disabled={props.flow.form.running() !== null}
      returnKey="go"
      onSubmit={() => void props.flow.submit()}
      testID="signin-password"
    />
  );
}

/** 注册与找回密码用同一个账号值，从登录切过来不用重填。 */
function EmailField(props: { flow: SignInFlow; hint?: string }): JSX.Element {
  return (
    <Field
      label={t("accountEmailPlaceholder")}
      kind="email"
      autoComplete="email"
      value={props.flow.account()}
      onChange={(value) => {
        props.flow.account.set(value);
        props.flow.form.clear("email");
      }}
      hint={props.hint}
      error={props.flow.form.error("email")}
      disabled={props.flow.form.running() !== null}
      returnKey="next"
      testID="signin-email"
    />
  );
}

function Register(props: { flow: SignInFlow }): JSX.Element {
  return (
    <>
      <EmailField flow={props.flow} />
      <PasswordField flow={props.flow} autoComplete="new-password" hint={t("accountPasswordHint")} />
      <Field
        label={t("accountFieldNickname")}
        value={props.flow.nickname()}
        onChange={(value) => props.flow.nickname.set(value)}
        maxLength={32}
        disabled={props.flow.form.running() !== null}
        testID="signin-nickname"
      />
      <Legal />
    </>
  );
}

function Verify(props: { flow: SignInFlow }): JSX.Element {
  const explanation = () => {
    const email = props.flow.account().trim();
    if (props.flow.step() === "registerCode") return t("accountRegisterVerifySubtitle", { email });
    // 用 Origin ID 登录时不知道邮箱，也不该在这里露出来。
    return email.includes("@") ? t("accountDeviceVerifySubtitle", { email }) : t("accountDeviceVerifySubtitleGeneric");
  };
  return (
    <>
      <Text tone="muted">{explanation()}</Text>
      <If when={props.flow.step() === "deviceCode" && props.flow.replacesDevice()}>
        <Banner tone="warning" title={t("accountDeviceVerifyReplacementNotice")} />
      </If>
      <CodeInput
        value={props.flow.code}
        form={props.flow.form}
        clock={props.flow.clock}
        autoFocus
        onResend={() => void props.flow.resend()}
        onComplete={() => void props.flow.submit()}
      />
    </>
  );
}

function Reset(props: { flow: SignInFlow }): JSX.Element {
  const { flow } = props;
  return (
    <>
      <EmailField flow={flow} hint={flow.codeSent() ? undefined : t("accountPasswordResetEmailHint")} />
      <If when={flow.codeSent()}>
        <CodeInput value={flow.code} form={flow.form} clock={flow.clock} autoFocus onResend={() => void flow.resend()} />
        <NewPasswordFields value={flow} onSubmit={() => void flow.submit()} />
      </If>
    </>
  );
}

/** 新密码与确认；修改密码也用它。 */
export function NewPasswordFields(props: {
  value: Pick<SignInFlow, "newPassword" | "confirm" | "form">;
  onSubmit: () => void;
}): JSX.Element {
  const { form, newPassword, confirm } = props.value;
  return (
    <>
      <Field
        label={t("accountPasswordNewPlaceholder")}
        secret
        autoComplete="new-password"
        value={newPassword()}
        onChange={(value) => {
          newPassword.set(value);
          form.clear("newPassword");
        }}
        hint={t("accountPasswordHint")}
        error={form.error("newPassword")}
        disabled={form.running() !== null}
        returnKey="next"
        testID="account-new-password"
      />
      <Field
        label={t("accountPasswordConfirmPlaceholder")}
        secret
        autoComplete="new-password"
        value={confirm()}
        onChange={(value) => {
          confirm.set(value);
          form.clear("confirm");
        }}
        error={form.error("confirm")}
        disabled={form.running() !== null}
        returnKey="go"
        onSubmit={() => props.onSubmit()}
        testID="account-confirm-password"
      />
    </>
  );
}

function Legal(): JSX.Element {
  const open = (url: string) => void native.system.openUrl({ url });
  return (
    <View class="gap-1 self-stretch">
      <Text variant="meta" tone="muted">
        {t("accountLoginTerms")}
      </Text>
      <View class="-ml-3 flex-row flex-wrap">
        <Button variant="ghost" size="sm" label={t("appAccountTerms")} onPress={() => open(TERMS_URL)} />
        <Button variant="ghost" size="sm" label={t("mobilePrivacyPolicy")} onPress={() => open(PRIVACY_URL)} />
      </View>
    </View>
  );
}
