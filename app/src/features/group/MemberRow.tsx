// 任务组里的一个成员：与下载列表同样的动作，点开进任务详情。
import type { JSX } from "nsh";
import { View } from "nsh";
import { fmt, t } from "../../i18n";
import type { DownloadTaskView } from "../../shared/downloads";
import { router, taskActions, taskMenu, taskNotes } from "../../shell";
import { session, task, taskRuntime, taskView } from "../../store";
import { ContextMenu, FileIcon, FlowTrack, IconButton, PAGE_COLUMN, Row } from "../../ui";
import { explainFailure } from "../task/failure";
import { pendingText } from "../task/model";
import { nameOrLink } from "../task/name";
import { flowState } from "./actions";

const sizeText = (view: DownloadTaskView): string =>
  view.sizeBytes > 0
    ? `${fmt.bytes(view.downloadedBytes)} / ${fmt.bytes(view.sizeBytes)}`
    : view.downloadedBytes > 0
      ? fmt.bytes(view.downloadedBytes)
      : "";

/** 一行次信息；失败的原因由行内错误显示。 */
export function memberDetail(view: DownloadTaskView): string {
  const parts: string[] = [];
  switch (view.state) {
    case "downloading":
      parts.push(sizeText(view));
      if (view.speed) parts.push(fmt.speed(view.speed));
      if (view.etaSeconds !== null && !session.readonly()) parts.push(fmt.eta(view.etaSeconds));
      break;
    case "pending":
      parts.push(pendingText(view), sizeText(view));
      break;
    case "paused":
      parts.push(t("statusPaused"), sizeText(view));
      break;
    case "completed":
      parts.push(view.fileMissing ? t("appGroupFileMissing") : view.sizeBytes > 0 ? fmt.bytes(view.sizeBytes) : t("statusCompleted"));
      break;
    case "failed":
      break;
  }
  return parts.filter((part) => part !== "").join(" · ");
}

export function MemberRow(props: { taskId: string; first: boolean }): JSX.Element {
  const view = () => taskView(props.taskId);
  const dto = () => task(props.taskId);
  const name = () => nameOrLink(view()?.name ?? "", view()?.url ?? "") || props.taskId;
  const action = () => {
    const member = dto();
    return member === undefined ? undefined : taskActions("list", "bar", [member])[0];
  };
  const detail = () => {
    const current = view();
    const member = dto();
    if (current === undefined || member === undefined) return undefined;
    return [memberDetail(current), ...taskNotes(member)].filter((part) => part !== "").join(" · ") || undefined;
  };
  const failure = () => {
    const current = view();
    return current?.state === "failed" ? explainFailure(current.errorMessage).reason : null;
  };
  /** 走到一半的才画进度；没开始的画一条空线没有信息。 */
  const flowing = () => {
    const current = view();
    if (current === undefined) return undefined;
    const { state, downloadedBytes } = current;
    return state === "downloading" || ((state === "paused" || state === "pending") && downloadedBytes > 0) ? current : undefined;
  };
  return (
    <View class={PAGE_COLUMN}>
      <ContextMenu title={name()} items={dto() === undefined ? [] : taskMenu("list", [dto()!])}>
        <Row
          title={name()}
          description={detail()}
          error={failure()}
          errorLines={2}
          leading={<FileIcon name={name()} kind={view()?.kind} />}
          control={
            <If when={action()}>
              {(entry) => (
                <IconButton
                  icon={entry().icon([dto()!])}
                  label={`${entry().label([dto()!])} ${name()}`}
                  tone="primary"
                  disabled={session.readonly() || typeof entry().state([dto()!]) === "object"}
                  onPress={() => {
                    const member = dto();
                    if (member !== undefined) void entry().run([member]);
                  }}
                />
              )}
            </If>
          }
          onPress={() => router.push({ name: "task", taskId: props.taskId })}
          accessory="none"
          margin="page"
          separator={!props.first}
          testID={`member-${props.taskId}`}
        />
        <If when={flowing()}>
          {(current) => (
            <View class="pb-3 pl-15 pr-4 @[600px]:pl-17 @[600px]:pr-6">
              <FlowTrack
                id={`member-${props.taskId}`}
                value={current().sizeBytes > 0 ? current().progress : null}
                totalBytes={current().sizeBytes}
                segments={taskRuntime(props.taskId)?.segments.map((segment) => ({ ...segment, active: segment.active ?? undefined }))}
                state={flowState(current())}
                accessibilityLabel={name()}
              />
            </View>
          )}
        </If>
      </ContextMenu>
    </View>
  );
}
