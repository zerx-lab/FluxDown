// 装好后缺外部组件时的说明：缺哪个、去哪里装；主机说装不了的直接写明，不给按钮。
import type { JSX } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { type MessageKey, t } from "../../../i18n";
import type { ComponentKind } from "../../../shared/protocol";
import { router, usePageHost } from "../../../shell";
import { Banner } from "../../../ui";

export const COMPONENT_TITLES: Readonly<Record<ComponentKind, MessageKey>> = {
  ffmpeg: "componentsFfmpegTitle",
  ytdlp: "componentsYtdlpTitle",
};

const titleOf = (name: string): string => {
  const key = COMPONENT_TITLES[name as ComponentKind];
  return key === undefined ? name : t(key);
};

/** `names` 是安装结果里缺的组件；装上之后自己消失。`leave` 在去组件页之前调用。 */
export function MissingComponents(props: { names: readonly string[]; leave?: () => void }): JSX.Element {
  const host = usePageHost();
  const status = (name: string) => host.data.daemonField("components")?.find((item) => item.component === name)?.status;
  const missing = () => props.names.filter((name) => (status(name)?.source ?? "none") === "none");
  /** 主机能在应用里装的那些；还不知道状态的按能装。 */
  const installable = () => missing().filter((name) => status(name)?.managedSupported !== false);
  const list = () => missing().map(titleOf).join(t("pluginResolverConflictJoin"));
  const message = () => {
    if (installable().length > 0) return t("appPluginMissingOn", { host: host.name(), names: list() });
    return host.hostId === LOCAL_HOST_ID
      ? t("appPluginMissingPhone", { names: list() })
      : t("appPluginMissingUnsupported", { host: host.name(), names: list() });
  };
  const open = () => {
    props.leave?.();
    router.push({ name: "settings", page: "pluginComponents" });
  };
  return (
    <If when={missing().length > 0}>
      <Banner
        tone="warning"
        title={t("pluginDepsMissingTitle")}
        message={message()}
        actions={installable().length > 0 ? [{ label: t("pluginDepsGoToComponents"), onPress: open }] : undefined}
      />
    </If>
  );
}