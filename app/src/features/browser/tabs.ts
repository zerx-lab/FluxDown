// 标签页：打开、切换、关闭与恢复。网页由外壳按 `tabId` 留着（CONTRACT §3.11），这里只有界面要用的状态。
import { batch, type NativeComponentRef, signal, untracked } from "nsh";
import { bridge, native, onHost } from "../../bridge";
import { randomUuid } from "../../shared/files";
import { router } from "../../shell";
import { prefs } from "../../store";
import { logFailure } from "../../store/log";
import { isPage, withoutLogin } from "./address";
import { command, type PageCommands, type PageNavigation, type PageProblem } from "./component";
import { extensionsReady } from "./extensions";
import { browserEmptied, clearsOnExit, prepareBrowser, recordVisit, retitleVisit } from "./library";
import { forgetTab } from "./media";

/** 一个标签页；属性是响应式的，在绑定里读会随网页更新。 */
export interface BrowserTab {
  readonly id: string;
  /** null 是新标签页。 */
  readonly url: string | null;
  readonly title: string;
  readonly incognito: boolean;
  readonly desktopSite: boolean;
  /** 由哪个标签页打开；返回时关掉自己回到它。 */
  readonly opener: string | null;
  /** 由其他应用打开；返回时关掉自己回到那个应用。重启后不再记得。 */
  readonly external: boolean;
  /** 网页组件报告之前为 null。 */
  readonly navigation: PageNavigation | null;
  readonly problem: PageProblem | null;
}

export interface OpenTabOptions {
  /** 缺省同打开它的标签页，没有时为普通标签页。 */
  incognito?: boolean;
  opener?: string;
  external?: boolean;
  /** 默认 true：切过去。 */
  foreground?: boolean;
}

/** 重启后找回标签页用；键由外壳原样保存。 */
const SAVED_KEY = "ui.browser.tabs";
const SAVE_DELAY_MS = 500;
const MAX_SAVED_URL = 8192;
/** 后台打开、还没看过的标签页最多同时加载几个；加上正在看的不超过外壳的上限 3。 */
const MAX_LOADING = 2;

type SavedTab = Pick<BrowserTab, "id" | "title" | "desktopSite" | "opener"> & { url: string };

interface SavedTabs {
  active: string | null;
  tabs: readonly SavedTab[];
}

class Tab implements BrowserTab {
  readonly id: string;
  readonly incognito: boolean;
  readonly opener: string | null;
  readonly external: boolean;
  readonly state;
  /** 已经记进历史的一次访问，重新接上网页时不再记。 */
  recorded = { url: "", title: "" };

  constructor(from: Pick<BrowserTab, "id" | "url" | "title" | "incognito" | "desktopSite" | "opener"> & { external?: boolean }) {
    this.id = from.id;
    this.incognito = from.incognito;
    this.opener = from.opener;
    this.external = from.external ?? false;
    this.state = {
      url: signal(from.url),
      title: signal(from.title),
      desktopSite: signal(from.desktopSite),
      navigation: signal<PageNavigation | null>(null),
      problem: signal<PageProblem | null>(null),
    };
  }

  get url(): string | null {
    return this.state.url();
  }

  get title(): string {
    return this.state.title();
  }

  get desktopSite(): boolean {
    return this.state.desktopSite();
  }

  get navigation(): PageNavigation | null {
    return this.state.navigation();
  }

  get problem(): PageProblem | null {
    return this.state.problem();
  }
}

const list = signal<readonly Tab[]>([]);
const activeId = signal<string | null>(null);
/** 后台打开、还没切过去的，后打开的在后。 */
const loading = signal<readonly string[]>([]);

const find = (id: string | null): Tab | undefined => list().find((tab) => tab.id === id);

export const tabs = (): readonly BrowserTab[] => list();

export const activeTab = (): BrowserTab | null => find(activeId()) ?? null;

/** 网页还没有结果。组件报告之前也算：连不上的网站要等很久，不能看起来像没反应。 */
export const isLoading = (tab: BrowserTab | null): boolean =>
  tab !== null && tab.url !== null && tab.problem === null && (tab.navigation?.loading ?? true);

/** 要有网页组件的标签页：正在看的，以及后台打开、正在加载的。其余的网页由外壳留着或保存。 */
export function mountedTabs(): readonly BrowserTab[] {
  if (!prepared()) return [];
  const shown = activeId();
  return list().filter((tab) => tab.url !== null && (tab.id === shown || loading().includes(tab.id)));
}

// -- 打开与关闭 --

export function openTab(url: string | null, options: OpenTabOptions = {}): string {
  return untracked(() =>
    batch(() => {
      if (list().length === 0) prepare();
      const opener = find(options.opener ?? null);
      const tab = new Tab({
        id: randomUuid(),
        url,
        title: "",
        incognito: options.incognito ?? opener?.incognito ?? false,
        // 与打开它的网页一致：不一致时外壳会重新加载，登录弹窗就断了联系。
        desktopSite: opener?.desktopSite ?? false,
        opener: opener?.id ?? null,
        external: options.external,
      });
      // 同一个网页打开的几个，按打开的先后排在它后面。
      const index =
        opener === undefined ? list().length : list().findLastIndex((other) => other === opener || other.opener === opener.id) + 1;
      list.update((all) => all.toSpliced(index, 0, tab));
      if (options.foreground === false && activeId() !== null) {
        loading.update((ids) => [...ids, tab.id].slice(-MAX_LOADING));
      } else {
        activeId.set(tab.id);
      }
      saveSoon();
      return tab.id;
    }),
  );
}

export function showTab(id: string): void {
  untracked(() =>
    batch(() => {
      if (find(id) === undefined) return;
      activeId.set(id);
      loading.update((ids) => ids.filter((other) => other !== id));
      saveSoon();
    }),
  );
}

/** 关闭后回到打开它的标签页，没有时到相邻的一个。 */
export function closeTab(id: string): void {
  untracked(() =>
    batch(() => {
      const index = list().findIndex((tab) => tab.id === id);
      const tab = list()[index];
      if (tab === undefined) return;
      const rest = list().toSpliced(index, 1);
      list.set(rest);
      loading.update((ids) => ids.filter((other) => other !== id));
      if (activeId() === id) {
        const next = rest.find((other) => other.id === tab.opener) ?? rest[index] ?? rest.at(-1);
        if (next === undefined) activeId.set(null);
        else showTab(next.id);
      }
      release([tab]);
    }),
  );
}

/** 外壳要求关掉标签页；`blank` 见组件的 `close`。 */
export function pageClosed(id: string, blank: boolean): void {
  untracked(() =>
    batch(() => {
      const tab = find(id);
      if (tab === undefined) return;
      if (blank && activeId() === id && find(tab.opener) === undefined) {
        // 正看着它又没有来源可回：原地换成起始页。一直有标签页，不算退出浏览器。
        const start = new Tab({ id: randomUuid(), url: null, title: "", incognito: tab.incognito, desktopSite: false, opener: null });
        list.update((all) => all.map((other) => (other === tab ? start : other)));
        activeId.set(start.id);
        release([tab]);
      } else {
        closeTab(id);
      }
      // 立即存：留着下载地址的话，重启后又会请求一次。
      save();
    }),
  );
}

export function closeAllTabs(): void {
  untracked(() =>
    batch(() => {
      const closed = list();
      list.set([]);
      loading.set([]);
      activeId.set(null);
      release(closed);
    }),
  );
}

function release(closed: readonly Tab[]): void {
  if (closed.length === 0) return;
  for (const { id } of closed) {
    forgetTab(id);
    native.browser.closeTab({ tabId: id }).catch((error: unknown) => logFailure(bridge, "browser.closeTab", error));
  }
  saveSoon();
  // 必须在下一次 `prepareBrowser` 之前登记，新标签页才会等清除做完。
  if (untracked(list).length === 0) browserEmptied();
}

/** 在当前标签页打开；没有标签页时新开。 */
export function visit(url: string): void {
  untracked(() => {
    const tab = find(activeId());
    if (tab === undefined) {
      openTab(url);
      return;
    }
    // 组件出现之前，`url` 就是它要打开的地址；之后要用命令，地址等网页换上来再变。
    if (pages.has(tab.id)) send(tab.id, "load", { url });
    else tab.state.url.set(url);
    saveSoon();
  });
}

/** 看完其他应用交来的网页：关掉它，回到那个应用。 */
export function leaveExternal(id: string): void {
  closeTab(id);
  // 没有别的网页可看时，下次打开应用不该停在空的浏览器里。
  if (untracked(() => list().every((tab) => tab.url === null))) router.pop();
  native.system.leave().catch((error: unknown) => logFailure(bridge, "system.leave", error));
}

/** 从应用别处进入浏览器；不带网址时回到上次的标签页。`external`：网址由其他应用交来。 */
export function openBrowser(url?: string, external = false): void {
  untracked(() =>
    batch(() => {
      restore();
      if (url === undefined) {
        if (list().length === 0) openTab(null);
      } else if (external) {
        openTab(url, { external });
      } else {
        const open = list().find((tab) => !tab.incognito && tab.url === url);
        const shown = find(activeId());
        if (open !== undefined) showTab(open.id);
        else if (shown !== undefined && shown.url === null && !shown.incognito) visit(url);
        else openTab(url);
      }
      router.push({ name: "browser" });
    }),
  );
}

// -- 网页组件 --

/** 界面里的网页组件；命令发给它们。 */
const pages = new Map<string, NativeComponentRef>();

/** @returns 组件卸下时调用。窗口宽窄变化时新组件可能先出现，只移除自己。 */
export function attachPage(id: string, page: NativeComponentRef): () => void {
  pages.set(id, page);
  return () => {
    if (pages.get(id) === page) pages.delete(id);
  };
}

/** @returns 标签页此刻有没有网页组件；没有时命令发不出去。 */
export function send<K extends keyof PageCommands>(
  id: string,
  name: K,
  ...args: PageCommands[K] extends undefined ? [] : [PageCommands[K]]
): boolean {
  const page = pages.get(id);
  command(page, name, ...args);
  return page !== undefined;
}

export function navigated(id: string, navigation: PageNavigation): void {
  untracked(() =>
    batch(() => {
      const tab = find(id);
      if (tab === undefined) return;
      const { url, title } = navigation;
      const problem = tab.problem;
      const changed = url !== "" && (url !== tab.url || title !== tab.title);
      tab.state.navigation.set(navigation);
      if (url !== "") tab.state.url.set(url);
      tab.state.title.set(title);
      // 出错的地址还停在那里；开始重新加载，或回到了之前的网页，才算过去。
      if (problem !== null && (navigation.loading || url !== problem.url)) tab.state.problem.set(null);
      if (changed) saveSoon();
      if (!navigation.loading && tab.problem === null) record(tab, url, title);
    }),
  );
}

export function failed(id: string, problem: PageProblem): void {
  untracked(() => find(id)?.state.problem.set(problem));
}

export function setDesktopSite(id: string, on: boolean): void {
  untracked(() => {
    find(id)?.state.desktopSite.set(on);
    saveSoon();
  });
}

/** 标题常在载入之后才有，之后还可能再变，都算同一次访问。 */
function record(tab: Tab, url: string, title: string): void {
  if (tab.incognito || !isPage(url)) return;
  const { recorded } = tab;
  if (url !== recorded.url) recordVisit(url, title);
  else if (title !== recorded.title) retitleVisit(url, title);
  tab.recorded = { url, title };
}

// -- 上次留下的数据 --

/** 上次留下的数据清理完、规则与插件脚本交给外壳之前，不创建网页。 */
const prepared = signal(false);
let preparing = 0;

function prepare(): void {
  prepared.set(false);
  preparing += 1;
  const turn = preparing;
  void Promise.all([prepareBrowser(), extensionsReady()]).then(() => {
    if (turn === preparing) prepared.set(true);
  });
}

// -- 重启后恢复 --

let restored = false;
let saved = "";
let timer: ReturnType<typeof setTimeout> | undefined;

function restore(): void {
  if (restored) return;
  restored = true;
  // 退到后台后进程随时可能被回收。
  onHost("lifecycle", ({ visible }) => {
    if (!visible && timer !== undefined) save();
  });
  saved = prefs.get(SAVED_KEY, "");
  if (saved === "" || clearsOnExit()) return;
  const { active, tabs: before } = JSON.parse(saved) as SavedTabs;
  const found = before.map((tab) => new Tab({ ...tab, incognito: false }));
  if (found.length === 0) return;
  prepare();
  // 上次载入过的网页不算新的访问。
  for (const tab of found) tab.recorded = { url: tab.url ?? "", title: tab.title };
  list.set(found);
  activeId.set((find(active) ?? found.at(-1))?.id ?? null);
}

function saveSoon(): void {
  timer ??= setTimeout(save, SAVE_DELAY_MS);
}

function save(): void {
  clearTimeout(timer);
  timer = undefined;
  const text = untracked(() => (clearsOnExit() ? "" : describeTabs()));
  if (text === saved) return;
  saved = text;
  void prefs.save(SAVED_KEY, text === "" ? null : text);
}

/** 无痕标签页、空白的新标签页与 `about:` 等不是网址的不存。 */
function describeTabs(): string {
  const kept = list().flatMap((tab): SavedTab[] => {
    const { id, url, title, desktopSite, opener } = tab;
    if (tab.incognito || url === null || !isPage(url) || url.length > MAX_SAVED_URL) return [];
    return [{ id, url: withoutLogin(url), title, desktopSite, opener }];
  });
  if (kept.length === 0) return "";
  return JSON.stringify({ active: activeId(), tabs: kept } satisfies SavedTabs);
}
