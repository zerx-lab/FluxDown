// 连接：先看此刻每条连接走到哪，再是线程、代理与请求头，最后是来源构成与参与的节点。
import type { JSX } from "nsh";
import { computed, List, signal, View } from "nsh";
import { fmt, type MessageKey, t, translate } from "../../i18n";
import { composeSources, detectProtocol, formatPercent, type SourceKind, transferRouteLabel } from "../../shared/downloads";
import { manualProxyUrl, PROXY_CHOICES, type ProxyChoice, proxyWire } from "../../shared/links";
import { TASK_STATUS, type TaskEditCapabilities, type TaskSegmentDto } from "../../shared/protocol";
import { displayEndpoint } from "../../shared/settings";
import { usePageHost, usePageState } from "../../shell";
import { Card, Disclosure, ProgressLine, Section, SegmentMap, SelectSheet, Text } from "../../ui";
import { type EditKey, useSaving } from "./editing";
import { isOpenRecording } from "./rules";
import { ProxyEditor, RequestEditor, ThreadsEditor } from "./editors";
import { FieldRow, SettingsFailure } from "./fields";
import { latestNodes } from "./logText";
import { sameJson, type TaskFacts, useTaskFacts, useTaskScope } from "./scope";
import { useActivity } from "./useActivity";

export function Connections(props: { taskId: string }): JSX.Element {
  const facts = useTaskFacts(() => props.taskId);
  return (
    <If when={facts()}>
      {(current) => (
        <View class="gap-6 self-stretch">
          <Segments taskId={props.taskId} />
          <SettingsFailure />
          <Settings facts={current()} />
          <Sources taskId={props.taskId} />
          <Nodes taskId={props.taskId} />
        </View>
      )}
    </If>
  );
}

const PROXY_LABELS: Readonly<Record<ProxyChoice, MessageKey>> = {
  follow: "taskProxyChoiceFollow",
  direct: "taskProxyChoiceDirect",
  system: "taskProxyChoiceSystem",
  globalManual: "taskProxyChoiceGlobalManual",
  custom: "taskProxyChoiceCustom",
};

function Settings(props: { facts: TaskFacts }): JSX.Element {
  const { data } = usePageHost();
  const { editable, slot } = useTaskScope();
  const done = () => props.facts.status === TASK_STATUS.completed;
  const can = (name: keyof TaskEditCapabilities) => !isOpenRecording(props.facts) && editable.snapshot()?.capabilities[name] === true;
  /** 已完成的原因写在整组下面，不逐行重复。 */
  const why = (name: keyof TaskEditCapabilities) =>
    editable.snapshot() !== null && !done() && !can(name) ? t("taskEditUnsupported") : undefined;
  const editing = (key: EditKey, capability: keyof TaskEditCapabilities) => slot.shows(key) && can(capability);
  const opener = (key: EditKey, capability: keyof TaskEditCapabilities) => (can(capability) ? () => slot.open(key) : undefined);

  const threads = () => {
    const count = editable.snapshot()?.segments;
    return count === undefined ? undefined : count === 0 ? t("auto") : String(count);
  };
  /** 有分段时，活跃的条数已经写在连接图下面。 */
  const active = computed(() => {
    const runtime = data.taskRuntime(props.facts.taskId);
    if (props.facts.status !== TASK_STATUS.downloading || runtime === undefined || (runtime.segments?.length ?? 0) > 0) return null;
    return runtime.activeTransfers ?? null;
  });
  const request = () => {
    const snapshot = editable.snapshot();
    if (snapshot === null) return undefined;
    const headers = Object.keys(snapshot.headers).length;
    const parts = [
      ...(snapshot.properties.userAgent === "" ? [] : ["User-Agent"]),
      ...(headers === 0 ? [] : [t("appTaskHeaderCount", { n: headers })]),
      ...(snapshot.cookiesConfigured ? ["Cookie"] : []),
    ];
    return parts.length === 0 ? t("detailNotSet") : parts.join(" · ");
  };
  const overHttp = () => /^https?:/i.test(props.facts.url);

  return (
    <Section footer={done() ? t("appTaskLockedDone") : undefined}>
      <If
        when={editing("threads", "segments")}
        else={
          <FieldRow
            title={t("configuredThreads")}
            value={threads()}
            description={why("segments")}
            onEdit={opener("threads", "segments")}
            testID="task-threads"
          />
        }
      >
        <ThreadsEditor taskId={props.facts.taskId} />
      </If>
      <If when={active() !== null}>
        <FieldRow title={t("taskActiveTransfers")} value={String(active())} testID="task-active" />
      </If>
      <If when={transferRouteLabel(translate, props.facts.autoRoute)}>
        {(route) => <FieldRow title={t("taskRoute")} description={route()} testID="task-route" />}
      </If>
      <Proxy facts={props.facts} editing={editing("proxy", "proxy")} onEdit={opener("proxy", "proxy")} why={why("proxy")} />
      <If when={overHttp()}>
        <If
          when={editing("request", "request")}
          else={
            <FieldRow
              title={t("taskEditHeaders")}
              description={why("request") ?? request()}
              onEdit={opener("request", "request")}
              testID="task-request"
            />
          }
        >
          <RequestEditor taskId={props.facts.taskId} />
        </If>
      </If>
    </Section>
  );
}

function Proxy(props: { facts: TaskFacts; editing: boolean; onEdit?: () => void; why?: string }): JSX.Element {
  const { data } = usePageHost();
  const { editable, slot } = useTaskScope();
  const choosing = signal(false);
  const saving = useSaving({ taskId: () => props.facts.taskId, what: "taskProxy" });
  const manual = () => manualProxyUrl(data.daemonField("config")?.values ?? {});
  const choices = () => PROXY_CHOICES.filter((choice) => choice !== "globalManual" || manual() !== "");
  const choiceOf = (url: string) =>
    choices().find((choice) => choice !== "custom" && proxyWire(choice, manual(), "") === url) ?? "custom";
  const current = () => choiceOf(props.facts.proxyUrl);
  const text = () => (current() === "custom" ? displayEndpoint(props.facts.proxyUrl) : t(PROXY_LABELS[current()]));
  const choose = (choice: ProxyChoice) => {
    if (choice === "custom") {
      saving.clear();
      slot.open("proxy");
      return;
    }
    void saving.run(() => editable.save({ proxyUrl: proxyWire(choice, manual(), "") }, null));
  };
  return (
    <>
      <If
        when={props.editing}
        else={
          <FieldRow
            title={t("taskProxy")}
            value={text()}
            description={props.why}
            onEdit={props.onEdit && (() => choosing.set(true))}
            busy={saving.busy()}
            error={saving.failure()?.reason ?? null}
            testID="task-proxy"
          />
        }
      >
        <ProxyEditor taskId={props.facts.taskId} initial={(url) => (choiceOf(url) === "custom" ? url : "")} />
      </If>
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("taskProxy")}
        description={t("taskProxyDesc")}
        options={choices().map((key) => ({ key, label: t(PROXY_LABELS[key]) }))}
        selected={current()}
        onSelect={choose}
        testID="task-proxy-sheet"
      />
    </>
  );
}

const SOURCES: Readonly<Partial<Record<SourceKind, { label: MessageKey; fill: string }>>> = {
  origin: { label: "sourceOrigin", fill: "bg-primary" },
  cdn: { label: "sourceCdn", fill: "bg-success" },
  proxy: { label: "sourceProxy", fill: "bg-warning" },
  nic: { label: "sourceNic", fill: "bg-muted-foreground" },
  community: { label: "sourceCommunity", fill: "bg-primary-soft" },
};

/** 已下载的数据各来自哪里。只有源站时一句话说完，不画图。 */
function Sources(props: { taskId: string }): JSX.Element {
  const { data } = usePageHost();
  const composition = computed(
    () => {
      const dto = data.task(props.taskId);
      if (dto === undefined) return null;
      const bytes = data.taskRuntime(props.taskId)?.sourceBytes ?? dto.sourceBytes;
      const made = composeSources(detectProtocol(dto.url, dto.fileName), dto.downloadedBytes, bytes);
      return made.empty ? null : made;
    },
    { equals: sameJson },
  );
  return (
    <If when={composition()}>
      {(made) => (
        <Section title={t("detailSourcesTitle")} testID="task-sources">
          <View class="gap-3 p-4">
            <If when={made().acceleratedShare > 0} else={<Text>{t("sourcesNoAccel")}</Text>}>
              <View class="h-2 flex-row gap-0.5 overflow-hidden rounded-full" accessibilityElementsHidden>
                <Each of={made().slices} key={(slice) => slice.kind}>
                  {(slice) => (
                    <View class={`h-full ${SOURCES[slice().kind]?.fill ?? ""}`} style={{ flexGrow: slice().fraction, flexBasis: 0 }} />
                  )}
                </Each>
              </View>
              <Each of={made().slices} key={(slice) => slice.kind}>
                {(slice) => (
                  <View class="flex-row items-center gap-3" accessible>
                    <View class={`size-2 rounded-full ${SOURCES[slice().kind]?.fill ?? ""}`} />
                    <View class="min-w-0 flex-1">
                      <Text>{t(SOURCES[slice().kind]?.label ?? "sourceOrigin")}</Text>
                    </View>
                    <Text tone="muted" numeric>
                      {fmt.bytes(slice().bytes)}
                    </Text>
                    <Text numeric>{formatPercent(slice().fraction)}</Text>
                  </View>
                )}
              </Each>
            </If>
          </View>
        </Section>
      )}
    </If>
  );
}

function Nodes(props: { taskId: string }): JSX.Element {
  const activity = useActivity(() => props.taskId);
  const nodes = computed(() => latestNodes(activity.entries()), { equals: sameJson });
  const usage = (bytes: number, speed: number) =>
    [...(bytes > 0 ? [fmt.bytes(bytes)] : []), ...(speed > 0 ? [fmt.speed(speed)] : [])].join(" · ");
  return (
    <If when={nodes().length > 0}>
      <Section title={t("appTaskNodes")} testID="task-nodes">
        <Each of={nodes()} key={(node) => node.name}>
          {(node) => (
            <FieldRow
              title={node().name}
              description={node().origin ?? undefined}
              value={usage(node().bytes, node().bytesPerSecond) || undefined}
              copy={node().name}
            />
          )}
        </Each>
      </Section>
    </If>
  );
}

/** 连接图与逐段进度：分段可能有几百个，逐段的行收起时不创建，展开后只创建看得见的。 */
function Segments(props: { taskId: string }): JSX.Element {
  const { data } = usePageHost();
  const open = usePageState("segments", () => false);
  const segments = () => data.taskRuntime(props.taskId)?.segments ?? [];
  const running = () => data.task(props.taskId)?.status === TASK_STATUS.downloading;
  /** 总大小未知时，主机给的分段末尾没有意义。 */
  const sized = () => {
    const dto = data.task(props.taskId);
    return dto !== undefined && (dto.totalBytes > 0 || dto.status === TASK_STATUS.completed);
  };
  const summary = () => {
    const all = segments();
    const active = running() ? all.filter((segment) => segment.active === true).length : 0;
    return active > 0 ? t("segmentsDownloading", { active, total: all.length }) : t("appTaskSegmentCount", { n: all.length });
  };
  return (
    <If when={segments().length > 0}>
      <View class="gap-1 self-stretch">
        {/* 大小未知时每段有多长也不知道，没有比例可画。 */}
        <If when={sized()}>
          <Card padding="md">
            <SegmentMap segments={segments()} running={running()} accessibilityLabel={summary()} testID="task-segment-map" />
          </Card>
        </If>
        <Disclosure title={t("appTaskSegments")} summary={summary()} open={open()} onOpenChange={(next) => open.set(next)} testID="task-segments">
          <List viewport="parent" each={segments()} keyExtractor={(segment) => String(segment.index)} estimatedItemSize={52}>
            {(segment) => <SegmentRow segment={segment()} running={running()} sized={sized()} />}
          </List>
        </Disclosure>
      </View>
    </If>
  );
}

function SegmentRow(props: { segment: TaskSegmentDto; running: boolean; sized: boolean }): JSX.Element {
  const size = () => props.segment.endByte - props.segment.startByte + 1;
  /** 0-1；null = 不知道有多长。 */
  const share = () => (!props.sized ? null : size() > 0 ? Math.min(1, props.segment.downloadedBytes / size()) : 1);
  const working = () => props.running && props.segment.active === true;
  const state = () => {
    if (share() === 1) return t("mobileSegDone");
    if (working()) return t("mobileSegActive");
    return t(share() === null && props.segment.downloadedBytes > 0 ? "mobileSegStopped" : "mobileSegPending");
  };
  const name = () => t("appTaskSegment", { n: props.segment.index + 1 });
  return (
    <View class="gap-2 py-2">
      <View class="flex-row items-center gap-3">
        <View class="min-w-0 flex-1">
          <Text variant="meta" numeric>
            {`${name()} · ${state()}`}
          </Text>
        </View>
        <Text variant="meta" tone="muted" numeric>
          {`${fmt.bytes(props.segment.downloadedBytes)}${props.sized ? ` / ${fmt.bytes(size())}` : ""}`}
        </Text>
      </View>
      <If when={share() !== null || working()}>
        <ProgressLine value={share()} height={2} accessibilityLabel={name()} />
      </If>
    </View>
  );
}
