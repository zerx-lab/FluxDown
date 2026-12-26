// 下载任务：按任务先后排列——新建、下载中、完成后、下载记录。次序与电脑端相同。
import type { JSX } from "nsh";
import { untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import { HASH_ALGORITHM_LABELS } from "../../../shared/files";
import { confirm, usePageHost } from "../../../shell";
import { hosts, session } from "../../../store";
import { Section } from "../../../ui";
import { onThisPhone } from "../../downloads/actions/files";
import { DefaultQueueRow } from "../../queues/DefaultQueueRow";
import { lines, useSyncNote } from "../app/rows";
import { ChoiceSetting, enumOptions, HostSettingsPage, NumberSetting, ToggleSetting } from "../services/rows";
import { hostHas } from "./hostKeys";
import { PresetNumber } from "./numbers";

/** 其他应用发来的下载怎样处理。 */
export const SILENT = "download.silent_download";
export const AUTO_CATEGORY = "download.silent_auto_category";
export const SKIP_CHOICES = "download.silent_skip_selection";

/** 直接开始对别的主机多一层后果：浏览器的登录状态不经确认就离开这部手机。 */
export const silentSignInNote = (): string | undefined =>
  onThisPhone() ? undefined : t("appCaptureSilentSignIn", { host: hosts.name(session.hostId()) });

export function TasksPage(): JSX.Element {
  return (
    <HostSettingsPage title={t("setPageTasks")}>
      <NewSection />
      <RunningSection />
      <FinishedSection />
      <RecordsSection />
    </HostSettingsPage>
  );
}

function NewSection(): JSX.Element {
  const { settings } = usePageHost();
  const synced = useSyncNote(SILENT, AUTO_CATEGORY, SKIP_CHOICES);
  const silent = () => settings.flag(SILENT);
  const needsSilent = () => t("setNeedsOn", { name: t("setSilentDownload") });
  return (
    <Section title={t("setSecNewDownload")}>
      <ToggleSetting
        name={SILENT}
        title={t("setSilentDownload")}
        description={lines(t("setSilentDownloadDesc"), silentSignInNote(), synced())}
      />
      <ToggleSetting
        name={AUTO_CATEGORY}
        title={t("setSilentAutoCategory")}
        description={silent() ? t("setSilentAutoCategoryDesc") : needsSilent()}
        disabled={!silent()}
      />
      <ToggleSetting
        name={SKIP_CHOICES}
        title={t("setSilentSkipSelection")}
        description={silent() ? t("setSilentSkipSelectionDesc") : needsSilent()}
        disabled={!silent()}
      />
      <ToggleSetting name="dedup_same_url" title={t("mobileDedupSameUrl")} description={t("mobileDedupSameUrlDesc")} />
      <DefaultQueueRow />
    </Section>
  );
}

function RunningSection(): JSX.Element {
  const { settings } = usePageHost();
  return (
    <Section title={t("setSecRunning")}>
      <NumberSetting name="max_concurrent_tasks" title={t("setMaxConcurrent")} />
      <PresetNumber
        name="max_auto_retries"
        title={t("setAutoRetryCount")}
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
          title={t("setAutoRetryDelay")}
          description={t("setAutoRetryDelayDesc")}
          units={[{ key: "s", label: t("appHostSetSeconds"), factor: 1 }]}
          zero={t("appHostSetNoWait")}
        />
      </If>
    </Section>
  );
}

function FinishedSection(): JSX.Element {
  const { settings, hostId } = usePageHost();
  const containers = () =>
    enumOptions("media_output_container", "mediaOutputContainer").map((option) =>
      option.key === "mkv" && hostId === LOCAL_HOST_ID ? { ...option, detail: t("appHostSetMkvLocal") } : option,
    );
  return (
    <Section title={t("setSecAfterDownload")}>
      <If when={hostHas("media_output_container")}>
        <ChoiceSetting
          name="media_output_container"
          title={t("setMediaOutputContainer")}
          description={t("appHostSetMediaDesc")}
          options={containers()}
        />
      </If>
      <ToggleSetting name="use_server_time" title={t("setUseServerTime")} description={t("setUseServerTimeDesc")} />
      <If when={hostHas("hash_after_download")}>
        <ToggleSetting name="hash_after_download" title={t("setHashAfterDownload")} description={t("setHashAfterDownloadDesc")} />
      </If>
      <If when={hostHas("hash_after_download") && settings.flag("hash_after_download")}>
        <ChoiceSetting
          name="hash_algorithm"
          title={t("setHashAlgorithm")}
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
    <Section title={t("setSecRecords")}>
      <PresetNumber
        name="completed_record_retention_days"
        title={t("setCompletedRecordRetention")}
        description={t("setCompletedRecordRetentionDesc")}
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
        title={t("setFileMissingAction")}
        options={enumOptions("file_missing_action", "fileMissing")}
      />
      <ToggleSetting name="idle_file_scan" title={t("setIdleFileScan")} description={t("setIdleFileScanDesc")} />
    </Section>
  );
}
