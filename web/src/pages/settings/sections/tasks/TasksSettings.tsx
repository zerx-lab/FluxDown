// 下载任务（crates/settings/src/sections/tasks.rs）：新建任务、下载中、下载完成后、下载记录。
// 打开文件的命令是桌面专属。

import { useT } from '../../../../i18n'
import type { TFunction } from '../../../../i18n'
import { HASH_ALGORITHM_LABELS } from '../../../../lib/fileHash'
import { LATER_QUEUE_ID, MAIN_QUEUE_ID, useDaemon } from '../../../../lib/rpc'
import type { QueueDto } from '../../../../lib/rpc'
import { daemonSyncKey } from '../../../../lib/settingsCatalog'
import {
  DaemonEnumRow,
  DaemonNumberRow,
  DaemonSwitchRow,
  DropdownField,
  PrefSwitchRow,
  SettingsKids,
  SettingsPage,
  SettingsRow,
  SettingsSection,
  setDaemon,
  settingText,
  useDaemonBool,
  useDaemonValue,
  usePrefBoolean,
} from '../../kit'
import { RetentionRow } from './RetentionRow'

const NO_QUEUES: readonly QueueDto[] = []
const selectQueues = (daemon: { queues: readonly QueueDto[] }) => daemon.queues
/** Radix Select 不允许空值项：用哨兵表示「默认队列」（`default_queue_id` = ''）。 */
const DEFAULT_QUEUE = '__default__'

function queueLabel(t: TFunction, queue: QueueDto): string {
  if (queue.queueId === MAIN_QUEUE_ID) return t('mainQueue')
  if (queue.queueId === LATER_QUEUE_ID) return t('laterQueue')
  return queue.name !== '' ? queue.name : queue.queueId
}

function DefaultQueueRow() {
  const t = useT()
  const queues = useDaemon(selectQueues, NO_QUEUES)
  const current = useDaemonValue('default_queue_id')
  const text = settingText(t, 'DefaultQueueSetting')
  const options = [
    { value: DEFAULT_QUEUE, label: t('defaultQueue') },
    ...queues.map((queue) => ({ value: queue.queueId, label: queueLabel(t, queue) })),
  ]
  return (
    <SettingsRow {...text} syncKey={daemonSyncKey('default_queue_id')}>
      <DropdownField
        value={current === '' ? DEFAULT_QUEUE : current}
        options={options}
        aria-label={text.title}
        onValueChange={(next) => setDaemon('default_queue_id', next === DEFAULT_QUEUE ? '' : next)}
      />
    </SettingsRow>
  )
}

function NewDownloadSection() {
  const t = useT()
  const silent = usePrefBoolean('download.silent_download', false)
  return (
    <SettingsSection title={t('setSecNewDownload')}>
      <SettingsKids open={silent} row={<PrefSwitchRow prefKey="download.silent_download" fallback={false} name="SilentDownload" />}>
        <PrefSwitchRow prefKey="download.silent_auto_category" fallback name="SilentAutoCategory" />
        <PrefSwitchRow prefKey="download.silent_skip_selection" fallback={false} name="SilentSkipSelection" />
      </SettingsKids>
      <DefaultQueueRow />
    </SettingsSection>
  )
}

export function TasksSettings() {
  const t = useT()
  const hashing = useDaemonBool('hash_after_download')
  return (
    <SettingsPage title={t('setPageTasks')}>
      <NewDownloadSection />
      <SettingsSection title={t('setSecRunning')}>
        <DaemonNumberRow configKey="max_concurrent_tasks" name="MaxConcurrent" />
        <DaemonNumberRow configKey="max_auto_retries" name="AutoRetryCount" unit={t('setUnitTimes')} />
        <DaemonNumberRow configKey="auto_retry_delay_secs" name="AutoRetryDelay" unit={t('setUnitSeconds')} />
      </SettingsSection>
      <SettingsSection title={t('setSecAfterDownload')}>
        <DaemonEnumRow configKey="media_output_container" name="MediaOutputContainer" labelPrefix="mediaOutputContainer" />
        <DaemonSwitchRow configKey="use_server_time" name="UseServerTime" />
        <SettingsKids open={hashing} row={<DaemonSwitchRow configKey="hash_after_download" name="HashAfterDownload" />}>
          <DaemonEnumRow configKey="hash_algorithm" name="HashAlgorithm" labels={HASH_ALGORITHM_LABELS} />
        </SettingsKids>
      </SettingsSection>
      <SettingsSection title={t('setSecRecords')}>
        <RetentionRow />
        <DaemonEnumRow configKey="file_missing_action" name="FileMissingAction" labelPrefix="fileMissing" />
        <DaemonSwitchRow configKey="idle_file_scan" name="IdleFileScan" />
      </SettingsSection>
    </SettingsPage>
  )
}
