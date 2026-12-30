// 改昵称、改 Origin ID、改邮箱。
import type { JSX } from "nsh";
import { cleanup, effect, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import { emailOldCodeKey, OriginIdEditor, trimmedNickname, validNickname } from "../../shared/account";
import { isValidEmailAddress } from "../../shared/webhooks";
import { type SheetControl, toast, usePageHost } from "../../shell";
import { animateNextUpdate } from "../../theme";
import { Banner, Button, Checkbox, Field, IconButton, Text } from "../../ui";
import { AccountSheet, trackUser } from "./AccountSheet";
import { accountBlocked, accountErrorText, createCodeClock, createForm, type Form } from "./form";
import { CodeInput } from "./parts";

export function NicknameSheet(props: { sheet: SheetControl }): JSX.Element {
  const user = trackUser(() => props.sheet.onClose());
  const { profile } = usePageHost().rpc.agent;
  const form = createForm(props.sheet, () => t("accountNicknameEditTitle"));
  const name = signal(untracked(user)?.nickname ?? "");
  const submit = async () => {
    const nickname = trimmedNickname(name());
    if (!form.check({ nickname: validNickname(nickname) ? null : t("accountNicknameEditInvalid") })) return;
    const save = async () => {
      if (nickname !== user()?.nickname) await profile.changeNickname({ nickname });
    };
    if (await form.run("submit", save, { fields: ["nickname"] })) props.sheet.onClose();
  };
  return (
    <AccountSheet
      sheet={props.sheet}
      title={t("accountNicknameEditTitle")}
      form={form}
      action={t("queueSaveAction")}
      dirty={name() !== (user()?.nickname ?? "")}
      onSubmit={() => void submit()}
      testID="nickname"
    >
      <Field
        label={t("appAccountNickname")}
        value={name()}
        onChange={(value) => {
          name.set(value);
          form.clear("nickname");
        }}
        error={form.error("nickname")}
        disabled={form.running() !== null}
        clearable
        autoFocus
        returnKey="done"
        onSubmit={() => void submit()}
        testID="nickname-field"
      />
    </AccountSheet>
  );
}

const CHECK_DELAY = 400;

export function OriginIdSheet(props: { sheet: SheetControl }): JSX.Element {
  const user = trackUser(() => props.sheet.onClose());
  const host = usePageHost();
  const { profile } = host.rpc.agent;
  const blocked = accountBlocked(host);
  const title = () => t("accountOriginIdEditTitle");
  const form = createForm(props.sheet, title);
  /** 最近一次请求是随机生成：它失败后要重新生成，而不是检查框里的值。 */
  let rolled = false;
  const editor = new OriginIdEditor(untracked(user)?.originId ?? null, {
    checkOriginId(params) {
      rolled = false;
      return profile.checkOriginId(params);
    },
    randomOriginId() {
      rolled = true;
      return profile.randomOriginId();
    },
    async changeOriginId(params) {
      rolled = false;
      try {
        return await profile.changeOriginId(params);
      } catch (error) {
        // 面板收起后编辑器不再收结果。
        form.late.fail(title(), error, accountErrorText(error));
        throw error;
      }
    },
  });
  const draft = signal(editor.snapshot());
  effect(() => {
    const stop = editor.subscribe(() => draft.set(editor.snapshot()));
    cleanup(() => {
      stop();
      editor.invalidate();
    });
  });
  // 停手后再查是否可用。
  effect(() => {
    if (draft().check !== "checking") return;
    void draft().value;
    const timer = setTimeout(() => void editor.check(), CHECK_DELAY);
    cleanup(() => clearTimeout(timer));
  });
  const problem = () => {
    const { check, error } = draft();
    if (check === "invalid") return t("accountOriginIdInvalid");
    if (check === "taken") return t("accountOriginIdErrorTaken");
    return error === null ? null : accountErrorText(error);
  };
  const hint = () => {
    if (draft().check === "checking") return t("appAccountOriginIdChecking");
    return draft().check === "available" ? t("appAccountOriginIdFree") : undefined;
  };
  const submit = async () => {
    if (!(await editor.submit())) return;
    Haptics.notification("success");
    props.sheet.onClose();
  };
  return (
    <AccountSheet
      sheet={props.sheet}
      title={title()}
      description={t("accountOriginIdEditWarning")}
      form={form}
      action={t("accountOriginIdEditConfirm")}
      disabled={!draft().confirmed || draft().check !== "available" || draft().busy}
      dirty={draft().submittingId === null && draft().value !== ""}
      busy={draft().submittingId !== null}
      onSubmit={() => void submit()}
      testID="origin-id"
    >
      <Field
        label={t("accountOriginIdEditPlaceholder")}
        kind="number"
        value={draft().value}
        onChange={(value) => editor.setValue(value)}
        hint={hint()}
        error={problem()}
        disabled={draft().busy}
        trailing={
          <IconButton
            icon="refresh-cw"
            label={t("accountOriginIdEditRoll")}
            busy={draft().busy && draft().submittingId === null}
            disabled={blocked() || draft().busy}
            onPress={() => void editor.roll()}
          />
        }
        testID="origin-id-field"
      />
      <If when={draft().error !== null && !draft().busy}>
        <View class="-ml-3 items-start">
          <Button
            variant="ghost"
            size="sm"
            label={t("mobileRetry")}
            disabled={blocked()}
            onPress={() => (rolled ? void editor.roll() : editor.setValue(draft().value))}
            testID="origin-id-retry"
          />
        </View>
      </If>
      <Checkbox
        label={t("appAccountOriginIdOnce")}
        checked={draft().confirmed}
        onChange={(checked) => editor.setConfirmed(checked)}
        disabled={draft().busy}
        accessibilityLabel={t("appAccountOriginIdOnce")}
        testID="origin-id-confirm"
      />
    </AccountSheet>
  );
}

/** 先证明能收到原邮箱的信，再证明能收到新邮箱的信。 */
export function EmailSheet(props: { sheet: SheetControl }): JSX.Element {
  const user = trackUser(() => props.sheet.onClose());
  const { profile } = usePageHost().rpc.agent;
  const form = createForm(props.sheet, () => t("accountEmailChangeTitle"));
  const current = () => user()?.email ?? "";
  const opened = untracked(user);
  const oldClock = createCodeClock(opened === null ? undefined : { key: emailOldCodeKey(opened.id), to: opened.email });
  const newClock = createCodeClock();
  const oldCode = signal("");
  const email = signal("");
  const newCode = signal("");

  const target = () => email().trim();
  const step = () => {
    if (!oldClock.sentTo(current())) return "start";
    return newClock.sentTo(target()) ? "finish" : "target";
  };
  const action = () => {
    if (step() === "start") return t("accountSendCode");
    return step() === "target" ? t("accountEmailChangeSendNewCode") : t("accountEmailChangeTitle");
  };

  const sendOld = async () => {
    const { ttlSeconds } = await profile.sendEmailCode();
    animateNextUpdate();
    oldClock.begin(current(), ttlSeconds);
    oldCode.set("");
  };
  const sendNew = async () => {
    const to = target();
    const { ttlSeconds } = await profile.sendNewEmailCode({ email: to, code: oldCode().trim() });
    animateNextUpdate();
    newClock.begin(to, ttlSeconds);
    newCode.set("");
  };
  const change = async () => {
    await profile.changeEmail({ email: target(), oldCode: oldCode().trim(), newCode: newCode().trim() });
  };
  const emailProblem = () => {
    if (!isValidEmailAddress(target())) return t("accountEmailChangeInvalid");
    return target().toLowerCase() === current().toLowerCase() ? t("accountEmailChangeSame") : null;
  };

  const submit = async () => {
    const now = step();
    if (now === "start") {
      await form.run("submit", sendOld, { name: t("accountSendCode"), context: "code", fields: [] });
      return;
    }
    if (now === "target") {
      if (!form.check({ code: oldCode().trim() === "" ? t("accountEmailChangeOldCodeHint") : null, email: emailProblem() })) return;
      await form.run("submit", sendNew, { name: t("accountSendCode"), context: "code", fields: ["email", "code"] });
      return;
    }
    if (!form.check({ code: newCode().trim() === "" ? t("appAccountCodeRequired") : null })) return;
    if (!(await form.run("submit", change, { context: "code", fields: ["email", "code"] }))) return;
    oldClock.clear();
    Haptics.notification("success");
    toast.show({ tone: "success", text: t("accountEmailChangeSuccess") });
    props.sheet.onClose();
  };

  return (
    <AccountSheet
      sheet={props.sheet}
      title={t("accountEmailChangeTitle")}
      form={form}
      action={action()}
      dirty={oldCode() !== "" || email() !== "" || newCode() !== ""}
      onSubmit={() => void submit()}
      testID="email"
    >
      <If when={step() === "start"}>
        <Text tone="muted">{t("appAccountEmailStart", { email: current() })}</Text>
      </If>
      <If when={step() === "target"}>
        <Text tone="muted">{t("accountEmailChangeOldSubtitle", { email: current() })}</Text>
        <CodeInput
          label={t("accountEmailChangeOldCodePlaceholder")}
          value={oldCode}
          form={form}
          clock={oldClock}
          onResend={() => void form.run("resend", sendOld, { name: t("accountSendCode"), context: "code", fields: [] })}
        />
      </If>
      <If when={step() !== "start"}>
        <Field
          label={t("accountEmailChangeNewPlaceholder")}
          kind="email"
          autoComplete="off"
          value={email()}
          onChange={(value) => {
            email.set(value);
            form.clear("email");
          }}
          error={form.error("email")}
          disabled={form.running() !== null}
          testID="email-new"
        />
      </If>
      <If when={step() === "finish"}>
        <Text tone="muted">{t("accountEmailChangeCodeSubtitle", { email: target() })}</Text>
        <CodeInput
          value={newCode}
          form={form}
          clock={newClock}
          autoFocus
          onResend={() => void form.run("resend", sendNew, { name: t("accountSendCode"), context: "code", fields: [] })}
          onComplete={() => void submit()}
        />
        <WrongOldCode form={form} onRestart={() => newClock.clear()} />
      </If>
    </AccountSheet>
  );
}

/** 最后一步同时核对两个码；原邮箱的码也可能过期，要能回去重发。 */
function WrongOldCode(props: { form: Form; onRestart: () => void }): JSX.Element {
  return (
    <If when={props.form.error("code")}>
      <Banner tone="warning" title={t("appAccountEmailRestart")} />
      <Button
        variant="secondary"
        label={t("appAccountEmailRestartAction")}
        onPress={() => {
          props.form.clear("code");
          props.onRestart();
        }}
      />
    </If>
  );
}
