import { remoteErrorKey } from '../../../lib/remoteError'

/** 镜像 `native/engine/src/downloader.rs` 的 `POST_ONLY_ENDPOINT_MESSAGE`；改动需两边同步。 */
export const POST_ONLY_ENDPOINT_MESSAGE = 'This link only accepts POST requests (HTTP 405); start the download from the browser'

/** 镜像 `native/engine/src/downloader.rs` 的 `POST_ONLY_RESUME_MESSAGE`；改动需两边同步。 */
export const POST_ONLY_RESUME_MESSAGE = 'This task was started by a browser POST request and cannot be resumed; start it again from the browser'

/** 镜像 `native/engine/src/downloader.rs` 的 `BROWSER_ONLY_RESUME_MESSAGE`；改动需两边同步。 */
export const BROWSER_ONLY_RESUME_MESSAGE = 'This task was started from a browser-only link (blob:/data:) and cannot be resumed; start it again from the browser'

/** 镜像 `native/engine/src/downloader.rs` 的 `BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE`；改动需两边同步。 */
export const BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE = 'The downloaded file was moved or deleted before archiving'

/** 镜像 `native/engine/src/downloader.rs` 的 `UNEXPECTED_HTML_PREFIX`（前缀匹配，后接 Content-Type 等动态内容）。 */
export const UNEXPECTED_HTML_PREFIX = 'server returned HTML page (Content-Type: '

/** 镜像 `native/engine/src/downloader.rs` 的 `HTML_RESPONSE_CHANGED_MESSAGE`。 */
export const HTML_RESPONSE_CHANGED_MESSAGE = 'the server did not return a complete HTML page; nothing was saved'

/** Mirrors `fluxdown_protocol::daemon::UNVERIFIED_SOURCE_ERROR`. */
const UNVERIFIED_SOURCE_ERROR = 'download address changed; the existing partial file was kept because the new source could not be verified'

// Mirrors the saved diagnostics from hls_downloader/root.rs::inspect_replacement.
const HLS_REPLACEMENT_INVALID = 'replacement URL did not return an HLS playlist or a recognizable file'
const HLS_REPLACEMENT_TOO_LARGE = 'replacement HLS playlist exceeds 16 MiB'

/** 引擎稳定错误消息 → i18n key：意外 HTML 按前缀匹配，其余按 trim 后的完整消息匹配。 */
export function taskErrorKey(message: string): string | null {
  const text = message.trim()
  if (text.startsWith(UNEXPECTED_HTML_PREFIX)) return 'taskErrorUnexpectedHtml'
  switch (text) {
    case POST_ONLY_ENDPOINT_MESSAGE:
      return 'taskErrorPostOnlyEndpoint'
    case POST_ONLY_RESUME_MESSAGE:
      return 'taskErrorPostOnlyResume'
    case BROWSER_ONLY_RESUME_MESSAGE:
      return 'taskErrorBrowserOnlyResume'
    case BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE:
      return 'taskErrorBrowserHandoffSourceMissing'
    case HTML_RESPONSE_CHANGED_MESSAGE:
      return 'taskErrorHtmlChanged'
    case UNVERIFIED_SOURCE_ERROR:
      return 'taskErrorUnverifiedSource'
    case HLS_REPLACEMENT_INVALID:
      return 'taskErrorHlsReplacementInvalid'
    case HLS_REPLACEMENT_TOO_LARGE:
      return 'taskErrorHlsReplacementTooLarge'
    default:
      return remoteErrorKey(text) ?? null
  }
}

/** 展示用：已知引擎消息本地化，其余原样返回。 */
export function localizeTaskError(t: (key: string) => string, message: string): string {
  const key = taskErrorKey(message)
  return key === null ? message : t(key)
}
