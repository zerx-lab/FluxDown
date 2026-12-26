// 放进这个队列的新任务用什么目录、线程数与 User-Agent；没有填的跟随全局设置。
import type { JSX } from "nsh";
import { t } from "../../i18n";
import { HIGH_SEGMENTS_WARN_ABOVE, MAX_TASK_SEGMENTS, threadsRisk } from "../../shared/links";
import { FolderRow } from "../../shell";
import { session } from "../../store";
import { CommitNumber, CommitText, Section } from "../../ui";
import type { QueueSectionProps } from "./QueuePage";

export function DefaultsSection(props: QueueSectionProps): JSX.Element {
  const threadsHint = () => {
    const count = props.queue.defaultSegments;
    const risk = threadsRisk(count);
    if (risk === "none") return t("queueDefaultSegmentsHint");
    return t(risk === "danger" ? "threadsRiskSevereDesc" : "threadsRiskDesc", { count, limit: HIGH_SEGMENTS_WARN_ABOVE });
  };

  return (
    <Section title={t("appQueueDefaults")}>
      <FolderRow
        title={t("queueSaveDir")}
        value={props.queue.defaultSaveDir}
        inherit={t("queueUaInheritGlobal")}
        error={props.editor.error("defaultSaveDir")}
        readOnly={session.readonly()}
        onChange={(defaultSaveDir) => void props.editor.save({ defaultSaveDir })}
        testID="queue-folder"
      />
      <CommitNumber
        name="defaultSegments"
        label={t("queueDefaultSegments")}
        hint={threadsHint()}
        placeholder={t("auto")}
        max={MAX_TASK_SEGMENTS}
        value={props.queue.defaultSegments}
        error={props.editor.error("defaultSegments")}
        readOnly={session.readonly()}
        onSave={(defaultSegments) => void props.editor.save({ defaultSegments })}
        testID="queue-segments"
      />
      <CommitText
        name="defaultUserAgent"
        label={t("queueDefaultUserAgent")}
        hint={t("queueUaHint")}
        kind="code"
        placeholder={t("queueUaInheritGlobal")}
        value={props.queue.defaultUserAgent}
        error={props.editor.error("defaultUserAgent")}
        readOnly={session.readonly()}
        onSave={(defaultUserAgent) => void props.editor.save({ defaultUserAgent })}
        testID="queue-ua"
      />
    </Section>
  );
}
