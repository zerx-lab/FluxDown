// 搜索的纯规则：设置与动作的匹配次序、命中文字的位置。任务由 `downloads.search` 匹配。
import type { CommandEntry, Routes, SettingsPageEntry } from "../../shell";
import { unavailable } from "../settings/unavailable";

export interface TextPart {
  text: string;
  hit: boolean;
}

/** 按命中切开，供高亮；没有命中时是一整段。 */
export function splitHits(text: string, query: string): TextPart[] {
  const wanted = query.trim().toLowerCase();
  const folded = text.toLowerCase();
  // 少数字符（如 İ）转小写后长度会变，位置对不上，不高亮。
  if (wanted === "" || folded.length !== text.length) return [{ text, hit: false }];
  const parts: TextPart[] = [];
  let from = 0;
  for (let at = folded.indexOf(wanted); at >= 0; at = folded.indexOf(wanted, from)) {
    if (at > from) parts.push({ text: text.slice(from, at), hit: false });
    from = at + wanted.length;
    parts.push({ text: text.slice(at, from), hit: true });
  }
  if (from < text.length) parts.push({ text: text.slice(from), hit: false });
  return parts;
}

const CONTEXT_BEFORE = 16;

/** 长链接只留命中处附近，让命中的文字一定看得见。 */
export function excerpt(text: string, query: string): string {
  const at = text.toLowerCase().indexOf(query.trim().toLowerCase());
  return at > CONTEXT_BEFORE ? `…${text.slice(at - CONTEXT_BEFORE)}` : text;
}

interface Candidate {
  title: string;
  /** 小写的标题。 */
  folded: string;
  /** 小写的别名。 */
  aliases: string;
  /** 不能用的原因。 */
  reason: string | null;
}

export interface SettingCandidate extends Candidate {
  key: string;
  page: SettingsPageEntry;
  focus?: string;
  /** 条目现在没有显示时，要先做什么。 */
  note?: string;
  /** 点按打开的页；不能用、也没有别的页可去时为 null。 */
  opens: Routes["settings"] | null;
}

export interface CommandCandidate extends Candidate {
  key: string;
  entry: CommandEntry;
}

/** 每一页一项，页内每个可定位的条目一项；同一条目的其余关键词是它的别名。没有显示的条目各自一项，不并入它指向的那一项。 */
export function settingCandidates(pages: readonly SettingsPageEntry[]): SettingCandidate[] {
  const found: SettingCandidate[] = [];
  const find = (id: string) => pages.find((page) => page.id === id);
  for (const page of pages) {
    const pageTitle = page.title();
    const blocked = unavailable(page, find);
    const reason = blocked?.reason ?? null;
    const opens = (focus?: string): Routes["settings"] | null => {
      if (blocked === null) return focus === undefined ? { page: page.id } : { page: page.id, focus };
      return blocked.instead === undefined ? null : { page: blocked.instead.id };
    };
    const items = new Map<string, string[]>();
    const aliases: string[] = [];
    const hidden: SettingCandidate[] = [];
    for (const { text, focus, note } of page.keywords()) {
      if (note !== undefined) {
        hidden.push({
          key: `${page.id}/${text}`,
          page,
          focus,
          note,
          title: text,
          folded: text.toLowerCase(),
          aliases: "",
          reason,
          opens: opens(focus),
        });
      } else if (focus === undefined) aliases.push(text);
      else if (items.has(focus)) items.get(focus)?.push(text);
      else items.set(focus, [text]);
    }
    found.push({
      key: page.id,
      page,
      title: pageTitle,
      folded: pageTitle.toLowerCase(),
      aliases: aliases.join("\n").toLowerCase(),
      reason,
      opens: opens(),
    });
    for (const [focus, [title, ...others]] of items) {
      found.push({
        key: `${page.id}/${focus}`,
        page,
        focus,
        title,
        folded: title.toLowerCase(),
        aliases: others.join("\n").toLowerCase(),
        reason,
        opens: opens(focus),
      });
    }
    found.push(...hidden);
  }
  return found;
}

export const commandCandidates = (entries: readonly CommandEntry[]): CommandCandidate[] =>
  entries.map((entry) => {
    const title = entry.title();
    return {
      key: entry.id,
      entry,
      title,
      folded: title.toLowerCase(),
      aliases: (entry.keywords?.() ?? []).join("\n").toLowerCase(),
      reason: entry.available?.() ?? null,
    };
  });

/** 标题开头 < 标题中间 < 别名；不匹配为 `null`。多个词要全部出现。 */
function rankOf(candidate: Candidate, whole: string, words: readonly string[]): number | null {
  if (candidate.folded.startsWith(whole)) return 0;
  if (candidate.folded.includes(whole)) return 1;
  return words.every((word) => candidate.folded.includes(word) || candidate.aliases.includes(word)) ? 2 : null;
}

/** 匹配的项，好的在前；同等时能用的在前，其余保持登记的次序。 */
export function rank<T extends Candidate>(candidates: readonly T[], query: string): T[] {
  const whole = query.trim().toLowerCase();
  if (whole === "") return [];
  const words = whole.split(/\s+/);
  const buckets: T[][] = [[], [], [], [], [], []];
  for (const candidate of candidates) {
    const place = rankOf(candidate, whole, words);
    if (place !== null) buckets[place * 2 + (candidate.reason === null ? 0 : 1)].push(candidate);
  }
  return buckets.flat();
}
