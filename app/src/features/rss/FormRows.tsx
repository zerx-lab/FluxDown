// 新建与编辑共用的表单行：保存位置、队列、更新间隔、过滤规则。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { t, translate } from "../../i18n";
import { byteUnit } from "../../shared/files";
import type { SourceForm } from "../../shared/rss";
import { compileEngineRegex, filterRuleOf, intervalChoices, intervalLabel, queueLabel } from "../../shared/rss";
import { type FeedProviderProps, FolderRow, feedProvider } from "../../shell";
import { daemonField, session } from "../../store";
import { Field, NumberField, type NumberUnit, Row, SelectSheet } from "../../ui";
import type { SourcePatch } from "./editor";

export interface FormRowsProps {
  form: SourceForm;
  onChange: (patch: SourcePatch) => void;
  error?: (key: keyof SourceForm) => string | null;
}

/** 由谁抓取；只有内置抓取时不出现。`saved` 时放在 `Section` 里，否则直接放进面板。 */
export function ProviderPart(
  props: Omit<FormRowsProps, "onChange"> & Pick<FeedProviderProps, "onChange" | "saved" | "readOnly">,
): JSX.Element {
  const Part = feedProvider();
  if (Part === undefined) return <></>;
  return (
    <Part
      providerId={props.form.providerId}
      providerConfig={props.form.providerConfig}
      error={(key) => props.error?.(key) ?? null}
      readOnly={props.readOnly}
      saved={props.saved}
      onChange={props.onChange}
    />
  );
}

/** 放在 `Section` 或 `Card` 里。 */
export function DestinationRows(props: FormRowsProps): JSX.Element {
  const choosing = signal<"queue" | "interval" | null>(null);
  const queues = () => daemonField("queues") ?? [];
  const queueName = () => queueLabel(translate, props.form.queueId, queues().find((queue) => queue.queueId === props.form.queueId)?.name ?? "");
  const close = () => choosing.set(null);

  return (
    <>
      <FolderRow
        title={t("rssSaveDirLabel")}
        value={props.form.saveDir}
        inherit={t("appRssQueueFolder")}
        error={props.error?.("saveDir")}
        readOnly={session.readonly()}
        onChange={(saveDir) => props.onChange({ saveDir })}
        testID="rss-folder"
      />
      <Row
        title={t("rssQueueLabel")}
        value={queueName()}
        error={props.error?.("queueId")}
        accessory="menu"
        readOnly={session.readonly()}
        onPress={() => choosing.set("queue")}
        testID="rss-queue"
      />
      <Row
        title={t("appRssInterval")}
        value={intervalLabel(translate, props.form.interval)}
        error={props.error?.("interval")}
        accessory="menu"
        readOnly={session.readonly()}
        onPress={() => choosing.set("interval")}
        testID="rss-interval"
      />
      <SelectSheet
        open={choosing() === "queue"}
        onClose={close}
        title={t("rssQueueLabel")}
        options={queues().map((queue) => ({ key: queue.queueId, label: queueLabel(translate, queue.queueId, queue.name) }))}
        selected={props.form.queueId}
        onSelect={(queueId) => props.onChange({ queueId })}
      />
      <SelectSheet
        open={choosing() === "interval"}
        onClose={close}
        title={t("appRssInterval")}
        description={t("rssIntervalHint")}
        options={intervalChoices(props.form.interval).map((minutes) => ({ key: String(minutes), label: intervalLabel(translate, minutes) }))}
        selected={String(props.form.interval)}
        onSelect={(minutes) => props.onChange({ interval: Number(minutes) })}
      />
    </>
  );
}

const MIB = 1024 * 1024;
const sizeUnits = (): NumberUnit[] => [
  { key: "m", label: byteUnit(2), factor: MIB, decimals: 1 },
  { key: "g", label: byteUnit(3), factor: 1024 * MIB, decimals: 2 },
];

/** 正则写错时主机一律放行，要在这里说清楚。 */
const patternError = (form: SourceForm, text: string): string | null =>
  form.useRegex && text.trim() !== "" && compileEngineRegex(text.trim()) === null ? t("appRssBadRegex") : null;

export function RuleFields(props: FormRowsProps): JSX.Element {
  const bounds = () => filterRuleOf(props.form);
  const sizeText = (bytes: number | null) => (bytes ? String(Math.round(bytes)) : "");
  return (
    <View class="gap-4 self-stretch">
      <Field
        label={t("rssIncludeLabel")}
        kind="code"
        hint={props.form.useRegex ? undefined : t("rssIncludeHint")}
        error={patternError(props.form, props.form.include) ?? props.error?.("include")}
        value={props.form.include}
        onChange={(include) => props.onChange({ include })}
        clearable
        readOnly={session.readonly()}
        testID="rss-include"
      />
      <Field
        label={t("rssExcludeLabel")}
        kind="code"
        hint={props.form.useRegex ? undefined : t("rssExcludeHint")}
        error={patternError(props.form, props.form.exclude) ?? props.error?.("exclude")}
        value={props.form.exclude}
        onChange={(exclude) => props.onChange({ exclude })}
        clearable
        readOnly={session.readonly()}
        testID="rss-exclude"
      />
      <NumberField
        label={t("appRssSizeMin")}
        placeholder={t("appRssNoLimit")}
        units={sizeUnits()}
        value={bounds().sizeMinBytes || null}
        onChange={(bytes) => props.onChange({ sizeMin: sizeText(bytes) })}
        error={props.error?.("sizeMin")}
        readOnly={session.readonly()}
        testID="rss-size-min"
      />
      <NumberField
        label={t("appRssSizeMax")}
        placeholder={t("appRssNoLimit")}
        hint={t("appRssUnknownSizePasses")}
        units={sizeUnits()}
        value={bounds().sizeMaxBytes || null}
        onChange={(bytes) => props.onChange({ sizeMax: sizeText(bytes) })}
        error={sizeRangeError(props.form) ?? props.error?.("sizeMax")}
        readOnly={session.readonly()}
        testID="rss-size-max"
      />
    </View>
  );
}

export function sizeRangeError(form: SourceForm): string | null {
  const { sizeMinBytes: min, sizeMaxBytes: max } = filterRuleOf(form);
  return min > 0 && max > 0 && max < min ? t("rssInvalidSizeRange") : null;
}

/** 放在 `Section` 或 `Card` 里。 */
export function RuleToggles(props: FormRowsProps): JSX.Element {
  return (
    <>
      <Row
        title={t("rssUseRegexLabel")}
        description={t("rssUseRegexDesc")}
        toggle={{ checked: props.form.useRegex, onChange: (useRegex) => props.onChange({ useRegex }) }}
        error={props.error?.("useRegex")}
        readOnly={session.readonly()}
        testID="rss-regex"
      />
      <Row
        title={t("rssSmartEpisodeLabel")}
        description={t("rssSmartEpisodeDesc")}
        toggle={{ checked: props.form.smartEpisode, onChange: (smartEpisode) => props.onChange({ smartEpisode }) }}
        error={props.error?.("smartEpisode")}
        readOnly={session.readonly()}
        testID="rss-smart"
      />
    </>
  );
}
