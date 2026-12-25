// 队列自己的并发数与限速；0 都表示不单独限制。
import type { JSX } from "nsh";
import { untracked } from "nsh";
import { t } from "../../i18n";
import { session, settings } from "../../store";
import { CommitNumber, Row, Section, Stepper } from "../../ui";
import { queueLimits, speedUnits } from "./limits";
import type { QueueSectionProps } from "./QueuePage";

const MAX_CONCURRENT = 1024;

export function LimitsSection(props: QueueSectionProps): JSX.Element {
  const concurrency = () => {
    const total = settings.number("max_concurrent_tasks");
    const own = props.queue.maxConcurrent;
    if (total <= 0) return undefined;
    if (own === 0) return t("appQueueConcurrentUnlimited", { n: total });
    return own > total ? t("appQueueConcurrentAboveGlobal", { n: total }) : undefined;
  };
  return (
    <Section title={t("appQueueLimits")}>
      <Row
        title={t("queueMaxConcurrent")}
        description={concurrency()}
        error={props.editor.error("maxConcurrent")}
        trailing={
          <Stepper
            value={props.queue.maxConcurrent}
            min={0}
            max={MAX_CONCURRENT}
            format={(value) => (value === 0 ? t("appQueueNoLimit") : String(value))}
            accessibilityLabel={t("queueMaxConcurrent")}
            disabled={session.readonly()}
            onChange={(maxConcurrent) => void props.editor.save({ maxConcurrent })}
          />
        }
        testID="queue-concurrent"
      />
      <CommitNumber
        name="speedLimitKbps"
        label={t("speedLimitTitle")}
        placeholder={t("appQueueNoLimit")}
        units={speedUnits()}
        value={props.queue.speedLimitKbps}
        error={props.editor.error("speedLimitKbps")}
        readOnly={session.readonly()}
        onSave={(speedLimitKbps) => void props.editor.save({ speedLimitKbps })}
        testID="queue-speed"
      />
      <Each of={queueLimits()} key={(limit) => limit.id}>
        {(limit) => {
          const Limit = untracked(limit).component;
          return <Limit queue={props.queue} editor={props.editor} />;
        }}
      </Each>
    </Section>
  );
}
