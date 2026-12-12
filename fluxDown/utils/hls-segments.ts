/** 普通清单直接保存绝对地址。超预算时，共享目录只存一次，文件名和查询参数仍逐条精确匹配。 */
export interface HlsSegments {
  segmentUrls?: readonly string[];
  segmentGroups?: readonly { dir: string; files: readonly string[] }[];
}

const MAX_SEGMENT_URLS = 4096;
const MAX_SEGMENT_CHARS = 384 * 1024;
const MAX_GROUPS = 16;
const MAX_FILES = 16 * 1024;
// 限制带查询参数的文件交给站点去重规则时的展开量，避免短相对路径反复拼接超长基址。
const MAX_QUERY_CHARS = 8 * 1024 * 1024;

/** 输入为已绝对化的 HTTP(S) 地址或其去重键，保留签名参数中的斜杠。 */
export function fileOffset(url: string): number {
  const query = url.search(/[?#]/);
  return url.lastIndexOf("/", query < 0 ? url.length : query) + 1;
}

export class SegmentUrls {
  private readonly urls = new Set<string>();
  private readonly groups = new Map<string, Set<string>>();
  private chars = 0;
  private files = 0;
  private queryChars = 0;
  private compacted = false;

  add(url: string): void {
    if (url.length > MAX_SEGMENT_CHARS || this.urls.has(url)) return;
    if (!this.compacted && this.chars + url.length > MAX_SEGMENT_CHARS) {
      // 仅在字符预算耗尽时重排一次。分组放不下的旧地址保留原样。
      this.compacted = true;
      for (const stored of this.urls) {
        const offset = fileOffset(stored);
        this.chars -= stored.length;
        if (this.addFile(stored.slice(0, offset), stored.slice(offset))) this.urls.delete(stored);
        else this.chars += stored.length;
      }
    }
    if (this.groups.size || this.compacted || this.urls.size >= MAX_SEGMENT_URLS) {
      const offset = fileOffset(url);
      if (this.addFile(url.slice(0, offset), url.slice(offset))) return;
    }
    if (this.urls.size < MAX_SEGMENT_URLS && this.chars + url.length <= MAX_SEGMENT_CHARS) {
      this.urls.add(url);
      this.chars += url.length;
    }
  }

  private addFile(dir: string, file: string): boolean {
    const group = this.groups.get(dir);
    if (group?.has(file)) return true;
    if ((!group && this.groups.size >= MAX_GROUPS) || this.files >= MAX_FILES) return false;
    const chars = file.length + (group ? 0 : dir.length);
    const queryChars = /[?#]/.test(file) ? dir.length + file.length : 0;
    if (this.chars + chars > MAX_SEGMENT_CHARS || this.queryChars + queryChars > MAX_QUERY_CHARS) return false;
    if (group) group.add(file);
    else this.groups.set(dir, new Set([file]));
    this.chars += chars;
    this.queryChars += queryChars;
    this.files++;
    return true;
  }

  /** 页面消息与会话快照不能信任，所有组与明文地址共用同一份字符预算。 */
  static from(record: Record<string, unknown> | HlsSegments): SegmentUrls {
    const segments = new SegmentUrls();
    if (Array.isArray(record.segmentUrls)) {
      for (const url of record.segmentUrls.slice(0, MAX_SEGMENT_URLS)) {
        if (typeof url === "string" && /^https?:\/\//i.test(url)) segments.add(url);
      }
    }
    if (Array.isArray(record.segmentGroups)) {
      let remaining = MAX_FILES;
      for (const group of record.segmentGroups.slice(0, MAX_GROUPS)) {
        const dir = group?.dir;
        if (typeof dir !== "string" || dir.length > MAX_SEGMENT_CHARS || !/^https?:\/\/[^?#]+\/$/i.test(dir)) continue;
        if (!Array.isArray(group.files)) continue;
        for (const file of group.files) {
          if (remaining-- <= 0) return segments;
          if (typeof file === "string" && file.length <= MAX_SEGMENT_CHARS && !fileOffset(file)) {
            segments.addFile(dir, file);
          }
        }
      }
    }
    return segments;
  }

  attach(info: HlsSegments): void {
    if (this.urls.size) info.segmentUrls = [...this.urls];
    else delete info.segmentUrls;
    if (this.groups.size) info.segmentGroups = Array.from(this.groups, ([dir, files]) => ({ dir, files: [...files] }));
    else delete info.segmentGroups;
  }
}

export function segmentChars(info: HlsSegments): number {
  let chars = 0;
  for (const url of info.segmentUrls ?? []) chars += url.length;
  for (const { dir, files } of info.segmentGroups ?? []) {
    chars += dir.length;
    for (const file of files) chars += file.length;
  }
  return chars;
}
