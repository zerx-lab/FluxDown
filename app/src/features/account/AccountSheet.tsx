// 需要登录的账户面板的共同外形：失效后原地登录、整表错误、底部一个主按钮。
import type { Accessor, JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import type { CloudUser } from "../../shared/protocol";
import { OfflineNotice, type SheetControl, usePageHost, useUnsaved } from "../../shell";
import { Button, Sheet } from "../../ui";
import { accountBlocked, type Form } from "./form";
import { FormError } from "./parts";
import { Reauth } from "./Reauth";

/** 面板为谁打开。登录失效后仍保留这个人；换成另一个账号登录时调用 `onChanged`，旧内容不能用在新账号上。 */
export function trackUser(onChanged: () => void): Accessor<CloudUser | null> {
  const { data } = usePageHost();
  const user = signal<CloudUser | null>(untracked(() => data.agentField("session"))?.user ?? null);
  effect(() => {
    const next = data.agentField("session")?.user;
    if (next === undefined) return;
    untracked(() => {
      const before = user();
      if (before !== null && before.id !== next.id) onChanged();
      else user.set(next);
    });
  });
  return user;
}

export interface AccountSheetProps {
  sheet: SheetControl;
  title: string;
  description?: string;
  form: Form;
  /** 主按钮，动词开头。 */
  action: string;
  onSubmit: () => void;
  destructive?: boolean;
  disabled?: boolean;
  /** 填过还没提交的内容；关闭或换主机前先问。密码仍只留在内存里。 */
  dirty?: boolean;
  /** 提交不经过 `form` 的面板自己给出忙碌状态。 */
  busy?: boolean;
  /** 已完成、正在收起。 */
  settled?: boolean;
  testID: string;
  children: JSX.Element;
}

export function AccountSheet(props: AccountSheetProps): JSX.Element {
  const host = usePageHost();
  const blocked = accountBlocked(host);
  useUnsaved(
    () => props.dirty === true && props.form.running() !== "submit",
    () => props.title,
  );
  return (
    <Sheet
      {...props.sheet}
      title={props.title}
      description={props.description}
      footer={
        <Button
          block
          variant={props.destructive ? "destructive" : "primary"}
          label={props.action}
          busy={props.busy || props.form.running() === "submit"}
          disabled={blocked() || props.disabled || (props.form.running() !== null && props.form.running() !== "submit")}
          onPress={() => props.onSubmit()}
          testID={`${props.testID}-submit`}
        />
      }
      testID={props.testID}
    >
      <Reauth settled={props.settled} />
      <OfflineNotice />
      {props.children}
      <FormError form={props.form} />
    </Sheet>
  );
}
