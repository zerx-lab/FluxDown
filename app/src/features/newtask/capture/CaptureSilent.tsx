// 「以后直接下载」：「免打扰下载」在外部确认窗里就能打开。
import type { JSX } from "nsh";
import { signal } from "nsh";
import type { CaptureRequest } from "../../../bridge";
import { t } from "../../../i18n";
import { reasonOf } from "../../../shell";
import { agentField, session, settings } from "../../../store";
import { Row, Section } from "../../../ui";
import { captureTitle, SILENT, silentSignInNote } from "../../settings/app/CapturePage";
import { hostScope, lines } from "../../settings/app/rows";

/** 打开后写明去哪里关：下次不会再看到这个面板。没有链接的请求总要用户修改，不提供。 */
export function CaptureSilent(props: { request: CaptureRequest }): JSX.Element {
  const touched = signal(false);
  const silent = () => settings.flag(SILENT);
  const offered = () => props.request.links.length > 0 && agentField("preferences") !== undefined && (touched() || !silent());
  const problem = () => {
    const error = settings.error(SILENT);
    return error === null ? null : reasonOf(error);
  };
  const change = (checked: boolean) => {
    touched.set(true);
    void settings.set(SILENT, checked);
    // 确认窗可能马上就关掉，不等防抖。
    void settings.flush();
  };
  return (
    <If when={offered()}>
      <Section>
        <Row
          title={t("appIncomingSilent")}
          description={
            silent()
              ? t("appIncomingSilentOn", { page: captureTitle(), name: t("silentDownload") })
              : lines(t("appIncomingSilentDetail"), silentSignInNote(), hostScope())
          }
          toggle={{ checked: silent(), onChange: change }}
          readOnly={session.readonly()}
          error={problem()}
          testID="capture-silent"
        />
      </Section>
    </If>
  );
}
