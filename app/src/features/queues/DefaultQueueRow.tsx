// 新建下载默认放入哪个队列。队列页与「下载任务」设置页共用。
import type { JSX } from "nsh";
import { signal } from "nsh";
import { t, translate } from "../../i18n";
import { queueLabelById } from "../../shared/downloads";
import { reasonOf, usePageHost } from "../../shell";
import { daemonField, settings } from "../../store";
import { Row, SelectSheet } from "../../ui";
import { SettingItem } from "../settings/app/focus";
import { defaultQueueId } from "./actions";
import { byPosition } from "./model";
import { labelOf, summaryOf } from "./text";

export const DEFAULT_QUEUE = "default_queue_id";

export function DefaultQueueRow(): JSX.Element {
  const host = usePageHost();
  const choosing = signal(false);
  const queues = () => byPosition(daemonField("queues") ?? []);
  const error = () => {
    const failure = settings.error(DEFAULT_QUEUE);
    return failure === null ? null : reasonOf(failure, host.name());
  };
  return (
    <SettingItem id={DEFAULT_QUEUE}>
      <Row
        title={t("setDefaultQueueSetting")}
        value={queueLabelById(translate, daemonField("queues") ?? [], defaultQueueId())}
        accessory="menu"
        readOnly={host.data.readonly()}
        error={error()}
        onPress={() => choosing.set(true)}
        testID="queue-default"
      />
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("setDefaultQueueSetting")}
        options={queues().map((queue) => ({ key: queue.queueId, label: labelOf(queue), detail: summaryOf(queue, undefined) }))}
        selected={defaultQueueId()}
        onSelect={(queueId) => void settings.set(DEFAULT_QUEUE, queueId)}
      />
    </SettingItem>
  );
}
