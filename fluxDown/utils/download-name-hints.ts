/** Optional display suggestions, never the requested output filename. */
export interface DownloadNameHints {
  linkText?: string;
  pageTitle?: string;
}

export const MAX_DOWNLOAD_HINT_URL_LENGTH = 8_192;
const MAX_HINT_LENGTH = 256;

function normalizeText(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const last = value.charCodeAt(MAX_HINT_LENGTH - 1);
  const end = value.length > MAX_HINT_LENGTH && last >= 0xd800 && last <= 0xdbff
    ? MAX_HINT_LENGTH - 1
    : MAX_HINT_LENGTH;
  return value.slice(0, end).replace(/[\s\u0000-\u001F\u007F]+/g, " ").trim() || undefined;
}

export function normalizeDownloadNameHints(link: unknown, title: unknown): DownloadNameHints | undefined {
  const linkText = normalizeText(link);
  const pageTitle = normalizeText(title);
  if (linkText && pageTitle) return { linkText, pageTitle };
  if (linkText) return { linkText };
  if (pageTitle) return { pageTitle };
  return undefined;
}

export function afterDownloadClickDispatch(event: Event, report: (canceled: boolean) => void): void {
  const finish = () => report(event.defaultPrevented);
  queueMicrotask(() => {
    // For trusted browser events, a microtask checkpoint can run between listeners.
    if (event.eventPhase === Event.NONE) finish();
    else setTimeout(finish, 0);
  });
}
