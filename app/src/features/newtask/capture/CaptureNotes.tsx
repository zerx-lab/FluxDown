// 新建面板顶部的说明：这次下载从哪里来、有什么要用户留意。
// 只说有没有登录状态，不显示 Cookie 与请求头的内容。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { BridgeError, type CaptureRequest, LOCAL_HOST_ID, native } from "../../../bridge";
import type { ShellFailure } from "../../../bridge/types";
import { t } from "../../../i18n";
import { isHttpUrl } from "../../../shared/links";
import { folderName, FolderSheet, hostErrorText, reasonOf, useFolderPicker } from "../../../shell";
import { hosts, session } from "../../../store";
import { animateNextUpdate } from "../../../theme";
import { Banner, Text } from "../../../ui";
import { destinationName, destinationValues } from "../destinations";
import type { NewTaskForm } from "../form";
import { siteOf } from "../results/text";
import { carriesLogin, pickDir, sourceDir } from "./blocker";

interface NoteProps {
  request: CaptureRequest;
  form: NewTaskForm;
}

export function CaptureNotes(props: NoteProps): JSX.Element {
  return (
    <View class="gap-3">
      <Origin request={props.request} form={props.form} />
      <FailureNote request={props.request} />
      <RoutingNote request={props.request} form={props.form} />
      <FolderNote request={props.request} form={props.form} />
    </View>
  );
}

const SOURCES: Readonly<Record<CaptureRequest["source"], () => string>> = {
  url: () => t("appIncomingFromApp"),
  share: () => t("appIncomingFromShare"),
  tile: () => t("appIncomingFromTile"),
  shortcut: () => t("appIncomingFromShortcut"),
  notification: () => t("appIncomingFromNotification"),
  browser: () => t("appIncomingFromBrowser"),
};

function Origin(props: NoteProps): JSX.Element {
  const facts = () => {
    const { source, referer } = props.request;
    const parts = [SOURCES[source](), siteOf(referer ?? ""), carriesLogin(props.form) ? t("appIncomingLogin") : ""];
    return parts.filter((part) => part !== "").join(" · ");
  };
  return (
    <Text variant="meta" tone="muted" testID="capture-origin">
      {facts()}
    </Text>
  );
}

/** 免打扰没有建成任务，或者内置浏览器里的文件引擎取不到。 */
function FailureNote(props: { request: CaptureRequest }): JSX.Element {
  return (
    <If when={props.request.failure}>
      {(failure) => (
        <If
          when={props.request.source === "browser" && failure().code === "unsupported"}
          else={<Banner tone="error" title={t("appIncomingNotStarted")} message={failureReason(failure())} />}
        >
          <WebOnlyNote message={failureReason(failure())} page={props.request.referer} />
        </If>
      )}
    </If>
  );
}

function failureReason({ code, message, text, data }: ShellFailure): string {
  const error = new BridgeError(code, message, data, text ?? null);
  switch (code) {
    case "unavailable":
    case "timeout":
    case "unauthorized":
    case "protocolIncompatible":
      return hostErrorText(session.hostId(), error);
    default:
      return reasonOf(error);
  }
}

/** 网页在内存里生成的、或要提交表单才有的文件：外壳给的原因可以直接显示（CONTRACT §3.11）。 */
function WebOnlyNote(props: { message: string; page: string | null }): JSX.Element {
  const failure = signal<string | null>(null);
  const open = async (url: string) => {
    failure.set(null);
    try {
      await native.system.openUrl({ url });
    } catch (error) {
      failure.set(reasonOf(error));
    }
  };
  const actions = () => {
    const { page } = props;
    return page !== null && isHttpUrl(page) ? [{ label: t("appIncomingOpenPage"), onPress: () => void open(page) }] : [];
  };
  return <Banner tone="warning" title={t("appIncomingWebOnly")} message={failure() ?? props.message} actions={actions()} />;
}

/** 命中了按文件类型选设备的规则，但没有发过去。用户改投别处后，原来那台设备的问题不用再说。 */
function RoutingNote(props: NoteProps): JSX.Element {
  const error = () => {
    const { routingError, suggestedTarget } = props.request;
    if (suggestedTarget === null) return routingError;
    const suggested = props.form.find(suggestedTarget);
    // 规则指的就是这部手机：直接在这里下载，没有要发送的对象。
    if (suggested?.kind === "host" && suggested.hostId === LOCAL_HOST_ID) return null;
    const values = suggested === null ? [suggestedTarget] : destinationValues(suggested);
    return values.join() === destinationValues(props.form.destination()).join() ? routingError : null;
  };
  const title = () => {
    const device = props.request.suggestedTarget === null ? "" : destinationName(props.form.destination(), props.form.devices());
    return device === "" ? t("appIncomingNotRouted") : t("appIncomingNotRoutedTo", { device });
  };
  return <If when={error()}>{(key) => <Banner tone="warning" title={title()} message={t(key())} />}</If>;
}

/** 来源应用指定的目录还没核对过，或者不能写；换了位置就消失。 */
function FolderNote(props: NoteProps): JSX.Element {
  const choose = (path: string | null) => {
    animateNextUpdate();
    pickDir(props.request, props.form, path);
  };
  const picker = useFolderPicker({
    value: () => "",
    onPick: choose,
    host: () => props.form.target.session(),
    checking: props.form.checkingFolder,
  });
  const blocked = () => props.request.saveDirState === "unwritable";
  const detail = (dir: string) => {
    if (blocked()) return t("appIncomingDirBlockedDetail", { dir });
    const destination = props.form.destination();
    if (destination.kind !== "host" || destination.hostId === LOCAL_HOST_ID) return t("appIncomingDirConfirmDetail", { dir });
    return t("appIncomingDirRemoteDetail", { dir, host: hosts.name(destination.hostId) });
  };
  return (
    <>
      <If when={sourceDir(props.request, props.form)}>
        {(dir) => (
          <Banner
            tone={blocked() ? "error" : "info"}
            title={t(blocked() ? "appIncomingDirBlocked" : "appIncomingDirConfirm")}
            message={picker.error() ?? detail(folderName(dir()))}
            actions={[
              { label: t("webFsPickTitle"), onPress: picker.open, busy: picker.busy() },
              { label: t("appIncomingDirDefault"), onPress: () => choose(null), disabled: picker.busy() },
            ]}
          />
        )}
      </If>
      <FolderSheet picker={picker} />
    </>
  );
}
