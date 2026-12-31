// 声音在另一个文件里的下载要靠主机上的 FFmpeg 合并：没装时在新建下载里先说清楚会得到两个文件，不拦下载。
import type { JSX } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import type { NewTaskNoticeProps } from "../../../shell";
import { hosts } from "../../../store";
import { Banner } from "../../../ui";
import { isInstalling } from "./managed";

export function AudioNotice(props: NewTaskNoticeProps): JSX.Element {
  /** 只在主机明确回报没装时给出：没连上、没回报、正在安装都不算。 */
  const missing = () => {
    const { data, separateAudio } = props;
    if (!separateAudio || data === null) return null;
    const status = data.daemonField("components")?.find((item) => item.component === "ffmpeg")?.status;
    return status?.source === "none" && !isInstalling(data, "ffmpeg") ? status : null;
  };
  const message = () => {
    const hostId = props.hostId ?? LOCAL_HOST_ID;
    return hostId === LOCAL_HOST_ID && missing()?.managedSupported === false
      ? t("appPluginFfmpegPhone")
      : t("appPluginFfmpegMissing", { host: hosts.name(hostId) });
  };
  const actions = () => {
    const open = props.openSettings;
    return open !== undefined && missing()?.managedSupported
      ? [{ label: t("pluginDepsGoToComponents"), onPress: () => open("pluginComponents") }]
      : undefined;
  };
  return (
    <If when={missing() !== null}>
      <Banner tone="warning" title={t("appPluginFfmpegTitle")} message={message()} actions={actions()} />
    </If>
  );
}
