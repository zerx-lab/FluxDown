// 当前语言与词典。语言取 `mobile.locale` 偏好，没有时跟随系统首选语言；任一变化都立即换词典，
// 界面原地更新，不重建。
//
// 不调 NSH 的 `setLocale`：它把定下的语言排到 `localeSettings().languages` 最前，之后认不出手机的语言，
// 换手机语言、改回「跟随系统」都不生效。应用内选定的语言由外壳设给视图。
// 因此 `Intl` 的默认语言可能是手机的，不是应用的：日期与数字一律经 `fmt`，直接用 `Intl` 时写明 `language()`。
import { effect, localeSettings, signal } from "nsh";
import { native } from "../bridge";
import type { Params, TFunction } from "../shared/settings";
import { prefs } from "../store/devicePrefs";
import { matchLanguage } from "./match";
import { tables } from "./tables.gen";
import type { MessageKey } from "./tables.gen";

export type { MessageKey };

interface Dictionary {
  tag: string;
  table: Readonly<Record<string, string>>;
}

const LOCALE_PREF = "mobile.locale";
const tags = tables.map((entry) => entry.tag);
const current = signal<Dictionary>({ tag: "en", table: {} });

/** 可选语言与各自的自称，英文、简体中文在前。 */
export const languages: readonly { tag: string; name: string }[] = tables;

/** 最近要求的语言；载入途中又换了语言时，旧结果作废。 */
let wanted = "";

async function load(tag: string): Promise<void> {
  const url = tables.find((entry) => entry.tag === tag)?.url;
  if (!url) return;
  try {
    const response = await fetch(url);
    const table = (await response.json()) as Dictionary["table"];
    if (wanted !== tag) return;
    current.set({ tag, table });
  } catch (error) {
    await native.log.write({ level: "error", message: `dictionary ${tag}: ${String(error)}` });
  }
}

/** 按当前偏好与系统语言选词典；没有变化时什么都不做。 */
async function select(): Promise<void> {
  const choice = prefs.get(LOCALE_PREF, "");
  const system = localeSettings().languages;
  const tag = matchLanguage(choice ? [choice, ...system] : system, tags);
  if (tag === wanted) return;
  wanted = tag;
  await load(tag);
}

/** 首个词典载入后完成。载入失败也完成：界面退回键名，不会停在启动画面。 */
export const i18nReady: Promise<void> = select();
effect(() => void select());

/** 当前词典代码，如 `zh`、`zh-TW`。 */
export function language(): string {
  return current().tag;
}

/** 用户在应用内选定的语言；null 表示跟随系统。 */
export function languageChoice(): string | null {
  return prefs.get(LOCALE_PREF, "") || null;
}

/** 交给外壳保存，并与系统的「应用语言」保持一致；`prefs.changed` 回来后生效。 */
export async function setLanguage(tag: string | null): Promise<void> {
  await native.locale.set({ tag });
}

const CJK = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]/u;

/** 模板里代入处两侧的空格是给拉丁字母和数字留的；代入的也是中文或日文时去掉。 */
const spacing = (space: string, inside = "", outside = ""): string =>
  space !== "" && CJK.test(inside) && CJK.test(outside) ? "" : space;

/** 按键取文字，键不检查；给 `src/shared` 的函数用。界面代码用 {@link t}。 */
export const translate: TFunction = (key, params) => {
  const text = current().table[key] ?? key;
  if (!params) return text;
  // 一次替换完：代入的内容（文件名、设备名）里即使有花括号也不会再被展开。
  return text.replace(/( ?)\{(\w+)\}( ?)/g, (whole: string, before: string, name: string, after: string, at: number) => {
    if (!(name in params)) return whole;
    const value = String(params[name]);
    return spacing(before, value[0], text[at - 1]) + value + spacing(after, value.at(-1), text[at + whole.length]);
  });
};

/** 界面文字。在绑定里调用会随语言更新。 */
export const t: (key: MessageKey, params?: Params) => string = translate;
