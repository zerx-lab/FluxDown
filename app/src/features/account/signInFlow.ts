// 登录、注册、验证码与找回密码的步骤。两步验证在协议里就是新设备的邮箱验证码。
import type { Accessor, Signal } from "nsh";
import { batch, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t, translate } from "../../i18n";
import { newPasswordErrorKey, passwordLength, MIN_PASSWORD_CHARS } from "../../shared/account";
import type { AgentLoginResult } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { isValidEmailAddress } from "../../shared/webhooks";
import { type SheetControl, usePageHost } from "../../shell";
import { animateNextUpdate } from "../../theme";
import { lastAccount } from "./expiry";
import { type CodeClock, createCodeClock, createForm, type FieldName, type Form } from "./form";

/** `password`、`code` 是两种登录方式；`deviceCode` 与 `registerCode` 是它们之后的验证码。 */
export type SignInStep = "password" | "code" | "deviceCode" | "register" | "registerCode" | "reset";

const BACK: Partial<Record<SignInStep, SignInStep>> = {
  deviceCode: "password",
  register: "password",
  registerCode: "register",
  reset: "password",
};

export const newPasswordProblem = (value: string, confirm: string, current: string | null): Partial<Record<FieldName, string>> => {
  const key = newPasswordErrorKey(value, confirm, current);
  if (key === null) return {};
  return { [key === "accountPasswordMismatch" ? "confirm" : "newPassword"]: translate(key) };
};

const emailProblem = (email: string): string | null => (isValidEmailAddress(email) ? null : t("accountErrorInvalidEmail"));

export interface SignInFlow {
  form: Form;
  clock: CodeClock;
  step: Accessor<SignInStep>;
  /** 邮箱或 Origin ID；注册与找回密码时是邮箱。 */
  account: Signal<string>;
  password: Signal<string>;
  nickname: Signal<string>;
  code: Signal<string>;
  newPassword: Signal<string>;
  confirm: Signal<string>;
  /** 设备已满，验证后会替换最久未用的一台。 */
  replacesDevice: Accessor<boolean>;
  resetDone: Accessor<boolean>;
  go(next: SignInStep): void;
  /** 上一步；登录这一步没有。 */
  back(): SignInStep | undefined;
  /** 当前邮箱已收到验证码，可以填码。 */
  codeSent(): boolean;
  submit(): Promise<unknown>;
  resend(): Promise<unknown>;
}

/** 在面板组件体内调用。 */
export function createSignIn(sheet: SheetControl): SignInFlow {
  const { auth } = usePageHost().rpc.agent;
  const step = signal<SignInStep>("password");
  const form = createForm(sheet, () => {
    if (step() === "reset") return t("accountPasswordResetTitle");
    return step() === "register" || step() === "registerCode" ? t("accountRegister") : t("accountLogin");
  });
  const clock = createCodeClock();
  const account = signal(untracked(lastAccount));
  const password = signal("");
  const nickname = signal("");
  const code = signal("");
  const newPassword = signal("");
  const confirm = signal("");
  const replacesDevice = signal(false);
  const resetDone = signal(false);

  const id = () => account().trim();

  const go = (next: SignInStep) => {
    animateNextUpdate();
    batch(() => {
      form.check({});
      code.set("");
      if (next !== "deviceCode" && next !== "registerCode") clock.clear();
      resetDone.set(false);
      step.set(next);
    });
  };

  const finish = () => {
    lastAccount.set(untracked(id));
    Haptics.notification("success");
    sheet.onClose();
  };

  const accept = (result: AgentLoginResult, next: "deviceCode" | "registerCode") => {
    if (result.status === "ok") {
      finish();
      return;
    }
    clock.begin(untracked(id), result.ttlSeconds);
    replacesDevice.set(result.willReplaceDevices);
    if (untracked(step) !== next) go(next);
    else code.set("");
  };

  const register = async () => {
    const name = nickname().trim();
    accept(await auth.register({ email: id(), password: password(), ...(name === "" ? {} : { nickname: name }) }), "registerCode");
  };

  const signIn = async () => {
    try {
      accept(await auth.login({ account: id(), password: password() }), "deviceCode");
    } catch (error) {
      // 上次注册停在验证邮箱那一步：接着完成，不让用户重新填。
      if (error instanceof RpcError && error.reason === "registrationIncomplete" && id().includes("@")) await register();
      else throw error;
    }
  };

  const sendCode = async () => {
    const to = id();
    const { ttlSeconds } = await (step() === "reset" ? auth.sendPasswordResetCode({ email: to }) : auth.sendCode({ email: to }));
    animateNextUpdate();
    clock.begin(to, ttlSeconds);
    code.set("");
  };

  const codeProblem = () => (code().trim() === "" ? t("appAccountCodeRequired") : null);

  const actions: Record<SignInStep, () => Promise<unknown>> = {
    async password() {
      const problems = {
        account: id() === "" ? t("appAccountIdRequired") : null,
        password: password() === "" ? t("appAccountPasswordRequired") : null,
      };
      if (form.check(problems)) await form.run("submit", signIn, { context: "login", fields: ["account", "password"] });
    },
    async code() {
      if (!form.check({ account: emailProblem(id()) })) return;
      if (!clock.sentTo(id())) {
        await form.run("submit", sendCode, { name: t("accountSendCode"), context: "login", fields: ["account"] });
      } else if (form.check({ code: codeProblem() })) {
        const verify = async () => accept(await auth.verifyCode({ email: id(), code: code().trim() }), "deviceCode");
        await form.run("submit", verify, { context: "code", fields: ["account", "code"] });
      }
    },
    async deviceCode() {
      if (!form.check({ code: codeProblem() })) return;
      const verify = async () =>
        accept(await auth.loginVerify({ account: id(), password: password(), code: code().trim() }), "deviceCode");
      await form.run("submit", verify, { context: "code", fields: ["code"] });
    },
    async register() {
      const problems = {
        email: emailProblem(id()),
        password: passwordLength(password()) < MIN_PASSWORD_CHARS ? t("accountErrorPasswordTooShort") : null,
      };
      if (form.check(problems)) await form.run("submit", register, { context: "register", fields: ["email", "password"] });
    },
    async registerCode() {
      if (!form.check({ code: codeProblem() })) return;
      const verify = async () => accept(await auth.registerVerify({ email: id(), code: code().trim() }), "registerCode");
      await form.run("submit", verify, { context: "code", fields: ["code"] });
    },
    async reset() {
      if (!form.check({ email: emailProblem(id()) })) return;
      if (!clock.sentTo(id())) {
        await form.run("submit", sendCode, { name: t("accountSendCode"), context: "code", fields: ["email"] });
        return;
      }
      if (!form.check({ code: codeProblem(), ...newPasswordProblem(newPassword(), confirm(), null) })) return;
      const reset = async () => {
        await auth.resetPassword({ email: id(), code: code().trim(), newPassword: newPassword() });
      };
      if (!(await form.run("submit", reset, { context: "code", fields: ["email", "code"] }))) return;
      go("password");
      batch(() => {
        for (const secret of [password, newPassword, confirm]) secret.set("");
        resetDone.set(true);
      });
      Haptics.notification("success");
    },
  };

  /** 重发：密码登录与注册没有单独的发码方法，重新提交一次就会作废旧码并发新码。 */
  const resends: Partial<Record<SignInStep, () => Promise<void>>> = { deviceCode: signIn, registerCode: register, code: sendCode, reset: sendCode };

  return {
    form,
    clock,
    step,
    account,
    password,
    nickname,
    code,
    newPassword,
    confirm,
    replacesDevice,
    resetDone,
    go,
    back: () => BACK[step()],
    codeSent: () => clock.sentTo(id()),
    submit: () => untracked(() => actions[step()]()),
    resend: () =>
      untracked(() => {
        const send = resends[step()];
        return send === undefined || clock.cooldown() > 0
          ? Promise.resolve(false)
          : form.run("resend", send, { name: t("accountSendCode"), context: "login", fields: ["account", "email"] });
      }),
  };
}
