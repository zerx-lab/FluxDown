// 登录失效后的原地登录：放在需要登录的面板最上面，登录面板叠在它上面，已填内容不动。
import type { JSX } from "nsh";
import { cleanup, effect, signal, untracked } from "nsh";
import { t } from "../../i18n";
import { type SheetControl, usePageHost } from "../../shell";
import { Banner } from "../../ui";
import { ended, endedText, holdSignIn } from "./expiry";
import { SignInSheet } from "./SignInSheet";

/** `settled` 为 true 时不再提示（账号刚注销、面板正在收起）。 */
export function Reauth(props: { settled?: boolean }): JSX.Element {
  const { data } = usePageHost();
  const mounted = signal(false);
  const open = () => mounted.set(true);
  effect(() => cleanup(holdSignIn(open)));
  return (
    <>
      <If when={data.agentField("session") === null && !props.settled}>
        <Banner
          tone="warning"
          title={endedText(ended()?.reason ?? null)}
          message={t("appAccountKeepsInput")}
          actions={[{ label: t("accountLogin"), onPress: open }]}
        />
      </If>
      <If when={mounted()}>
        <StackedSignIn onExited={() => mounted.set(false)} />
      </If>
    </>
  );
}

function StackedSignIn(props: { onExited: () => void }): JSX.Element {
  const open = signal(false);
  // 装好之后再打开，才有进场动画。
  effect(() => untracked(() => open.set(true)));
  const control: SheetControl = {
    get open() {
      return open();
    },
    onClose: () => open.set(false),
    onExited: () => props.onExited(),
  };
  return <SignInSheet sheet={control} stacked />;
}
