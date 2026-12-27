// 队列的上传限速：只有 BT 与 eD2K 会上传。
import type { JSX } from "nsh";
import { t } from "../../i18n";
import { session } from "../../store";
import { CommitNumber } from "../../ui";
import { registerQueueLimit, speedUnits } from "../queues/limits";
import type { QueueSectionProps } from "../queues/QueuePage";

function UploadLimit(props: QueueSectionProps): JSX.Element {
  return (
    <CommitNumber
      name="uploadLimitKbps"
      label={t("uploadLimit")}
      placeholder={t("appQueueNoLimit")}
      units={speedUnits()}
      value={props.queue.uploadLimitKbps}
      error={props.editor.error("uploadLimitKbps")}
      readOnly={session.readonly()}
      onSave={(uploadLimitKbps) => void props.editor.save({ uploadLimitKbps })}
      testID="queue-upload"
    />
  );
}

export function register(): void {
  registerQueueLimit({ id: "upload", component: UploadLimit });
}
