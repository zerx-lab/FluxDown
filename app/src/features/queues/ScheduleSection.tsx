// 每日定时启停。时刻与星期改在草稿里，写清效果后一起保存；两个时刻都没有时主机会当作没有启用，不能保存。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import { hosts, session } from "../../store";
import { Button, Chip, formatTime, Row, Section, Text, TimeRow } from "../../ui";
import type { QueueEditor } from "./editor";
import { daysOf, hasDay, isScheduleEmpty, overrun, parseTime } from "./model";
import type { ScheduleDraft } from "./scheduleDraft";
import { effectText, stopText, weekday } from "./text";

export function ScheduleSection(props: { draft: ScheduleDraft; error: QueueEditor["error"] }): JSX.Element {
  const { draft } = props;
  const schedule = draft.value;
  const lastDay = signal(false);
  const isOn = () => schedule().scheduleEnabled;
  const isEmpty = () => isScheduleEmpty(schedule());
  const locked = () => session.readonly() || draft.saving();

  const toggle = (on: boolean) => {
    lastDay.set(false);
    draft.toggle(on);
  };
  const toggleDay = (day: number) => {
    const next = daysOf(schedule().scheduleDays) ^ (1 << day);
    lastDay.set(next === 0);
    if (next !== 0) draft.change({ scheduleDays: next });
  };

  const warning = (): string | undefined => {
    if (lastDay()) return t("appQueuePickOneDay");
    const { scheduleStart: start, scheduleStop: stop } = schedule();
    if (start !== "" && start === stop) return t("appQueueSameTime");
    const late = overrun(schedule());
    return late === null
      ? undefined
      : t("appQueueOverrun", { startDay: weekday(late.start), start, stopDay: weekday(late.stop), stop });
  };
  const failure = () =>
    (["scheduleEnabled", "scheduleStart", "scheduleStop", "scheduleDays"] as const)
      .map((key) => props.error(key))
      .find((error) => error !== null);
  const isRemote = () => session.hostId() !== LOCAL_HOST_ID;

  return (
    <Section
      title={t("queueTabSchedule")}
      footer={isOn() && isRemote() ? t("appQueueScheduleHostTime", { host: hosts.name(session.hostId()) }) : undefined}
      testID="queue-schedule"
    >
      <Row
        title={t("queueScheduleEnable")}
        description={isOn() && isEmpty() ? t("scheduleNeedOneTime") : t("queueScheduleDesc")}
        toggle={{ checked: isOn(), onChange: toggle }}
        readOnly={locked()}
        error={failure()}
        testID="schedule-toggle"
      />
      <If when={isOn()}>
        <TimeRow
          title={t("queueScheduleStartLabel")}
          minutes={parseTime(schedule().scheduleStart)}
          onChange={(minutes) => draft.change({ scheduleStart: formatTime(minutes) })}
          readOnly={locked()}
          testID="schedule-start"
        />
        <TimeRow
          title={t("queueScheduleStopLabel")}
          minutes={parseTime(schedule().scheduleStop)}
          valueText={stopText(schedule())}
          onChange={(minutes) => draft.change({ scheduleStop: formatTime(minutes) })}
          readOnly={locked()}
          testID="schedule-stop"
        />
        <View class="gap-3 px-4 py-3">
          <Text>{t("queueScheduleDays")}</Text>
          <View class="flex-row flex-wrap gap-2">
            <Each of={[0, 1, 2, 3, 4, 5, 6]}>
              {(day) => (
                <Chip
                  label={weekday(day())}
                  selected={hasDay(schedule().scheduleDays, day())}
                  disabled={locked()}
                  onPress={() => toggleDay(day())}
                  testID={`schedule-day-${day()}`}
                />
              )}
            </Each>
          </View>
          <If when={warning()}>
            {(text) => (
              <View accessibilityLiveRegion="polite">
                <Text variant="meta" tone="warning">
                  {text()}
                </Text>
              </View>
            )}
          </If>
        </View>
        <If when={draft.unsaved() || draft.saving()}>
          <View class="gap-3 px-4 py-3">
            <View class="gap-1" accessibilityLiveRegion="polite">
              <Text weight="medium" testID="schedule-effect">
                {effectText(schedule()) || t("scheduleNeedOneTime")}
              </Text>
              <If when={!isEmpty()}>
                <Text variant="meta" tone="muted">
                  {t("appQueueSchedulePassed")}
                </Text>
              </If>
            </View>
            <View class="flex-row flex-wrap gap-2">
              <Button
                label={t("queueSaveAction")}
                busy={draft.saving()}
                disabled={session.readonly() || isEmpty()}
                onPress={() => void draft.save()}
                testID="schedule-save"
              />
              <Button
                variant="ghost"
                label={t("mobileGeneralDiscard")}
                disabled={draft.saving()}
                onPress={() => draft.discard()}
                testID="schedule-discard"
              />
            </View>
          </View>
        </If>
      </If>
    </Section>
  );
}
