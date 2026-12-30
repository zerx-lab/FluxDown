// 设置 / 修改密码、注销账号。两者都用当前密码或邮箱验证码证明是本人。
import type { JSX, Signal } from "nsh";
import { signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import { passwordCodeKey } from "../../shared/account";
import type { TtlResult } from "../../shared/protocol";
import { confirm, type SheetControl, toast, usePageHost } from "../../shell";
import { animateNextUpdate } from "../../theme";
import { Button, Field, Icon, type IconName, Text } from "../../ui";
import { AccountSheet, trackUser } from "./AccountSheet";
import { leave } from "./expiry";
import { type CodeClock, createCodeClock, createForm, type Form, hostLeft } from "./form";
import { CodeInput } from "./parts";
import { newPasswordProblem } from "./signInFlow";
import { NewPasswordFields } from "./SignInSheet";

interface Proof {
  byCode: Signal<boolean>;
  /** 没设过密码的账号只能用验证码。 */
  hasPassword: boolean;
  email: string;
  password: Signal<string>;
  code: Signal<string>;
  clock: CodeClock;
  form: Form;
  sendCode: () => Promise<TtlResult>;
}

function createProof(options: Pick<Proof, "hasPassword" | "email" | "form" | "sendCode"> & { memory: string }): Proof {
  return {
    ...options,
    byCode: signal(!options.hasPassword),
    password: signal(""),
    code: signal(""),
    clock: createCodeClock({ key: options.memory, to: options.email }),
  };
}

/** 验证码方式下还没有发码：主按钮先发码。 */
const needsCode = (proof: Proof): boolean => proof.byCode() && !proof.clock.sentTo(proof.email);

const proofProblem = (proof: Proof) =>
  proof.byCode()
    ? { code: proof.code().trim() === "" ? t("appAccountCodeRequired") : null }
    : { password: proof.password() === "" ? t("appAccountPasswordRequired") : null };

const proofParams = (proof: Proof) => (proof.byCode() ? { code: proof.code().trim() } : { currentPassword: proof.password() });

async function sendProofCode(proof: Proof, action: "submit" | "resend"): Promise<void> {
  const send = async () => {
    const { ttlSeconds } = await proof.sendCode();
    animateNextUpdate();
    proof.clock.begin(proof.email, ttlSeconds);
    proof.code.set("");
  };
  await proof.form.run(action, send, { name: t("accountSendCode"), context: "code", fields: [] });
}

function ProofFields(props: { proof: Proof; codeHint: string }): JSX.Element {
  const { proof } = props;
  const busy = () => proof.form.running() !== null;
  return (
    <View class="gap-2 self-stretch">
      <If when={!proof.byCode()}>
        <Field
          label={t("accountPasswordCurrentPlaceholder")}
          secret
          autoComplete="current-password"
          value={proof.password()}
          onChange={(value) => {
            proof.password.set(value);
            proof.form.clear("password");
          }}
          error={proof.form.error("password")}
          disabled={busy()}
          testID="account-current-password"
        />
      </If>
      <If when={needsCode(proof)}>
        <Text tone="muted">{props.codeHint}</Text>
      </If>
      <If when={proof.byCode() && !needsCode(proof)}>
        <Text tone="muted">{t("appAccountCodeSentTo", { email: proof.email })}</Text>
        <CodeInput value={proof.code} form={proof.form} clock={proof.clock} onResend={() => void sendProofCode(proof, "resend")} />
      </If>
      <If when={proof.hasPassword}>
        <View class="-ml-3 items-start">
          <Button
            variant="ghost"
            size="sm"
            label={proof.byCode() ? t("accountPasswordUseCurrentPassword") : t("accountPasswordUseEmailCode")}
            disabled={busy()}
            onPress={() => {
              animateNextUpdate();
              proof.form.check({});
              proof.byCode.update((byCode) => !byCode);
            }}
            testID="account-proof-switch"
          />
        </View>
      </If>
    </View>
  );
}

export function PasswordSheet(props: { sheet: SheetControl }): JSX.Element {
  const user = untracked(trackUser(() => props.sheet.onClose()));
  const { profile } = usePageHost().rpc.agent;
  const isNew = user?.hasPassword === false;
  const title = isNew ? "accountPasswordSetTitle" : "accountPasswordChangeTitle";
  const form = createForm(props.sheet, () => t(title));
  const newPassword = signal("");
  const again = signal("");
  const proof = createProof({
    hasPassword: !isNew,
    email: user?.email ?? "",
    memory: passwordCodeKey(user?.id ?? ""),
    form,
    sendCode: () => profile.sendPasswordCode(),
  });

  const submit = async () => {
    if (needsCode(proof)) {
      await sendProofCode(proof, "submit");
      return;
    }
    const current = proof.byCode() ? null : proof.password();
    if (!form.check({ ...proofProblem(proof), ...newPasswordProblem(newPassword(), again(), current) })) return;
    const change = async () => {
      await profile.changePassword({ newPassword: newPassword(), ...proofParams(proof) });
    };
    if (!(await form.run("submit", change, { context: proof.byCode() ? "code" : "generic", fields: ["password", "code"] }))) return;
    proof.clock.clear();
    Haptics.notification("success");
    toast.show({ tone: "success", text: t("accountPasswordChangeSuccess") });
    props.sheet.onClose();
  };

  return (
    <AccountSheet
      sheet={props.sheet}
      title={t(title)}
      description={t("appAccountPasswordEffect")}
      form={form}
      action={needsCode(proof) ? t("accountSendCode") : t(title)}
      dirty={[proof.password(), proof.code(), newPassword(), again()].some((value) => value !== "")}
      onSubmit={() => void submit()}
      testID="password"
    >
      <ProofFields proof={proof} codeHint={t("accountPasswordCodeHint", { email: proof.email })} />
      <If when={!needsCode(proof)}>
        <NewPasswordFields value={{ form, newPassword, confirm: again }} onSubmit={() => void submit()} />
      </If>
    </AccountSheet>
  );
}

export function DeleteAccountSheet(props: { sheet: SheetControl }): JSX.Element {
  const user = untracked(trackUser(() => props.sheet.onClose()));
  const host = usePageHost();
  const { profile } = host.rpc.agent;
  const form = createForm(props.sheet, () => t("accountDeleteTitle"));
  const deleted = signal(false);
  const proof = createProof({
    hasPassword: user?.hasPassword !== false,
    email: user?.email ?? "",
    memory: `delete:${user?.id ?? ""}`,
    form,
    sendCode: () => profile.sendDeleteCode(),
  });
  let asking = false;

  const submit = async () => {
    if (asking) return;
    if (needsCode(proof)) {
      await sendProofCode(proof, "submit");
      return;
    }
    if (!form.check(proofProblem(proof))) return;
    asking = true;
    const chosen = await confirm({
      title: t("accountDeleteAlertTitle"),
      message: t("accountDeleteAlertMessage"),
      actions: [{ id: "delete", label: t("accountDeleteConfirm"), destructive: true }],
    });
    asking = false;
    // 确认框不随面板收起：期间换了主机或账号，就不能再注销。
    if (chosen === null || hostLeft(host, t("accountDeleteTitle")) || form.late.closed()) return;
    const remove = async () => {
      await leave(() => profile.deleteAccount(proofParams(proof)));
      deleted.set(true);
    };
    if (!(await form.run("submit", remove, { context: proof.byCode() ? "code" : "generic", fields: ["password", "code"] }))) return;
    proof.clock.clear();
    toast.show({ tone: "success", text: t("accountDeleteSuccess") });
    props.sheet.onClose();
  };

  return (
    <AccountSheet
      sheet={props.sheet}
      title={t("accountDeleteTitle")}
      description={user?.email}
      form={form}
      action={needsCode(proof) ? t("accountSendCode") : t("accountDeleteConfirm")}
      destructive={!needsCode(proof)}
      settled={deleted() || form.running() === "submit"}
      onSubmit={() => void submit()}
      testID="delete-account"
    >
      <View class="gap-4 self-stretch">
        <Effect icon="cloud-off" title={t("appAccountDeleteCloud")} text={t("appAccountDeleteCloudText")} />
        <Effect icon="smartphone" title={t("appAccountDeleteLocal", { host: host.name() })} text={t("appAccountDeleteLocalText")} />
        <Effect icon="monitor-smartphone" title={t("appAccountDeleteDevices")} text={t("appAccountDeleteDevicesText")} />
      </View>
      <ProofFields proof={proof} codeHint={t("accountDeleteCodeHint", { email: proof.email })} />
    </AccountSheet>
  );
}

function Effect(props: { icon: IconName; title: string; text: string }): JSX.Element {
  return (
    <View class="flex-row gap-3">
      <Icon name={props.icon} size={20} tone="muted" />
      <View class="min-w-0 flex-1 gap-0.5">
        <Text weight="medium">{props.title}</Text>
        <Text variant="meta" tone="muted">
          {props.text}
        </Text>
      </View>
    </View>
  );
}
