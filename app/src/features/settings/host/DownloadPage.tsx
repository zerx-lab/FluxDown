// 当前主机怎样下载：同时几个、每个几条连接、多快、失败后怎么办、文件怎样落盘。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import { byteUnit, HASH_ALGORITHM_LABELS } from "../../../shared/files";
import { HIGH_SEGMENTS_WARN_ABOVE, SEVERE_SEGMENTS_WARN_ABOVE, THREAD_PRESETS, threadsRisk } from "../../../shared/links";
import { confirm, reasonOf, router, usePageHost } from "../../../shell";
import { Button, type NumberUnit, Row, Section } from "../../../ui";
import { SettingItem } from "../app/focus";
import { ChoiceSetting, enumOptions, HostSettingsPage, NumberSetting, ToggleSetting } from "../services/rows";
import { hostHas } from "./hostKeys";
import { PresetNumber } from "./numbers";
import { useSaver } from "./saver";

const speedUnits = (): NumberUnit[] => [
  { key: "mb", label: `${byteUnit(2)}/s`, factor: 1024 ** 2 },
  { key: "kb", label: `${byteUnit(1)}/s`, factor: 1024 },
];

export function DownloadPage(): JSX.Element {
  return (
    <HostSettingsPage title={t("settingsCatDownload")}>
      <PaceSection />
      <ConnectionSection />
      <RetrySection />
      <FilesSection />
      <RecordsSection />
    </HostSettingsPage>
  );
}

function PaceSection(): JSX.Element {
  return (
    <Section title={t("appHostSetPace")}>
      <NumberSetting name="max_concurrent_tasks" title={t("maxConcurrent")} description={t("maxConcurrentDescGeneric")} />
      <NumberSetting
        name="speed_limit_bytes"
        title={t("speedLimit")}
        description={t("appHostSetSpeedDesc")}
        units={speedUnits()}
        zero={t("appQueueNoLimit")}
      />
      <Row
        title={t("appHostSetSchedule")}
        description={t("appHostSetScheduleDesc")}
        onPress={() => router.push({ name: "queues" })}
        testID="open-queues"
      />
    </Section>
  );
}

/** 连接数太多时会被服务器限速或封禁，写明数字与后果。 */
function riskText(segments: number): string | undefined {
  switch (threadsRisk(segments)) {
    case "danger":
      return t("threadsRiskSevereDesc", { count: segments, limit: SEVERE_SEGMENTS_WARN_ABOVE });
    case "warning":
      return t("threadsRiskDesc", { count: segments, limit: HIGH_SEGMENTS_WARN_ABOVE });
    default:
      return undefined;
  }
}

function ConnectionSection(): JSX.Element {
  const { settings } = usePageHost();
  const segments = () => settings.number("default_segments");
  return (
    <Section title={t("appHostSetConnections")} footer={riskText(segments())}>
      <PresetNumber
        name="default_segments"
        title={t("defaultThreads")}
        description={t("appHostSetThreadsDesc")}
        presets={[
          { value: 0, label: t("auto"), detail: t("appHostSetThreadsAuto") },
          ...THREAD_PRESETS.map((value) => ({
            value,
            label: String(value),
            detail: value === 1 ? t("appHostSetThreadsSingle") : undefined,
          })),
        ]}
        customTitle={t("appHostSetThreadsCustom")}
      />
      <If when={segments() === 0}>
        <NumberSetting
          name="auto_max_connections"
          title={t("autoMaxConnections")}
          description={t("autoMaxConnectionsDesc")}
          zero={t("appQueueNoLimit")}
        />
      </If>
      <LearnedLimits />
    </Section>
  );
}

/** 服务器拒绝多连接后引擎记住的上限；对方放开限制后可以清除重学。 */
function LearnedLimits(): JSX.Element {
  const host = usePageHost();
  const { rpc } = host;
  const saver = useSaver();
  const count = signal<number | null>(null);
  const busy = signal(false);
  const error = signal<string | null>(null);
  const load = async (request: () => Promise<{ domainCount: number }>) => {
    busy.set(true);
    error.set(null);
    try {
      count.set((await request()).domainCount);
    } catch (reason) {
      error.set(reasonOf(reason, host.name()));
      saver.tellIfGone(untracked(() => t("connPolicyCache")), reasonOf(reason, host.name()));
    } finally {
      busy.set(false);
    }
  };
  // 打开时还没连上的，连上后再读。
  effect(() => {
    if (!host.data.readonly() && untracked(count) === null) untracked(() => void load(() => rpc.daemon.config.connPolicy()));
  });
  return (
    <SettingItem id="domain_conn_caps">
      <Row
        title={t("connPolicyCache")}
        description={
          count() === 0
            ? t("connPolicyCacheEmpty")
            : count() === null
              ? t("connPolicyCacheDesc")
              : `${t("appHostSetSites", { n: count() ?? 0 })}\n${t("connPolicyCacheDesc")}`
        }
        error={error()}
        trailing={
          <If when={(count() ?? 0) > 0}>
            <Button
              label={t("connPolicyCacheClear")}
              variant="secondary"
              size="sm"
              busy={busy()}
              disabled={host.data.readonly()}
              onPress={() => void load(() => rpc.daemon.config.clearConnPolicy())}
              testID="clear-conn-policy"
            />
          </If>
        }
      />
    </SettingItem>
  );
}

function RetrySection(): JSX.Element {
  const { settings } = usePageHost();
  return (
    <Section title={t("settingsGroupRetry")}>
      <PresetNumber
        name="max_auto_retries"
        title={t("autoRetryCount")}
        description={t("autoRetryCountDesc")}
        presets={[
          { value: 0, label: t("autoRetryOff") },
          ...[1, 3, 5, 10].map((value) => ({ value, label: String(value) })),
          { value: -1, label: t("autoRetryUnlimited") },
        ]}
        customTitle={t("appHostSetRetryCustom")}
      />
      <If when={settings.number("max_auto_retries") !== 0}>
        <NumberSetting
          name="auto_retry_delay_secs"
          title={t("autoRetryDelay")}
          description={t("autoRetryDelayDesc")}
          units={[{ key: "s", label: t("appHostSetSeconds"), factor: 1 }]}
          zero={t("appHostSetNoWait")}
        />
      </If>
      <ToggleSetting name="auto_resume_on_start" title={t("autoResumeOnStart")} description={t("autoResumeOnStartDesc")} />
    </Section>
  );
}

function FilesSection(): JSX.Element {
  const { settings, hostId } = usePageHost();
  const containers = () =>
    enumOptions("media_output_container", "mediaOutputContainer").map((option) =>
      option.key === "mkv" && hostId === LOCAL_HOST_ID ? { ...option, detail: t("appHostSetMkvLocal") } : option,
    );
  return (
    <Section title={t("settingsGroupFileHandling")} footer={t("appHostSetTempFiles")}>
      <ChoiceSetting
        name="file_exists_behavior"
        title={t("fileExistsBehavior")}
        description={t("appHostSetExistsDesc")}
        options={enumOptions("file_exists_behavior", "fileExists")}
      />
      <ToggleSetting name="dedup_same_url" title={t("mobileDedupSameUrl")} description={t("mobileDedupSameUrlDesc")} />
      <If when={hostHas("media_output_container")}>
        <ChoiceSetting
          name="media_output_container"
          title={t("mediaOutputContainer")}
          description={t("appHostSetMediaDesc")}
          options={containers()}
        />
      </If>
      <ToggleSetting name="use_server_time" title={t("useServerTime")} description={t("appHostSetServerTimeDesc")} />
      <If when={hostHas("hash_after_download")}>
        <ToggleSetting name="hash_after_download" title={t("hashAfterDownload")} description={t("appHostSetHashDesc")} />
      </If>
      <If when={hostHas("hash_after_download") && settings.flag("hash_after_download")}>
        <ChoiceSetting
          name="hash_algorithm"
          title={t("hashAlgorithm")}
          options={enumOptions("hash_algorithm", "").map((option) => ({
            key: option.key,
            label: (HASH_ALGORITHM_LABELS as Readonly<Record<string, string>>)[option.key] ?? option.key,
          }))}
        />
      </If>
    </Section>
  );
}

/** 协议里 0 是一直保留，-1 是完成后立即移除。 */
const keptDays = (days: number): number => (days === 0 ? Number.POSITIVE_INFINITY : Math.max(days, 0));

function RecordsSection(): JSX.Element {
  const host = usePageHost();
  /** 保留期变短时，主机会马上移除超期的记录，先确认。 */
  const approve = async (days: number): Promise<boolean> => {
    if (keptDays(days) >= keptDays(untracked(() => host.settings.number("completed_record_retention_days")))) return true;
    const immediate = days === -1;
    const choice = await confirm({
      title: immediate
        ? t("appHostSetClearRecordsTitle", { host: host.name() })
        : t("appHostSetShortenTitle", { host: host.name(), days }),
      message: immediate ? t("appHostSetClearRecordsMessage") : t("appHostSetShortenMessage", { days }),
      actions: [{ id: "apply", label: t(immediate ? "appHostSetClearRecords" : "appHostSetShorten"), destructive: true }],
    });
    return choice === "apply";
  };
  return (
    <Section title={t("settingsGroupTaskRecords")}>
      <PresetNumber
        name="completed_record_retention_days"
        title={t("completedRecordRetention")}
        description={t("appHostSetRetentionDesc")}
        presets={[
          { value: 0, label: t("retentionNever") },
          { value: 1, label: t("retentionDay1") },
          { value: 7, label: t("retentionDay7") },
          { value: 30, label: t("retentionDay30") },
          { value: -1, label: t("retentionImmediate") },
        ]}
        customTitle={t("appHostSetRetentionCustom")}
        approve={approve}
      />
      <ChoiceSetting
        name="file_missing_action"
        title={t("fileMissingAction")}
        description={t("fileMissingActionDesc")}
        options={enumOptions("file_missing_action", "fileMissing")}
      />
      <ToggleSetting name="idle_file_scan" title={t("idleFileScan")} description={t("idleFileScanDesc")} />
    </Section>
  );
}
