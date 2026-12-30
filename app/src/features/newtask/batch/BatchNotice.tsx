// 以前的批次还在核对时的横幅：表单照常能用，进度与结果写在这里。
import type { JSX } from "nsh";
import { cleanup, untracked, View } from "nsh";
import { t } from "../../../i18n";
import { hosts } from "../../../store";
import { Banner, type BannerProps } from "../../../ui";
import { confirmDiscard, confirmReturnAll, listOf, missedMessage } from "./BatchStatus";
import { closeBatch, leaveBatch, type Run, shownRun, stopBatch, trackBatch } from "./runs";
import { reasonText } from "./text";

export interface BatchNoticeProps {
  run: Run;
  /** 表单正在提交：成功后面板会收起，这时放回来的链接会跟着丢掉。 */
  busy: boolean;
  /** 同 `BatchStatusProps.onReturn`。 */
  onReturn: (run: Run) => void;
}

export function BatchNotice(props: BatchNoticeProps): JSX.Element {
  const { id } = untracked(() => props.run);
  cleanup(() => {
    // 换成显示刚提交的批次时，不能把它收起来。
    const run = untracked(shownRun);
    if (run?.id !== id) return;
    // 成功的在这里已经说过，不再弹提示。
    if (run.stage.step === "done") closeBatch(run);
    else leaveBatch();
  });
  const banner = (): BannerProps => {
    const { run, busy, onReturn } = props;
    const { hostId, links, stage, total } = run;
    const host = hosts.name(hostId);
    switch (stage.step) {
      case "checking":
        return { tone: "info", title: t("appBatchCheckingOn", { host }), message: t("appBatchCheckingHint"), detail: listOf(run) };
      case "running":
        return {
          tone: "info",
          title: t("appBatchAdding", { host }),
          message: t("importProgress", { done: stage.done, total }),
          actions: [
            {
              label: stage.stopping ? t("importCancelling") : t("appBatchStop"),
              busy: stage.stopping,
              onPress: () => stopBatch(run),
            },
          ],
        };
      case "unknown":
        return {
          tone: "warning",
          title: t("appBatchUnknown", { host }),
          message: `${reasonText(hostId, stage.failure)}\n${t("appBatchCheckingHint")}`,
          detail: listOf(run),
          actions: [
            { label: t("mobileRetry"), onPress: () => void trackBatch(run.id) },
            {
              label: t("appBatchReturnAll"),
              disabled: busy,
              onPress: () => void confirmReturnAll().then((yes) => (yes ? onReturn(run) : undefined)),
            },
          ],
        };
      case "missed":
        return {
          tone: "warning",
          title: t("appBatchMissedOn", { n: links.length, host }),
          message: missedMessage(run),
          detail: listOf(run),
          actions: [
            { label: t("appBatchReturn"), disabled: busy, onPress: () => onReturn(run) },
            { label: t("mobileDiscard"), onPress: () => void confirmDiscard(run).then((yes) => (yes ? closeBatch(run) : undefined)) },
          ],
        };
      case "done":
        return { tone: "success", title: t("appBatchDoneOn", { n: total, host }), onClose: () => closeBatch(run) };
    }
  };
  return (
    <View testID="batch-notice">
      <Banner {...banner()} />
    </View>
  );
}
