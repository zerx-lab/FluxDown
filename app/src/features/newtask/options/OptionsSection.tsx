// 「更多选项」：不常改的请求设置，默认收起，改过几项写在标题旁。
// 只属于单个文件的几项，在有多个链接时不出现。
import type { JSX, Signal } from "nsh";
import { effect, signal } from "nsh";
import { fmt, type MessageKey, t } from "../../../i18n";
import {
  detectUaPreset,
  HIGH_SEGMENTS_WARN_ABOVE,
  isHttpUrl,
  manualProxyUrl,
  MAX_TASK_SEGMENTS,
  PROXY_CHOICES,
  type ProxyChoice,
  THREAD_PRESETS,
  threadsRisk,
  UA_PRESET_CUSTOM,
  UA_PRESET_DEFAULT,
  UA_PRESET_KEYS,
  uaPresetValue,
} from "../../../shared/links";
import { linkScheme } from "../../../shell";
import { Banner, Disclosure, Field, NumberField, Row, Section, type SelectOption, SelectSheet, Text } from "../../../ui";
import { speedUnits } from "../../task/fields";
import { ScheduleSheet } from "../../task/Schedule";
import { defaultSegments } from "../defaults";
import type { NewTaskForm } from "../form";
import { isStream } from "../results/text";
import { ContainerRow } from "./ContainerRow";
import { changedOptions, lockOptions, optionErrors } from "./model";
import { RequestFields } from "./RequestFields";

export function OptionsSection(props: { form: NewTaskForm; open: Signal<boolean> }): JSX.Element {
  const options = () => props.form.options();
  const links = () => props.form.links();
  const single = () => links().length <= 1;
  const changed = () => changedOptions(options(), single()).length;
  const errors = () => optionErrors(options(), single(), props.form.defaults()?.config ?? {});
  /** 磁力等登记的协议自己管理连接，没有线程数与请求头。 */
  const direct = () => links().length === 0 || links().some((link) => linkScheme(link.url) === undefined);
  const overHttp = () => links().length === 0 || links().some((link) => isHttpUrl(link.url));
  const streams = () => links().some((link) => isStream(link, props.form.probe()));

  const customThreads = signal(false);
  const customAgent = signal(false);
  return (
    <Disclosure
      title={t("appNewMore")}
      summary={changed() > 0 ? t("appNewMoreChanged", { n: changed() }) : undefined}
      open={props.open()}
      onOpenChange={props.open.set}
      testID="new-options"
    >
      <Section>
        <If when={direct() && !props.form.recordFlv()}>
          <ThreadsRow form={props.form} custom={customThreads} />
        </If>
        <If when={single() && !props.form.recordFlv()}>
          <StartRow form={props.form} />
        </If>
        <ProxyRow form={props.form} error={errors().proxy} />
        <If when={overHttp()}>
          <AgentRow form={props.form} custom={customAgent} />
        </If>
        <If when={streams() && !props.form.recordFlv()}>
          <ContainerRow form={props.form} />
        </If>
        <If when={overHttp()}>
          <Row
            title={t("taskIgnoreTlsErrors")}
            description={t("taskIgnoreTlsErrorsDesc")}
            readOnly={props.form.busy()}
            toggle={{ checked: options().insecure, onChange: (insecure) => props.form.setOptions({ insecure }) }}
            testID="new-insecure"
          />
        </If>
      </Section>
      <If when={direct() && !props.form.recordFlv()}>
        <ThreadsDetail form={props.form} custom={customThreads()} />
      </If>
      <If when={options().proxy === "custom"}>
        <Field
          label={t("taskProxy")}
          kind="code"
          value={options().proxyUrl}
          onChange={(proxyUrl) => props.form.setOptions({ proxyUrl })}
          placeholder={t("taskProxyPlaceholder")}
          disabled={props.form.busy()}
          error={options().proxyUrl === "" ? null : errors().proxy}
          testID="new-proxy-url"
        />
      </If>
      <If when={overHttp() && (customAgent() || agentKey(options().userAgent) === UA_PRESET_CUSTOM)}>
        <Field
          label={t("taskEditUserAgent")}
          kind="code"
          value={options().userAgent}
          onChange={(userAgent) => props.form.setOptions({ userAgent })}
          placeholder={t("userAgentTaskPlaceholder")}
          disabled={props.form.busy()}
          testID="new-user-agent-text"
        />
      </If>
      <If when={single() && !props.form.recordFlv()}>
        <NumberField
          label={t("speedLimitTitle")}
          value={options().limitBps === 0 ? null : options().limitBps}
          onChange={(value) => props.form.setOptions({ limitBps: value ?? 0 })}
          units={speedUnits()}
          min={0}
          placeholder={t("appTaskNoLimit")}
          disabled={props.form.busy()}
          testID="new-limit"
        />
      </If>
      <If when={overHttp()}>
        <RequestFields form={props.form} single={single()} errors={errors()} />
      </If>
      <If when={!single()}>
        <Text variant="meta" tone="muted">
          {t("appNewBatchOptions")}
        </Text>
      </If>
    </Disclosure>
  );
}

// -- 线程 --

const CUSTOM = "custom";

const hostSegments = (form: NewTaskForm): number => {
  const defaults = form.defaults();
  return defaults === null ? 0 : defaultSegments(defaults, form.place().queueId);
};
const threadsText = (segments: number): string => (segments === 0 ? t("auto") : String(segments));

function ThreadsRow(props: { form: NewTaskForm; custom: Signal<boolean> }): JSX.Element {
  const choosing = signal(false);
  const shown = () => props.form.options().segments ?? hostSegments(props.form);
  /** 主机的默认值不在预设里时也列出来，选回它就是没有改过。 */
  const values = () => [...new Set([0, ...THREAD_PRESETS, hostSegments(props.form)])].sort((a, b) => a - b);
  const choices = (): SelectOption[] => [
    ...values().map((value) => ({
      key: String(value),
      label: threadsText(value),
      detail: value === hostSegments(props.form) ? t("appNewThreadsDefault") : undefined,
    })),
    { key: CUSTOM, label: t("customThreads") },
  ];
  const selected = () => (props.custom() || !values().includes(shown()) ? CUSTOM : String(shown()));
  const choose = (key: string) => {
    props.custom.set(key === CUSTOM);
    if (key === CUSTOM) return;
    const value = Number(key);
    props.form.setOptions({ segments: value === hostSegments(props.form) ? null : value });
  };
  return (
    <>
      <Row
        title={t("threads")}
        value={threadsText(shown())}
        readOnly={props.form.busy()}
        accessory="menu"
        onPress={() => choosing.set(true)}
        testID="new-threads"
      />
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("threads")}
        options={lockOptions(props.form.busy(), choices())}
        selected={selected()}
        onSelect={choose}
        testID="new-threads-sheet"
      />
    </>
  );
}

function ThreadsDetail(props: { form: NewTaskForm; custom: boolean }): JSX.Element {
  const segments = () => props.form.options().segments;
  const shown = () => segments() ?? hostSegments(props.form);
  const risk = () => threadsRisk(shown());
  return (
    <>
      <If when={props.custom}>
        <NumberField
          label={t("threads")}
          value={segments() === 0 ? null : segments()}
          onChange={(value) => props.form.setOptions({ segments: value === null ? null : Math.min(value, MAX_TASK_SEGMENTS) })}
          min={1}
          max={MAX_TASK_SEGMENTS}
          placeholder={threadsText(hostSegments(props.form))}
          disabled={props.form.busy()}
          autoFocus
          testID="new-threads-number"
        />
      </If>
      <If when={risk() !== "none"}>
        <Banner
          tone="warning"
          title={t(risk() === "danger" ? "threadsRiskSevereTitle" : "threadsRiskTitle")}
          message={riskText(shown())}
        />
      </If>
    </>
  );
}

const riskText = (count: number): string =>
  threadsRisk(count) === "danger"
    ? t("threadsRiskSevereDesc", { count })
    : t("threadsRiskDesc", { count, limit: HIGH_SEGMENTS_WARN_ABOVE });

// -- 计划开始 --

function StartRow(props: { form: NewTaskForm }): JSX.Element {
  const choosing = signal(false);
  const startAt = () => props.form.options().startAt;
  // 时间面板与任务详情共用，没有停用的样子，提交时收起。
  effect(() => {
    if (props.form.busy()) choosing.set(false);
  });
  const hostId = () => {
    const destination = props.form.destination();
    return destination.kind === "host" ? destination.hostId : "";
  };
  return (
    <>
      <Row
        title={t("taskEditScheduledAt")}
        value={startAt() > 0 ? fmt.dateTime(startAt()) : t("queueScheduleTimeUnset")}
        readOnly={props.form.busy()}
        accessory="menu"
        onPress={() => choosing.set(true)}
        testID="new-start"
      />
      <ScheduleSheet
        open={choosing()}
        hostId={hostId()}
        value={startAt()}
        onSelect={(at) => props.form.setOptions({ startAt: at })}
        onClose={() => choosing.set(false)}
      />
    </>
  );
}

// -- 代理与用户代理 --

const PROXY_LABELS: Record<ProxyChoice, MessageKey> = {
  follow: "taskProxyChoiceFollow",
  direct: "taskProxyChoiceDirect",
  system: "taskProxyChoiceSystem",
  globalManual: "taskProxyChoiceGlobalManual",
  custom: "taskProxyChoiceCustom",
};

function ProxyRow(props: { form: NewTaskForm; error: string | null }): JSX.Element {
  const choosing = signal(false);
  const current = () => props.form.options().proxy;
  const manual = () => manualProxyUrl(props.form.defaults()?.config ?? {});
  /** 主机没有配置手动代理时不列；从别的主机带过来的选择仍要看得见。 */
  const choices = () => PROXY_CHOICES.filter((choice) => choice !== "globalManual" || manual() !== "" || current() === choice);
  return (
    <>
      <Row
        title={t("taskProxy")}
        value={t(PROXY_LABELS[current()])}
        error={current() === "globalManual" ? props.error : null}
        readOnly={props.form.busy()}
        accessory="menu"
        onPress={() => choosing.set(true)}
        testID="new-proxy"
      />
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("taskProxy")}
        description={t("taskProxyDesc")}
        options={lockOptions(
          props.form.busy(),
          choices().map((key) => ({ key, label: t(PROXY_LABELS[key]) })),
        )}
        selected={current()}
        onSelect={(proxy) => props.form.setOptions({ proxy })}
        testID="new-proxy-sheet"
      />
    </>
  );
}

const AGENT_LABELS: Readonly<Record<string, MessageKey>> = {
  chrome: "userAgentPresetChrome",
  firefox: "userAgentPresetFirefox",
  edge: "userAgentPresetEdge",
  safari: "userAgentPresetSafari",
  [UA_PRESET_CUSTOM]: "userAgentPresetCustom",
};

const agentKey = (userAgent: string): string => detectUaPreset(userAgent.trim());
const agentLabel = (key: string): string => {
  const label = AGENT_LABELS[key];
  return label === undefined ? t("appNewAgentDefault") : t(label);
};

function AgentRow(props: { form: NewTaskForm; custom: Signal<boolean> }): JSX.Element {
  const choosing = signal(false);
  const selected = () => (props.custom() ? UA_PRESET_CUSTOM : agentKey(props.form.options().userAgent));
  const choose = (key: string) => {
    props.custom.set(key === UA_PRESET_CUSTOM);
    // 从预设改为自定义时留着原来的文字，方便在它上面改。
    if (key !== UA_PRESET_CUSTOM) props.form.setOptions({ userAgent: uaPresetValue(key) });
  };
  return (
    <>
      <Row
        title={t("taskEditUserAgent")}
        value={agentLabel(selected())}
        readOnly={props.form.busy()}
        accessory="menu"
        onPress={() => choosing.set(true)}
        testID="new-agent"
      />
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("taskEditUserAgent")}
        options={lockOptions(
          props.form.busy(),
          UA_PRESET_KEYS.map((key) => ({
            key,
            label: agentLabel(key),
            detail: key === UA_PRESET_DEFAULT ? t("userAgentTaskPlaceholder") : undefined,
          })),
        )}
        selected={selected()}
        onSelect={choose}
        testID="new-agent-sheet"
      />
    </>
  );
}
