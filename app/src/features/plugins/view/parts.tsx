// 插件界面起来之前与停下之后的样子。
import type { JSX } from "nsh";
import { cleanup, signal, View } from "nsh";
import { t } from "../../../i18n";
import { EmptyState, Spinner, Text } from "../../../ui";

/** 载入超过这么久才显示占位（DESIGN §11）。 */
const PLACEHOLDER_AFTER_MS = 300;

export function Loading(): JSX.Element {
  const slow = signal(false);
  const timer = setTimeout(() => slow.set(true), PLACEHOLDER_AFTER_MS);
  cleanup(() => clearTimeout(timer));
  return (
    <If when={slow()}>
      <View class="flex-row items-center justify-center gap-2 self-stretch py-12">
        <Spinner />
        <Text tone="muted">{t("pluginViewLoading")}</Text>
      </View>
    </If>
  );
}

/** 停下的原因；`onReopen` 给出「重新打开」。 */
export function Stopped(props: { reason: string; detail?: string; onReopen?: () => void }): JSX.Element {
  return (
    <EmptyState
      icon="circle-alert"
      title={props.reason}
      message={props.detail}
      actions={props.onReopen ? [{ label: t("pluginViewReopen"), icon: "refresh-cw", onPress: () => props.onReopen?.() }] : undefined}
    />
  );
}
