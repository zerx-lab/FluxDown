// 邮件渠道的收件地址：账号邮箱直接可用，其他地址先用验证码证明是本人的。
import type { JSX, Signal } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import {
  addEmail,
  canAddMoreEmails,
  canSendEmailCode,
  canVerifyEmail,
  EMAIL_MAX_ADDRESSES,
  isAccountEmail,
  isReaddingAccount,
  newEmailStatus,
  removeEmail,
} from "../../shared/webhooks";
import { usePageHost } from "../../shell";
import { animateNextUpdate } from "../../theme";
import { Button, Card, Field, IconButton, OtpField, Row, Text } from "../../ui";
import { createEdits } from "./data";
import { pushErrorText } from "./push";

export interface RecipientsProps {
  list: Signal<string[]>;
  /** 正在添加的地址；面板据此算作未保存的内容。 */
  draft: Signal<string>;
  /** 保存时这个地址还没加进列表，在输入框下说明。 */
  unfinished: Signal<boolean>;
  accountEmail: string;
  disabled: boolean;
}

export function Recipients(props: RecipientsProps): JSX.Element {
  const adding = signal(false);
  const close = () => {
    animateNextUpdate();
    props.draft.set("");
    props.unfinished.set(false);
    adding.set(false);
  };
  const change = (next: string[]) => {
    animateNextUpdate();
    props.list.set(next);
  };
  return (
    <View class="gap-2 self-stretch">
      <Text variant="meta" weight="medium">
        {t("cloudNotifyEmailRecipients", { n: props.list().length, max: EMAIL_MAX_ADDRESSES })}
      </Text>
      <Card>
        <Each of={props.list()} key={(address) => address}>
          {(address) => (
            <Row
              title={address()}
              description={isAccountEmail(address(), props.accountEmail) ? t("cloudNotifyEmailUseAccount") : t("cloudNotifyEmailVerified")}
              control={
                props.list().length > 1 ? (
                  <IconButton
                    icon="x"
                    tone="muted"
                    label={t("appPushEmailRemove", { email: address() })}
                    disabled={props.disabled}
                    onPress={() => change(removeEmail(untracked(props.list), address()))}
                  />
                ) : undefined
              }
            />
          )}
        </Each>
      </Card>
      <If when={canAddMoreEmails(props.list())} else={<Limit />}>
        <If
          when={adding()}
          else={
            <Button
              variant="ghost"
              icon="plus"
              label={t("cloudNotifyEmailAdd")}
              disabled={props.disabled}
              onPress={() => {
                animateNextUpdate();
                adding.set(true);
              }}
              testID="push-email-add"
            />
          }
        >
          <NewAddress
            list={props.list()}
            address={props.draft}
            unfinished={props.unfinished}
            accountEmail={props.accountEmail}
            disabled={props.disabled}
            onAdd={(address) => {
              change(addEmail(untracked(props.list), address, untracked(() => props.accountEmail)));
              close();
            }}
            onCancel={close}
          />
        </If>
      </If>
    </View>
  );
}

function Limit(): JSX.Element {
  return (
    <Text variant="meta" tone="muted">
      {t("cloudNotifyEmailMaxReached", { max: EMAIL_MAX_ADDRESSES })}
    </Text>
  );
}

interface NewAddressProps {
  list: readonly string[];
  address: Signal<string>;
  unfinished: Signal<boolean>;
  accountEmail: string;
  disabled: boolean;
  onAdd: (address: string) => void;
  onCancel: () => void;
}

/** 已发出的验证码；换了地址就不适用。 */
interface Sent {
  to: string;
  minutes: number;
  resendAt: number;
}

function NewAddress(props: NewAddressProps): JSX.Element {
  const host = usePageHost();
  const edits = createEdits(host, { describe: pushErrorText(host) });
  const address = props.address;
  const code = signal("");
  const left = signal(false);
  const sent = signal<Sent | null>(null);
  const now = signal(Date.now());

  const current = () => {
    const value = sent();
    return value !== null && value.to === address().trim() ? value : null;
  };
  const cooldown = () => Math.max(0, Math.ceil(((current()?.resendAt ?? 0) - now()) / 1000));
  effect(() => {
    if (sent() === null) return;
    const timer = setInterval(() => now.set(Date.now()), 1000);
    return () => clearInterval(timer);
  });

  const problem = () => {
    const status = newEmailStatus(address(), props.list);
    if (status === "exists") return t("cloudNotifyEmailExists");
    return left() && status === "invalid" ? t("cloudNotifyEmailAddressInvalid") : null;
  };
  const accountAddress = () => isReaddingAccount(address(), props.list, props.accountEmail);

  const send = () =>
    edits.load("send", async () => {
      props.unfinished.set(false);
      const to = untracked(address).trim();
      const result = await host.rpc.agent.cloudNotify.sendEmailCode({ address: to });
      code.set("");
      now.set(Date.now());
      animateNextUpdate();
      sent.set({ to, minutes: Math.max(1, Math.ceil(result.expiresInSecs / 60)), resendAt: Date.now() + result.resendAfterSecs * 1000 });
    });
  const verify = async () => {
    const [to, digits, ready] = untracked(
      () => [address().trim(), code().trim(), canVerifyEmail(address(), code(), props.list, props.accountEmail)] as const,
    );
    if (!ready) return;
    const ok = await edits.load("verify", () => host.rpc.agent.cloudNotify.verifyEmail({ address: to, code: digits }));
    if (!ok) return;
    Haptics.notification("success");
    props.onAdd(to);
  };

  return (
    <View class="gap-3 self-stretch">
      <Field
        label={t("cloudNotifyEmailAddress")}
        value={address()}
        onChange={(value) => {
          props.unfinished.set(false);
          address.set(value);
        }}
        kind="email"
        autoComplete="email"
        autoFocus
        hint={accountAddress() ? undefined : t("cloudNotifyEmailVerifyHint")}
        error={props.unfinished() ? t("appPushEmailUnfinished") : (problem() ?? edits.error("send"))}
        disabled={props.disabled || edits.busy("verify")}
        onBlur={() => left.set(true)}
        testID="push-email-address"
      />
      <If when={current()}>
        {(value) => (
          <OtpField
            label={t("cloudNotifyEmailCode")}
            hint={t("cloudNotifyEmailCodeSent", { email: value().to, minutes: value().minutes })}
            value={code()}
            onChange={(next) => code.set(next)}
            onComplete={() => void verify()}
            error={edits.error("verify")}
            disabled={props.disabled || edits.busy("verify")}
            autoFocus
            testID="push-email-code"
          />
        )}
      </If>
      <View class="flex-row flex-wrap gap-3">
        <If
          when={accountAddress()}
          else={
            <Button
              variant="secondary"
              label={cooldown() > 0 ? t("cloudNotifyEmailResendIn", { s: cooldown() }) : t("cloudNotifyEmailSendCode")}
              busy={edits.busy("send")}
              disabled={
                props.disabled || host.data.readonly() || cooldown() > 0 || edits.busy("verify") || !canSendEmailCode(address(), props.list, props.accountEmail)
              }
              onPress={() => void send()}
              testID="push-email-send"
            />
          }
        >
          <Button variant="secondary" label={t("cloudNotifyEmailAdd")} disabled={props.disabled} onPress={() => props.onAdd(untracked(address))} />
        </If>
        <Button variant="ghost" label={t("cancel")} disabled={edits.busy("verify")} onPress={() => props.onCancel()} />
      </View>
    </View>
  );
}
