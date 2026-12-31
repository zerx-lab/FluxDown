// 表单里的链接：输入框的文字、从中认出的链接、改过的文件名与单独去掉的条目。
import type { Accessor } from "nsh";
import { batch, computed, signal, untracked } from "nsh";
import { entryToText, parseFlvInput, removeDraftUrls } from "../../shared/links";
import type { BatchLink } from "./batch";
import { isolate, type LineIssue, type LinkCommand, recognize, tidy } from "./recognize";

export type NamedLink = readonly [url: string, name: string];
export type SizedLink = readonly [url: string, size: number];

/** 打开面板时填好的链接。 */
export interface LinkSeed {
  text?: string;
  /** 原样使用、不按编号范围展开的链接；外部给的链接都要列在这里。 */
  literal?: readonly string[];
  /** 编号范围里单独去掉的链接。 */
  removed?: readonly string[];
  /** 用户改过的文件名。 */
  names?: readonly NamedLink[];
  /** 来源建议的文件名；主机得到更准的名字时会换掉。 */
  suggested?: readonly NamedLink[];
  /** 来源已经知道的字节数。 */
  sizes?: readonly SizedLink[];
  /** 来源认定是视频流的链接（`hlsHint`）。 */
  streams?: readonly string[];
  /** 要用 POST 提交的链接与它的 urlencoded 请求体。 */
  forms?: readonly (readonly [url: string, body: string])[];
  /** 声音在另一个文件里的链接与它的音轨地址。 */
  audios?: readonly (readonly [url: string, audioUrl: string])[];
}

export interface FormLink {
  /** 表单里不重复，可以当键。 */
  readonly url: string;
  /** 随请求发出的文件名；空串由主机决定。 */
  readonly fileName: string;
  /** 文件名只是来源的建议。 */
  readonly nameIsHint: boolean;
  /** 用户在面板里改过名；命令自带的文件名不算。 */
  readonly renamed: boolean;
  /** `算法=哈希`，空串不校验。 */
  readonly checksum: string;
  /** 来源认定是视频流。 */
  readonly stream: boolean;
  /** 要用 POST 提交的 urlencoded 请求体；null 是普通的 GET。 */
  readonly form: string | null;
  /** 音轨的地址，下载后与画面合成一个文件；null 是没有单独的音轨。 */
  readonly audioUrl: string | null;
  /** 来源已经知道的字节数。 */
  readonly size: number | null;
}

export interface FormLinks {
  readonly text: Accessor<string>;
  setText(text: string): void;
  /** 整理后接在已有内容后面；命令里的请求信息填进它自己链接的选项。 */
  paste(text: string): void;
  readonly links: Accessor<readonly FormLink[]>;
  readonly issues: Accessor<readonly LineIssue[]>;
  /** 重复而略过的条数。 */
  readonly repeated: Accessor<number>;
  readonly rangeLimitExceeded: Accessor<boolean>;
  /** 空串恢复成自动的名字。 */
  rename(url: string, name: string): void;
  remove(urls: readonly string[]): void;
  /** 提交之后只留下没有成功的。 */
  keepOnly(urls: readonly string[]): void;
  /** 把已经移走的条目放回来，排在已有内容后面。 */
  putBack(items: readonly BatchLink[]): void;
}

/** 放回输入框的写法。来源建议的文件名不写进去，免得变成用户指定的。 */
export const linkText = ({ url, fileName, nameIsHint, checksum }: FormLink): string =>
  entryToText({ url, fileName: nameIsHint ? "" : fileName, checksum });

/** 一次插入这么多字，按粘贴处理：系统菜单里的「粘贴」只会触发输入。 */
const PASTED_LENGTH = 12;

/** 从 `before` 改成 `after` 时插入的字数；选中旧内容再粘贴时，总长度可能反而变短。 */
export function insertedLength(before: string, after: string): number {
  const shorter = Math.min(before.length, after.length);
  let start = 0;
  while (start < shorter && before.charCodeAt(start) === after.charCodeAt(start)) start++;
  let end = 0;
  while (end < shorter - start && before.charCodeAt(before.length - 1 - end) === after.charCodeAt(after.length - 1 - end)) end++;
  return after.length - start - end;
}

interface LinkEvents {
  onChange: () => void;
  /** 粘贴的内容里有命令，带着各自的请求信息。 */
  onCommands: (commands: readonly LinkCommand[]) => void;
}

/** 组件体内调用。 */
export function useFormLinks(initial: LinkSeed, events: LinkEvents, recording: Accessor<boolean> = () => false) {
  const text = signal(initial.text ?? "");
  const literal = signal<ReadonlySet<string>>(new Set(initial.literal));
  const removed = signal<ReadonlySet<string>>(new Set(initial.removed));
  const names = signal<ReadonlyMap<string, string>>(new Map(initial.names));
  const suggested = new Map(initial.suggested);
  const sizes = new Map(initial.sizes);
  const streams = new Set(initial.streams);
  const forms = new Map(initial.forms);
  const audios = new Map(initial.audios);

  const recognition = computed(() => {
    if (!recording()) return recognize({ text: text(), literalUrls: literal() });
    const parsed = parseFlvInput(text());
    return { entries: parsed.entries, repeated: 0, issues: [], rangeLimitExceeded: false, unexpanded: [] };
  });
  const links = computed<readonly FormLink[]>(() => {
    const gone = removed();
    const renamed = names();
    return recognition()
      .entries.filter((entry) => !gone.has(entry.url))
      .map(({ url, fileName, checksum }) => {
        const own = renamed.get(url) ?? fileName;
        const hint = own === "" ? (suggested.get(url) ?? "") : "";
        return {
          url,
          fileName: own || hint,
          nameIsHint: hint !== "",
          renamed: renamed.has(url),
          checksum,
          stream: streams.has(url),
          form: forms.get(url) ?? null,
          audioUrl: audios.get(url) ?? null,
          size: sizes.get(url) ?? null,
        };
      });
  });

  const replaceText = (next: string) => {
    batch(() => {
      text.set(next);
      events.onChange();
      if (next.trim() !== "") return;
      literal.set(new Set());
      names.set(new Map());
      removed.set(new Set());
    });
  };
  const absorb = (raw: string): string => {
    const tidied = tidy(raw.replace(/\r\n?/g, "\n"));
    if (tidied.commands.length > 0) events.onCommands(tidied.commands);
    if (tidied.literal.length > 0) literal.update((known) => new Set([...known, ...tidied.literal]));
    return tidied.text;
  };
  const append = (added: string) => {
    const before = untracked(text).trimEnd();
    replaceText(before === "" ? added : `${before}\n${added}`);
  };
  const restore = (urls: ReadonlySet<string>) => {
    if (untracked(removed).size > 0) removed.update((gone) => new Set([...gone].filter((url) => !urls.has(url))));
  };
  const remove = (urls: readonly string[]) => {
    const gone = new Set(urls);
    if (untracked(recording)) {
      if (gone.has(untracked(text).trim())) replaceText("");
      return;
    }
    const next = removeDraftUrls(isolate({ text: untracked(text), literalUrls: untracked(literal) }, gone), gone);
    // 编号范围一行展开成多条，去不掉整行，单独记下。
    const left = recognize(next).entries.filter((entry) => gone.has(entry.url));
    batch(() => {
      literal.set(next.literalUrls);
      replaceText(next.text);
      if (left.length > 0) removed.update((known) => new Set([...known, ...left.map((entry) => entry.url)]));
    });
  };

  const api: FormLinks = {
    text,
    setText(next) {
      if (untracked(recording)) { replaceText(next); return; }
      const pasted = insertedLength(untracked(text), next) >= PASTED_LENGTH;
      batch(() => replaceText(pasted ? absorb(next) : next));
    },
    paste(raw) {
      if (untracked(recording)) { replaceText(raw); return; }
      batch(() => {
        const added = absorb(raw).trim();
        if (added === "") return;
        append(added);
        // 去掉过又粘贴一次，就是还要它。
        restore(new Set(recognize({ text: added, literalUrls: untracked(literal) }).entries.map((entry) => entry.url)));
      });
    },
    links,
    issues: () => recognition().issues,
    repeated: () => recognition().repeated,
    rangeLimitExceeded: () => recognition().rangeLimitExceeded,
    rename(url, name) {
      names.update((known) => {
        const next = new Map(known);
        if (name.trim() === "") next.delete(url);
        else next.set(url, name.trim());
        return next;
      });
    },
    remove,
    keepOnly(urls) {
      const kept = new Set(urls);
      remove(untracked(links).flatMap((item) => (kept.has(item.url) ? [] : [item.url])));
    },
    putBack(items) {
      const present = new Set(untracked(links).map((item) => item.url));
      const missing = items.filter((item) => !present.has(item.key));
      if (missing.length === 0) return;
      const back = new Set(missing.map((item) => item.key));
      batch(() => {
        literal.update((known) => new Set([...known, ...back]));
        restore(back);
        append(missing.map((item) => item.link).join("\n"));
      });
    },
  };
  return {
    api,
    /** 选项归这些链接。范围太大时一条也不能下载，但它们还在输入框里，各自的选项要留着。 */
    owners: computed<readonly { readonly url: string }[]>(() => {
      const { rangeLimitExceeded, unexpanded } = recognition();
      return rangeLimitExceeded ? [...new Set(unexpanded)].map((url) => ({ url })) : links();
    }),
    clear: () => replaceText(""),
    snapshot: (): LinkSeed =>
      untracked(() => {
        const { entries, unexpanded } = recognition();
        const present = new Set([...entries.map((entry) => entry.url), ...unexpanded]);
        const listed = ([url]: NamedLink) => present.has(url);
        return {
          text: text(),
          literal: [...literal()].filter((url) => present.has(url)),
          removed: [...removed()].filter((url) => present.has(url)),
          names: [...names()].filter(listed),
          suggested: [...suggested].filter(listed),
          sizes: [...sizes].filter(([url]) => present.has(url)),
          streams: [...streams].filter((url) => present.has(url)),
          forms: [...forms].filter(([url]) => present.has(url)),
          audios: [...audios].filter(([url]) => present.has(url)),
        };
      }),
  };
}
