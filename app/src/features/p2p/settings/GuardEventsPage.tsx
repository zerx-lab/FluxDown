// 防吸血事件日志：规则命中、处置与名单变化，新的在前。
import type { JSX } from "nsh";
import { untracked, View } from "nsh";
import { fmt, t } from "../../../i18n";
import type { BtGuardEventDto } from "../../../shared/protocol";
import { BT_GUARD_EVENT_KIND_FILTER, BT_GUARD_RULE_FILTER, DEFAULT_EVENT_FILTER, type EventFilter, eventsQuery } from "../../../shared/settings";
import { HostTag, usePageHost, usePageState } from "../../../shell";
import { Page, Row, StatusDot, type StatusTone } from "../../../ui";
import { enumText } from "../task/guard";
import { factLines } from "./facts";
import { useFeed } from "./feed";
import { FeedList, FilterButton } from "./FeedList";

export function GuardEventsPage(): JSX.Element {
  const host = usePageHost();
  const filter = usePageState<EventFilter>("filter", () => DEFAULT_EVENT_FILTER);
  const feed = useFeed<BtGuardEventDto>(
    () => JSON.stringify(filter()),
    (offset, limit) => host.rpc.daemon.bt.guard.events.list({ ...eventsQuery(untracked(filter), 0, limit), offset }),
  );
  return (
    <Page title={t("btGuardTabEvents")} variant="pushed" tag={<HostTag />} scroll={false}>
      <FeedList
        feed={feed}
        filtered={filter().rule !== "all" || filter().kind !== "all"}
        emptyTitle={t("btGuardEventsEmpty")}
        testID="guard-events"
        filters={
          <View class="flex-row flex-wrap gap-2">
            <FilterButton
              label={t("btGuardColKind")}
              value={filter().kind}
              options={BT_GUARD_EVENT_KIND_FILTER.map((key) => ({ key, label: enumText("btGuardEventKind", key) }))}
              onChange={(kind) => filter.update((all) => ({ ...all, kind }))}
              testID="guard-kind"
            />
            <FilterButton
              label={t("btGuardColRule")}
              value={filter().rule}
              options={BT_GUARD_RULE_FILTER.map((key) => ({ key, label: enumText("btGuardRule", key) }))}
              onChange={(rule) => filter.update((all) => ({ ...all, rule: rule as EventFilter["rule"] }))}
              testID="guard-event-rule"
            />
          </View>
        }
      >
        {(event, index) => <EventRow event={event()} first={index() === 0} />}
      </FeedList>
    </Page>
  );
}

const TONES: Readonly<Record<string, StatusTone>> = { enforced: "error", observed: "warning", cloud_rejected: "error" };

function EventRow(props: { event: BtGuardEventDto; first: boolean }): JSX.Element {
  const joined = (parts: readonly string[]) => parts.filter((part) => part !== "").join(" · ");
  const description = () => {
    const { event } = props;
    const facts = factLines(event.detail);
    return [
      fmt.dateTime(event.at),
      joined([
        event.rule ? enumText("btGuardRule", event.rule) : "",
        event.mode ? enumText("btGuardMode", event.mode) : "",
        event.action ? enumText("btGuardAction", event.action) : "",
      ]),
      ...(facts.length > 0 ? facts : [event.detail ?? ""]),
    ]
      .filter((line) => line !== "")
      .join("\n");
  };
  return (
    <Row
      title={joined([enumText("btGuardEventKind", props.event.kind), props.event.ipGroup])}
      description={description()}
      leading={<StatusDot status={TONES[props.event.kind] ?? "idle"} />}
      margin="page"
      separator={!props.first}
      testID={`guard-event:${props.event.id}`}
    />
  );
}
