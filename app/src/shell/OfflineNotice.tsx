// 页面或面板所属的主机断开时的横幅：写明是哪台主机、正在重连还是已经断开；已经断开时可以重试。
import type { JSX } from "nsh";
import { t } from "../i18n";
import { session } from "../store";
import { Banner } from "../ui";
import { usePageHost } from "./HostScoped";
import { offlineReason } from "./offlineReason";

/** 在 `HostScoped` 或随主机走的面板里使用；能操作时不占位置。 */
export function OfflineNotice(): JSX.Element {
  const host = usePageHost();
  return (
    <If when={offlineReason(host)}>
      {(reason) => (
        <Banner
          tone="warning"
          title={reason().title}
          message={reason().message}
          actions={reason().ended ? [{ label: t("mobileRetry"), icon: "refresh-cw", onPress: () => void session.retry() }] : undefined}
        />
      )}
    </If>
  );
}
