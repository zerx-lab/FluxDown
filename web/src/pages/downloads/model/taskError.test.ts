import { expect, test } from 'bun:test'
import { BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE, BROWSER_ONLY_RESUME_MESSAGE, HTML_RESPONSE_CHANGED_MESSAGE, POST_ONLY_ENDPOINT_MESSAGE, POST_ONLY_RESUME_MESSAGE, UNEXPECTED_HTML_PREFIX, localizeTaskError, taskErrorKey } from './taskError'

test('引擎稳定错误消息映射到 i18n key，其余原样', () => {
  expect(taskErrorKey(POST_ONLY_ENDPOINT_MESSAGE)).toBe('taskErrorPostOnlyEndpoint')
  expect(taskErrorKey(`  ${POST_ONLY_RESUME_MESSAGE}\n`)).toBe('taskErrorPostOnlyResume')
  expect(localizeTaskError(
    (key) => `L:${key}`,
    'download address changed; the existing partial file was kept because the new source could not be verified',
  )).toBe('L:taskErrorUnverifiedSource')
  expect(taskErrorKey(BROWSER_ONLY_RESUME_MESSAGE)).toBe('taskErrorBrowserOnlyResume')
  expect(taskErrorKey(` ${BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE}\n`)).toBe('taskErrorBrowserHandoffSourceMissing')
  expect(taskErrorKey('connection reset')).toBeNull()
  expect(taskErrorKey(`${POST_ONLY_ENDPOINT_MESSAGE} extra`)).toBeNull()
  expect(localizeTaskError((key) => `L:${key}`, POST_ONLY_ENDPOINT_MESSAGE)).toBe('L:taskErrorPostOnlyEndpoint')
  expect(localizeTaskError((key) => `L:${key}`, 'connection reset')).toBe('connection reset')
})

test('远程目录任务只翻译完整的失败码', () => {
  for (const [code, key] of [
    ['remoteTimeout', 'remoteErrorTimeout'],
    ['remoteChanged', 'remoteErrorChanged'],
    ['remoteRestartRequired', 'remoteErrorRestartRequired'],
    ['remoteCancelled', 'remoteErrorCancelled'],
    ['remoteAuth', 'remoteErrorAuth'],
    ['remoteProxyAuth', 'remoteErrorProxyAuth'],
    ['sftpHostKeyChanged', 'remoteErrorHostKeyChanged'],
  ] as const) {
    expect(localizeTaskError((k) => k, ` ${code}\n`)).toBe(key)
    expect(taskErrorKey(`${code}: extra`)).toBeNull()
  }
  expect(taskErrorKey('constructor')).toBeNull()
})

test('换源失败仅翻译完整的 HLS 诊断，保留未知详情', () => {
  for (const [message, key] of [
    ['replacement URL did not return an HLS playlist or a recognizable file', 'taskErrorHlsReplacementInvalid'],
    ['replacement HLS playlist exceeds 16 MiB', 'taskErrorHlsReplacementTooLarge'],
  ] as const) {
    expect(localizeTaskError((k) => k, ` ${message}\n`)).toBe(key)
    expect(taskErrorKey(`${message} (extra detail)`)).toBeNull()
  }
})

test('网页响应失败文案（前缀 / 整串）映射到 i18n key', () => {
  expect(taskErrorKey(`${UNEXPECTED_HTML_PREFIX}text/html) instead of the expected file — x`)).toBe('taskErrorUnexpectedHtml')
  expect(taskErrorKey(HTML_RESPONSE_CHANGED_MESSAGE)).toBe('taskErrorHtmlChanged')
  expect(taskErrorKey(`${HTML_RESPONSE_CHANGED_MESSAGE} extra`)).toBeNull()
})
