// 没有提交的内容：存成草稿，下次打开恢复；或在内存里放一会儿，处理完别的事接着填。
// 草稿是明文，Cookie、密码与请求头不进草稿。
import type { JsonValue } from "../../shared/protocol";
import type { Sheet } from "../../shell";
import { drafts } from "../../store";
import type { Run } from "./batch";
import type { FormFile, FormSeed } from "./form";
import type { LinkResult } from "./late";
import { changedOptions, DEFAULT_OPTIONS, type OptionId, type Options, proxyWithoutLogin, storableOptions, withoutPasswords } from "./options/model";
import type { OwnedOptions } from "./options/scoped";
import { withoutSecrets } from "./recognize";

const KEY = "newtask";
/** 字段含义变了就加一，旧草稿不再读取。 */
const VERSION = 1;

export interface Draft extends FormSeed {
  text: string;
  options: Options;
  /** 有内容因为敏感没有存下来。 */
  trimmed: boolean;
  /** 存下之后才有的结果，打开时按它去掉已经添加的链接。 */
  late?: readonly LinkResult[];
}

/** 草稿里选中的本地文件。外壳给的凭据只在这次运行里有效，不落盘。 */
let files: readonly FormFile[] = [];

export function readDraft(): Draft | null {
  const saved = drafts.read(KEY) as ({ version?: number } & Partial<Draft>) | null;
  if (saved === null || saved.version !== VERSION || typeof saved.text !== "string") return null;
  // 外壳的文件凭据重启后失效，只剩名字，要请用户重新选择。
  const names = new Set(files.map((file) => file.item.name));
  const missingFiles = (saved.missingFiles ?? []).filter((name) => !names.has(name));
  if (saved.text === "" && files.length === 0 && missingFiles.length === 0 && (saved.uncertain ?? []).length === 0) return null;
  const { version: _, ...draft } = saved;
  return { ...(draft as Draft), options: { ...DEFAULT_OPTIONS, ...draft.options }, files, missingFiles };
}

/**
 * 草稿归哪个面板。关掉的面板可能还在等主机，它的结果不能清掉或盖掉后来打开的面板里的内容。
 * `content` 是草稿现在的内容，空串为没有。
 */
let holder: { panel: object; open: boolean; content: string } | null = null;

/** 面板打开时调用；`content` 是它从草稿恢复出来的内容。 */
export function claimDraft(panel: object, content: string): void {
  holder = { panel, open: true, content };
}

/** 草稿里是别的面板留下的内容，`panel` 再打开时不能占用它。 */
export const isDraftTaken = (panel: object): boolean => holder !== null && holder.panel !== panel && holder.content !== "";

export function releaseDraft(panel: object): void {
  if (holder?.panel === panel) holder.open = false;
}

/**
 * 没有改过就不重写，草稿里「没存下 Cookie」等说明要留着。归别的面板时不写，除非它已经关掉而且什么也没留下。
 * `late` 是 `seed` 里还没有处理的结果。
 */
export function saveDraft(panel: object, content: string, seed: FormSeed, late: readonly LinkResult[] = []): void {
  if (holder !== null && holder.panel !== panel && (holder.open || holder.content !== "")) return;
  if (holder?.panel !== panel) holder = { panel, open: false, content: "" };
  if (content === holder.content) return;
  holder.content = content;
  if (content === "") clear();
  else {
    files = seed.files ?? [];
    drafts.write(KEY, { ...storable(seed), late: late.map(storableResult), version: VERSION } as unknown as JsonValue);
  }
}

const storableResult = (result: LinkResult): LinkResult => ({
  ...result,
  added: result.added.map(withoutPasswords),
  missed: result.missed.map((item) => ({ ...item, url: withoutPasswords(item.url) })),
  uncertain: result.uncertain.map(({ url, link }) => ({ url: withoutPasswords(url), link: withoutPasswords(link) })),
});

/** 草稿与暂存的表单里可能还有这些链接。草稿正由开着的面板编辑时，由那个面板处理。 */
export function recordLate(result: LinkResult): void {
  if (parked !== null) {
    const { sheet, content } = parked;
    parked = { sheet, content: { ...content, late: [...(content.late ?? []), result] } };
  }
  if (holder?.open) return;
  const saved = drafts.read(KEY) as ({ version?: number } & Partial<Draft>) | null;
  if (saved === null || saved.version !== VERSION || !saved.text) return;
  drafts.write(KEY, { ...saved, late: [...(saved.late ?? []), storableResult(result)] } as unknown as JsonValue);
}

/** 内容已经提交，或用户清空了它。 */
export function dropDraft(panel: object): void {
  if (holder?.panel !== panel) return;
  holder.content = "";
  clear();
}

function clear(): void {
  files = [];
  drafts.write(KEY, null);
}

/** 能明文落盘的部分：Cookie、密码、请求头、表单内容与文件凭据都去掉。 */
export function storable({ files: picked = [], forms = [], ...seed }: FormSeed): Omit<Draft, "files"> {
  const plain = withoutSecrets(seed.text ?? "");
  const text = withoutPasswords(plain.text);
  const clean = (urls: readonly string[] = []) => urls.map(withoutPasswords);
  const cleanPairs = <T>(pairs: readonly (readonly [url: string, value: T])[] = []) => pairs.map(([url, value]) => [withoutPasswords(url), value] as const);
  const owned = (seed.owned ?? []).flatMap((item): OwnedOptions[] => {
    const values = storableOptions(item.values);
    return Object.keys(values).length === 0 ? [] : [{ ...item, urls: clean(item.urls), values }];
  });
  return {
    ...seed,
    text,
    literal: clean([...(seed.literal ?? []), ...plain.literal]),
    removed: clean(seed.removed),
    names: cleanPairs(seed.names),
    suggested: cleanPairs(seed.suggested),
    sizes: cleanPairs(seed.sizes),
    streams: clean(seed.streams),
    // 音轨不存下来，恢复后会悄悄下成没有声音的视频。
    audios: cleanPairs(seed.audios).map(([url, audioUrl]) => [url, withoutPasswords(audioUrl)] as const),
    options: { ...DEFAULT_OPTIONS, ...storableOptions(seed.options ?? {}) },
    owned,
    delivered: (seed.delivered ?? []).map((item) => ({ ...item, key: withoutPasswords(item.key) })),
    uncertain: (seed.uncertain ?? []).map((item) => ({ ...item, key: withoutPasswords(item.key), link: withoutPasswords(item.link) })),
    missingFiles: [...new Set([...(seed.missingFiles ?? []), ...picked.map((file) => file.item.name)])],
    textTrimmed: seed.textTrimmed === true || plain.trimmed,
    trimmed: text !== plain.text || secretOptions(seed).length > 0 || forms.length > 0,
  };
}

const SECRETS: Partial<Record<OptionId, (options: Options) => boolean>> = {
  cookies: () => true,
  headers: () => true,
  auth: ({ password }) => password !== "",
  proxy: ({ proxyUrl }) => proxyWithoutLogin(proxyUrl) !== proxyUrl,
  referrer: ({ referrer }) => withoutPasswords(referrer) !== referrer,
};

/** 填过、但不会落盘的选项。 */
export function secretOptions({ options = {}, owned = [] }: FormSeed): OptionId[] {
  const found = [options, ...owned.map((item) => item.values)].flatMap((values) => {
    const all = { ...DEFAULT_OPTIONS, ...values };
    return changedOptions(all, true).filter((id) => SECRETS[id]?.(all) === true);
  });
  return [...new Set(found)];
}

type NewTask = Extract<Sheet, { name: "newTask" }>;

export interface Parked {
  seed: FormSeed;
  /** 暂存之后才有的结果。 */
  late?: readonly LinkResult[];
  /** 只留下这些链接，其余已经添加；缺省时全部留下。 */
  keep?: readonly string[];
  /** 应用重启后没能找回的选项。 */
  lost?: readonly OptionId[];
  /** 内容来自这个批次。重新提交或存进草稿之前，批次的记录要留着。 */
  batch?: Run | null;
}

let parked: { sheet: NewTask; content: Parked } | null = null;

/** 面板要关掉、之后还会回来：打开这里给出的 `sheet` 时原样接着填。只在内存里，含 Cookie 与密码。 */
export function park(sheet: NewTask, content: Parked): NewTask {
  parked = { sheet, content };
  return sheet;
}

/** 取走就清掉。 */
export function unpark(sheet: object): Parked | null {
  if (parked === null || parked.sheet !== sheet) return null;
  const { content } = parked;
  parked = null;
  return content;
}
