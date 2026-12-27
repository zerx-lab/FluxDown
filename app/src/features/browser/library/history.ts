// 浏览历史：边浏览边记，存在单独的文件里，进入浏览器时才读。只在这台手机上，不上云，也不写日志。
// 不放偏好：那份文件启动时要整份读，改任何一项都整份重写，主机名册也在里面。
// 不用 `nsh/storage`：它只往文件末尾追加，清除之后旧内容还留在手机上。
import { exists, readFile, rename, unlink, writeFile } from "fs/promises";
import { batch, signal, untracked } from "nsh";
import process from "process";
import { bridge, onHost } from "../../../bridge";
import { prefs } from "../../../store";
import { logFailure } from "../../../store/log";
import { isPage, withoutLogin } from "../address";
import { describePages, parsePages, type SavedPage, titleOf } from "./library";

/** nsh.json 只授权读写这个目录；目录在第一次写入时自动建好。 */
export const HISTORY_FILE = `${process.dataDir}/browser/history`;
/** 写完再换上去：写到一半进程没了，原来的还在。 */
const PARTIAL = `${HISTORY_FILE}.new`;
/** 历史原来存在这个偏好里，读到就搬进文件。 */
export const OLD_HISTORY_KEY = "ui.browser.history";

export const MAX_VISITS = 500;
/** 更长的多是带一次性参数的跳转地址，不记。 */
const MAX_VISIT_URL = 2048;
const SAVE_DELAY_MS = 1000;

/** 手机上那一份；与 `all` 是同一个数组时不用再写。 */
let saved: readonly SavedPage[] = [];
const all = signal(saved);
const ready = signal(false);
let timer: ReturnType<typeof setTimeout> | undefined;

/** 最近访问的在前，每个网址一条。 */
export const visits = (): readonly SavedPage[] => all();

/** 上次留下的已经读完；在这之前不能说「没有历史」。 */
export const visitsReady = (): boolean => ready();

// —— 访问 ——

/** 记一次访问。无痕标签页的访问不要传进来。 */
export function recordVisit(url: string, title: string): void {
  const before = untracked(all);
  const after = withVisit(before, url, title, Date.now());
  if (after === before) return;
  all.set(after);
  timer ??= setTimeout(() => void inTurn(save), SAVE_DELAY_MS);
}

/** 不是网页或网址太长时原样返回。 */
export function withVisit(pages: readonly SavedPage[], url: string, title: string, at: number): readonly SavedPage[] {
  if (!isPage(url) || url.length > MAX_VISIT_URL) return pages;
  const page = withoutLogin(url);
  const before = pages.find((item) => item.url === page);
  // 载入完成时可能还没有标题，先沿用上次的。
  const visit = { url: page, title: titleOf(title) || (before?.title ?? ""), at };
  return [visit, ...pages.filter((item) => item !== before)].slice(0, MAX_VISITS);
}

/**
 * 网页换了标题，不算又访问一次，次序不变。
 * 有的网页不停改标题（未读数、播放进度），所以不为它写文件，跟着下一次访问或退到后台时一起写。
 */
export function retitleVisit(url: string, title: string): void {
  all.set(withTitle(untracked(all), url, title));
}

export function withTitle(pages: readonly SavedPage[], url: string, title: string): readonly SavedPage[] {
  const page = withoutLogin(url);
  const name = titleOf(title);
  const index = pages.findIndex((item) => item.url === page);
  const before = pages[index];
  if (before === undefined || name === "" || name === before.title) return pages;
  return pages.toSpliced(index, 1, { ...before, title: name });
}

export function removeVisit(url: string): void {
  all.set(untracked(all).filter((page) => page.url !== url));
  void inTurn(save);
}

// —— 文件 ——

/** 读、写、清除一个接一个：清除之后，之前的写入不能又把内容写回来。 */
let last: Promise<unknown> = Promise.resolve();

function inTurn<T>(run: () => Promise<T>): Promise<T> {
  const turn = last.then(run);
  last = turn;
  return turn;
}

let loading: Promise<void> | undefined;

/** 读出上次留下的历史，只读一次；要在记第一次访问之前做完。不拒绝。 */
export function loadVisits(): Promise<void> {
  loading ??= inTurn(load);
  return loading;
}

async function load(): Promise<void> {
  const old = untracked(() => prefs.get(OLD_HISTORY_KEY, ""));
  let text = "";
  try {
    if (await exists(HISTORY_FILE)) text = await readFile(HISTORY_FILE, "utf8");
  } catch (error) {
    logFailure(bridge, "browser.history.read", error);
  }
  const found = parsePages(`${text}\n${old}`).slice(0, MAX_VISITS);
  batch(() => {
    all.set(found);
    ready.set(true);
  });
  if (old === "") saved = found;
  else await save();
}

/** 没写成的留着，下次再写。 */
async function save(): Promise<void> {
  stopTimer();
  const pages = untracked(all);
  if (pages === saved) return;
  try {
    if (pages.length === 0) {
      await erase();
    } else {
      await writeFile(PARTIAL, describePages(pages));
      await rename(PARTIAL, HISTORY_FILE);
    }
    saved = pages;
  } catch (error) {
    logFailure(bridge, "browser.history.write", error);
    return;
  }
  await dropOld();
}

/** @returns 是否已从手机上删除；失败时历史还在。 */
export function clearVisits(): Promise<boolean> {
  return inTurn(async () => {
    stopTimer();
    try {
      await erase();
    } catch (error) {
      logFailure(bridge, "browser.history.clear", error);
      return false;
    }
    if (!(await dropOld())) return false;
    saved = [];
    all.set(saved);
    return true;
  });
}

function stopTimer(): void {
  clearTimeout(timer);
  timer = undefined;
}

async function erase(): Promise<void> {
  for (const path of [PARTIAL, HISTORY_FILE]) if (await exists(path)) await unlink(path);
}

async function dropOld(): Promise<boolean> {
  return untracked(() => prefs.get(OLD_HISTORY_KEY, "")) === "" || prefs.save(OLD_HISTORY_KEY, null);
}

/** 退到后台后进程随时可能被回收，先把历史存好。 */
export function saveVisitsInBackground(): void {
  onHost("lifecycle", ({ visible }) => {
    if (!visible) void inTurn(save);
  });
}
