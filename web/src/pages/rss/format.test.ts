import { describe, expect, test } from 'bun:test'
import type { RssItemDto, RssSourceDto } from '../../lib/rpc'
import { TASK_STATE_UNKNOWN, encodeTaskState, itemStatusKey, sourceError, sourceHealthLine, sourceStatusLine } from './format'
import { reasonKey } from './filter'
import type { TFunction } from '../../i18n'

const downloaded = { status: 1, taskId: 't1' } as unknown as RssItemDto

test('remote source error displays never reveal arbitrary host diagnostics or credentials', () => {
  const t = (key: string) => key
  for (const providerId of ['fluxdown.dav', 'fluxdown.sftp', 'fluxdown.ftps', 'fluxdown.ftp']) {
    expect(sourceError(t, { providerId, lastError: 'sftpHostKeyChanged' })).toBe('remoteErrorHostKeyChanged')
    expect(sourceError(t, { providerId, lastError: 'remoteCancelled' })).toBe('remoteErrorCancelled')
    expect(sourceError(t, { providerId, lastError: 'remoteRestartRequired' })).toBe('remoteErrorRestartRequired')
    expect(sourceError(t, { providerId, lastError: 'password=private@host' })).toBe('remoteErrorUnknown')
  }
  expect(sourceError(t, { providerId: 'rss', lastError: '404' })).toBe('rssEmptyError')
})

test('only controlled evidence can select a feed recovery step; remote and plugin failures stay separate', () => {
  const t: TFunction = (key, args) => args?.value === undefined ? key : `${key}:${args.value}`
  const summarize = (healthCode: string, providerId = 'rss') => sourceError(t, { providerId, lastError: 'Fetch failed', healthCode }, true)
  expect(summarize('rss-health:http:407')).toBe('downloadDiag_http407:407 guideStep_previewHttp407')
  expect(summarize('rss-health:http:403')).toBe('downloadDiag_http403:403 guideStep_previewHttp403')
  expect(summarize('rss-health:http:503')).toBe('downloadDiag_httpStatus:503 guideStep_previewHttpServer')
  expect(summarize('rss-health:http:410')).toBe('downloadDiag_httpStatus:410 guideStep_previewHttpStatus')
  expect(summarize('rss-health:network:connect-timeout')).toBe('downloadDiag_netConnectTimeout guideStep_previewNetwork')
  expect(summarize('rss-health:network:dns')).toBe('downloadDiag_netDns guideStep_previewNetwork')
  expect(summarize('rss-health:unsafe')).toBe('downloadDiag_feedUnsafe guideStep_feedUnsafe')
  expect(summarize('rss-health:limit')).toBe('rssHealthLimit guideStep_feedLimit')
  expect(summarize('rss-health:invalid')).toBe('downloadDiag_feedInvalid guideStep_feedInvalid')
  for (const raw of ['rss-health:http:200', 'rss-health:http:401\nsecret', 'rss-health:network:__proto__',
    'rss-health:http:0401', 'HTTP 404 https://user:private@example.test', 'rss-health:unknown', 'rss-health:network:dns] [net:tls']) {
    expect(summarize(raw)).toBe('rssEmptyError guideStep_feedUnknown')
  }
  expect(summarize('rss-health:http:503', 'plugin.private')).toBe('rssEmptyError')
  expect(summarize('remoteAuth', 'plugin.private')).toBe('rssEmptyError')
  expect(summarize('rss-health:network:dns', 'fluxdown.sftp')).toBe('remoteErrorUnknown')
  expect(summarize('rss-health:http:503', 'fluxdown.folder')).toBe('rssDirectoryFailed')
  expect(sourceError(t, { providerId: 'fluxdown.folder', lastError: 'folderRemounted' })).toBe('remoteErrorFolderRemounted')
  expect(sourceError(t, { providerId: 'fluxdown.folder', lastError: 'folderVolumeUnsupported' })).toBe('remoteErrorFolderVolume')
  expect(sourceError(t, { providerId: 'fluxdown.ftp', lastError: 'remoteAuth' }, true)).toBe('remoteErrorAuth')
})

test('failed attempts never replace the successful timestamp and successful recovery clears the failure line', () => {
  const t: TFunction = (key, args) => `${key}:${args?.when ?? args?.n ?? ''}`
  expect(sourceHealthLine(t, { lastFetchAt: 120, lastSuccessAt: 60, failCount: 2 }))
    .toBe('rssLastAttempt:1970-01-01 00:02 UTC · rssLastSuccess:1970-01-01 00:01 UTC · rssFailedTimes:2')
  for (const unknown of [0, -1, Number.MAX_SAFE_INTEGER]) {
    expect(sourceHealthLine(t, { lastFetchAt: unknown, lastSuccessAt: unknown, failCount: 1 }))
      .toBe('rssNeverAttempted: · rssNeverSucceeded: · rssFailedTimes:1')
  }
  const source = { providerId: 'rss', lastFetchAt: 120, lastSuccessAt: 60, failCount: 2, lastError: 'private server prose' } as RssSourceDto
  const failure = sourceStatusLine(t, source, false, 121)
  expect(failure.includes('rssFailedTimes:2')).toBe(true)
  expect(failure.includes('private')).toBe(false)
  const recovered = sourceStatusLine(t, { ...source, lastError: '', failCount: 0, lastSuccessAt: 120 }, false, 121)
  expect(recovered.includes('rssLastFetch:rssJustNow')).toBe(true)
  expect(recovered.includes('rssFailedTimes')).toBe(false)
})

test('disabling a failed subscription replaces scheduled activity but preserves its failure history', () => {
  const source = { enabled: false, providerId: 'fluxdown.sftp', lastError: 'remoteAuth', failCount: 2, autoDownload: true } as RssSourceDto
  const line = sourceStatusLine((key) => key, source, false, 120, 'updatedAt')
  expect(line.startsWith('rssSourceDisabled · ')).toBe(true)
  expect(line.includes('remoteErrorAuth')).toBe(true)
  expect(line.includes('rssEveryMinutes')).toBe(false)
  expect(line.includes('rssAutoDownloadOn')).toBe(false)
  const enabled = sourceStatusLine((key) => key, { ...source, enabled: true }, false, 120)
  expect(enabled.includes('rssEveryMinutes')).toBe(true)
})

test('legacy directory enqueue failures are not torrent download or task failures', () => {
  expect(reasonKey('torrent_fetch_failed', true)).toBe('rssDirectoryTaskFailed')
  expect(reasonKey('torrent_fetch_failed', false)).toBe('rssReasonTorrentFetchFailed')
  expect(reasonKey('constructor', true)).toBeNull()
})

describe('itemStatusKey：关联任务', () => {
  test('任务存在：取真实状态', () => {
    expect(itemStatusKey(downloaded, { t1: encodeTaskState(3, false) })).toBe('statusCompleted')
    expect(itemStatusKey(downloaded, { t1: encodeTaskState(3, true) })).toBe('statusIncomplete')
  })

  test('任务表完整且找不到任务：已删除', () => {
    expect(itemStatusKey(downloaded, {})).toBe('rssTaskMissing')
  })

  test('任务表载入期间（状态未知）：不能判定为已删除', () => {
    expect(itemStatusKey(downloaded, { t1: TASK_STATE_UNKNOWN })).toBe('rssTaskCreated')
  })
})

test('已处置条目区分任务清理与手动忽略', () => {
  const ignored = { ...downloaded, status: 2, taskId: '' }
  expect(itemStatusKey({ ...ignored, reason: 'duplicate_torrent' }, {})).toBe('rssStatusDuplicateTorrent')
  expect(itemStatusKey({ ...ignored, reason: 'task_removed' }, {})).toBe('rssStatusTaskRemoved')
  expect(itemStatusKey({ ...ignored, reason: '' }, {})).toBe('rssStatusIgnored')
})
