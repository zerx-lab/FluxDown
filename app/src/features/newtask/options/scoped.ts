// 选项属于谁。Cookie、请求头、来源页、用户代理和账号只发给原来的网站；校验值只属于一个链接；
// 命令带来的代理与忽略证书只用于命令里的链接。其余对全部链接生效。
import type { Accessor } from "nsh";
import { batch, computed, effect, signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { hasLoginHeader, headerLines } from "../../task/rules";
import type { LinkCommand } from "../recognize";
import { isInSeries, type Series, seriesOf } from "../series";
import { changedOptions, DEFAULT_OPTIONS, type OptionId, optionNames, type Options } from "./model";

/** 只属于某些链接的选项。 */
export interface OwnedOptions {
  /** `site`：同一网站（协议、主机、端口都相同）的其他链接也用；`link`：只有 `urls` 用。 */
  scope: "site" | "link";
  urls: readonly string[];
  /** `urls` 里有编号范围，只有编号不同的链接也算。 */
  ranged?: boolean;
  values: Partial<Options>;
}

const SITE_KEYS = ["cookies", "headers", "referrer", "userAgent", "user", "password", "saveAuth"] as const;
const ROUTE_KEYS = ["proxy", "proxyUrl", "insecure"] as const;
/** 改到一半的网址会短暂地变成别的网站，停一会儿再说它的设置暂时不用。 */
const SETTLE_MS = 800;
const MAX_SITES = 3;

const DEFAULT_PORTS: Readonly<Record<string, string>> = { http: ":80", https: ":443", ftp: ":21" };

/** 协议、主机与端口；磁力等没有网站的链接只和自己相同。反斜杠同浏览器一样当作斜杠，免得认错主机。 */
export function siteKey(url: string): string {
  const found = /^([a-z][a-z0-9+.-]*):\/\/([^/?#\\]*)/i.exec(url);
  if (found === null) return url;
  const scheme = found[1]!.toLowerCase();
  const host = found[2]!.slice(found[2]!.lastIndexOf("@") + 1).toLowerCase();
  if (host === "") return url;
  const port = DEFAULT_PORTS[scheme];
  return `${scheme}://${port !== undefined && host.endsWith(port) ? host.slice(0, -port.length) : host}`;
}

const siteName = (url: string): string => siteKey(url).replace(/^[^:]*:\/\//, "");

function pick(options: Partial<Options>, keys: readonly (keyof Options)[]): Partial<Options> {
  return Object.fromEntries(keys.flatMap((key) => (options[key] === undefined ? [] : [[key, options[key]]])));
}

function without(options: Partial<Options>, keys: readonly (keyof Options)[]): Partial<Options> {
  return Object.fromEntries(Object.entries(options).filter(([key]) => !keys.includes(key as keyof Options)));
}

const changesOf = (values: Partial<Options>): OptionId[] => changedOptions({ ...DEFAULT_OPTIONS, ...values }, true);

function commandValues({ hints, user, password, proxy, insecure }: LinkCommand["request"]): { site: Partial<Options>; link: Partial<Options> } {
  return {
    site: {
      ...(hints.cookie === "" ? {} : { cookies: hints.cookie }),
      ...(hints.referrer === "" ? {} : { referrer: hints.referrer }),
      ...(hints.userAgent === "" ? {} : { userAgent: hints.userAgent }),
      ...(hints.headers.length === 0 ? {} : { headers: headerLines(Object.fromEntries(hints.headers)) }),
      ...(user === "" ? {} : { user, password }),
    },
    link: { ...(proxy === "" ? {} : { proxy: "custom", proxyUrl: proxy }), ...(insecure ? { insecure } : {}) },
  };
}

const bySite = (urls: readonly string[]): string[][] => {
  const sites = new Map<string, string[]>();
  for (const url of urls) {
    const key = siteKey(url);
    const known = sites.get(key);
    if (known === undefined) sites.set(key, [url]);
    else known.push(url);
  }
  return [...sites.values()];
};

/** 并入 `urls` 已有的值；同一个链接只留一份。 */
function assign(
  owned: readonly OwnedOptions[],
  scope: OwnedOptions["scope"],
  urls: readonly string[],
  values: Partial<Options>,
  ranged = false,
): OwnedOptions[] {
  if (urls.length === 0 || Object.keys(values).length === 0) return [...owned];
  const mine = new Set(urls);
  const before = owned.find((item) => item.scope === scope && item.urls.some((url) => mine.has(url)));
  const rest = owned.flatMap((item) => {
    if (item.scope !== scope) return [item];
    const left = item.urls.filter((url) => !mine.has(url));
    return left.length === 0 ? [] : [{ ...item, urls: left }];
  });
  return [...rest, { scope, urls, ...(ranged ? { ranged } : {}), values: { ...before?.values, ...values } }];
}

const rangesOf = ({ urls, ranged }: Pick<OwnedOptions, "urls" | "ranged">): Series[] => (ranged ? urls.flatMap((url) => seriesOf(url) ?? []) : []);

interface Index {
  present: ReadonlySet<string>;
  exact: ReadonlyMap<string, OwnedOptions>;
  site: ReadonlyMap<string, { owner: OwnedOptions; alive: boolean }>;
  link: ReadonlyMap<string, OwnedOptions>;
}

function indexOf(owned: readonly OwnedOptions[], present: ReadonlySet<string>): Index {
  const exact = new Map<string, OwnedOptions>();
  const site = new Map<string, { owner: OwnedOptions; alive: boolean }>();
  const link = new Map<string, OwnedOptions>();
  for (const item of owned) for (const url of item.urls) (item.scope === "site" ? exact : link).set(url, item);
  // 登记过的链接优先，其次才按编号范围认；后来的命令优先。
  for (const item of [...owned].reverse()) {
    const known = item.scope === "site" ? exact : link;
    for (const series of rangesOf(item)) for (const url of present) if (!known.has(url) && isInSeries(series, url)) known.set(url, item);
  }
  const living = new Set([...present].map((url) => exact.get(url)));
  for (const item of owned) {
    if (item.scope === "link") continue;
    const key = siteKey(item.urls[0]!);
    // 还在用的优先；都不在用时取最近的，免得拿到很早以前的登录信息。
    if (site.get(key)?.alive !== true) site.set(key, { owner: item, alive: living.has(item) });
  }
  return { present, exact, site, link };
}

const ownerIn = ({ exact, site }: Index, url: string): OwnedOptions | undefined => exact.get(url) ?? site.get(siteKey(url))?.owner;

/** 多个链接的值不同时，共用的框里填的内容：盖在各自的值上面，框清空后原来的值还在。 */
interface Overlay {
  urls: readonly string[];
  values: Partial<Options>;
}

/** 把属于网站的值写给 `urls`，没有提到的网站不变。 */
function bake(owned: readonly OwnedOptions[], { urls, values }: Overlay): readonly OwnedOptions[] {
  if (Object.keys(values).length === 0) return owned;
  const index = indexOf(owned, new Set(urls));
  const owners = new Set<OwnedOptions>();
  const missing: string[] = [];
  for (const url of urls) {
    const owner = ownerIn(index, url);
    if (owner === undefined) missing.push(url);
    else owners.add(owner);
  }
  return bySite(missing).reduce<readonly OwnedOptions[]>(
    (known, group) => assign(known, "site", group, values),
    owned.map((item) => (owners.has(item) ? { ...item, values: { ...item.values, ...values } } : item)),
  );
}

/** 链接不在了、暂时不用的值，写在面板上告诉用户。 */
interface Idle extends Pick<OwnedOptions, "scope" | "urls" | "ranged"> {
  text: string;
}

export interface ScopedOptions {
  /** 面板上显示的值：一个链接时是它实际用的，多个时是全部链接都用的。 */
  readonly options: Accessor<Options>;
  optionsOf(url: string): Options;
  /** 一个链接时改它实际用的值；多个时发给全部，清空后各网站恢复原来的值。 */
  setOptions(change: Partial<Options>): void;
  addCommands(commands: readonly LinkCommand[]): void;
  /** 只用于部分链接的选项，每行一句；只有一个链接时为空。 */
  readonly limits: Accessor<readonly string[]>;
  readonly notices: Accessor<readonly string[]>;
  clear(): void;
  snapshot(): { options: Options; owned: readonly OwnedOptions[] };
}

/** 组件体内调用。`initial.options` 里属于网站或链接的值归打开时的那些链接。 */
export function useScopedOptions(
  initial: { options?: Partial<Options>; owned?: readonly OwnedOptions[] },
  links: Accessor<readonly { readonly url: string }[]>,
): ScopedOptions {
  const LOOSE_KEYS = [...SITE_KEYS, "checksum"] as const;
  const given = initial.options ?? {};
  const common = signal<Options>({ ...DEFAULT_OPTIONS, ...without(given, LOOSE_KEYS) });
  /** 链接不在了也留着，链接回来时接着用；只在内存里，随面板关闭清除。 */
  const owned = signal<readonly OwnedOptions[]>(initial.owned ?? []);
  const overlay = signal<Overlay | null>(null);
  const effective = computed<readonly OwnedOptions[]>(() => {
    const over = overlay();
    return over === null ? owned() : bake(owned(), over);
  });
  /** 还没有链接时填好的值，归最先出现的链接。 */
  const loose = signal<Partial<Options>>(pick(given, LOOSE_KEYS));
  const idle = signal<readonly Idle[]>([]);
  const urls = computed(() => links().map((link) => link.url));
  /** 之后的改动直接写进各自的值，不再恢复。 */
  const settleOverlay = () => {
    if (untracked(overlay) === null) return;
    owned.set(untracked(effective));
    overlay.set(null);
  };

  const adopt = () => {
    const values = untracked(loose);
    const present = untracked(urls);
    if (present.length === 0 || Object.keys(values).length === 0) return;
    const site = pick(values, SITE_KEYS);
    batch(() => {
      settleOverlay();
      loose.set({});
      if (changesOf(site).length > 0) owned.update((all) => bySite(present).reduce((known, group) => assign(known, "site", group, site), [...all]));
      if (present.length === 1 && values.checksum) owned.update((all) => assign(all, "link", present, { checksum: values.checksum }));
    });
  };
  // 打开时就有的链接当场认领，之后出现的在下一次更新时认领。
  adopt();
  effect(() => {
    urls();
    loose();
    adopt();
  });

  const index = computed(() => indexOf(effective(), new Set(urls())));
  const ownerOf = (url: string): OwnedOptions | undefined => ownerIn(index(), url);
  /** 来源相同的链接得到同一个对象：几千个链接时不逐个合并，提交时也能按对象归并请求。 */
  const merged = computed(() => ({ base: common(), index: index(), known: new Map<OwnedOptions, Map<OwnedOptions | null, Options>>() }));
  const optionsOf = (url: string): Options => {
    const { base, index: found, known } = merged();
    const own = found.link.get(url);
    const owner = ownerOf(url) ?? own;
    if (owner === undefined) return base;
    const variants = known.get(owner) ?? new Map<OwnedOptions | null, Options>();
    known.set(owner, variants);
    const options = variants.get(own ?? null) ?? { ...base, ...owner.values, ...own?.values };
    variants.set(own ?? null, options);
    return options;
  };

  const options = computed<Options>(() => {
    const [first, ...rest] = urls();
    if (first === undefined) return { ...common(), ...loose() };
    if (rest.length === 0 || effective().length === 0) return optionsOf(first);
    const base = common();
    const own = optionsOf(first);
    let shared: (keyof Options)[] = [...SITE_KEYS, "checksum", ...ROUTE_KEYS];
    for (const url of rest) {
      if (shared.length === 0) break;
      const other = optionsOf(url);
      shared = shared.filter((key) => own[key] === other[key]);
    }
    // 代理的两项要一起看，免得拼出一个谁都没有用的代理。
    if (!shared.includes("proxy") || !shared.includes("proxyUrl")) shared = shared.filter((key) => key !== "proxy" && key !== "proxyUrl");
    return { ...base, ...pick(own, shared) };
  });

  /** 多个链接时改属于网站的值。 */
  const setShared = (change: Partial<Options>, present: readonly string[]) => {
    const over = untracked(overlay);
    const covered = over !== null && present.every((url) => over.urls.includes(url));
    const all = untracked(() => present.map(optionsOf));
    const differs = (key: keyof Options) => all.some((item) => item[key] !== all[0]![key]);
    const values: Partial<Options> = covered ? { ...over.values } : {};
    const direct: Partial<Options> = {};
    for (const key of SITE_KEYS) {
      const value = change[key];
      if (value === undefined) continue;
      if (key in values && value === DEFAULT_OPTIONS[key]) {
        delete values[key];
      } else if (key in values || differs(key)) {
        Object.assign(values, { [key]: value });
      } else {
        // 框里显示的就是全部链接的值，清空就是不要了。
        Object.assign(direct, { [key]: value });
      }
    }
    if (!covered) settleOverlay();
    owned.update((known) => bake(known, { urls: present, values: direct }));
    overlay.set(Object.keys(values).length === 0 ? null : { urls: covered ? over.urls : present, values });
  };

  const setOptions = (change: Partial<Options>) => {
    const present = untracked(urls);
    const shown = untracked(options);
    const site = pick(change, SITE_KEYS);
    const route = pick(change, ROUTE_KEYS);
    const [only] = present;
    batch(() => {
      common.update((current) => ({ ...current, ...without(change, [...LOOSE_KEYS, ...ROUTE_KEYS]) }));
      if (only === undefined) {
        loose.update((current) => ({ ...current, ...pick(change, LOOSE_KEYS) }));
        common.update((current) => ({ ...current, ...route }));
        return;
      }
      if (present.length === 1) {
        const own = untracked(() => index().link.get(only)?.values) ?? {};
        const owner = untracked(() => ownerOf(only));
        settleOverlay();
        if (Object.keys(site).length > 0) {
          owned.update((all) =>
            owner === undefined
              ? assign(all, "site", [only], site)
              : all.map((item) => (item === owner ? { ...item, urls: [...new Set([...item.urls, only])], values: { ...item.values, ...site } } : item)),
          );
        }
        // 按编号范围认出来的链接单独登记后，要带上命令原来的值。
        if (change.checksum !== undefined) owned.update((all) => assign(all, "link", [only], { ...own, checksum: change.checksum }));
        const takes = ("insecure" in route && "insecure" in own) || ("proxy" in own && ("proxy" in route || "proxyUrl" in route));
        if (takes) owned.update((all) => assign(all, "link", [only], { ...own, ...route }));
        else common.update((current) => ({ ...current, ...route }));
        return;
      }
      if (Object.keys(site).length > 0) setShared(site, present);
      if (Object.keys(route).length === 0) return;
      const linked = untracked(() => new Set(present.map((url) => index().link.get(url))));
      const proxy = "proxy" in route || "proxyUrl" in route;
      const replaced: (keyof Options)[] = [...(proxy ? (["proxy", "proxyUrl"] as const) : []), ...("insecure" in route ? (["insecure"] as const) : [])];
      common.update((current) => ({ ...current, ...pick(shown, replaced), ...route }));
      owned.update((all) =>
        all.map((item) => (item.scope === "link" && linked.has(item) ? { ...item, values: without(item.values, replaced) } : item)),
      );
    });
  };

  const addCommands = (commands: readonly LinkCommand[]) => {
    if (commands.length === 0) return;
    settleOverlay();
    owned.update((all) =>
      commands.reduce((known, command) => {
        const { site, link } = commandValues(command.request);
        return assign(
          bySite(command.urls).reduce((next, group) => assign(next, "site", group, site, command.ranged), known),
          "link",
          command.urls,
          link,
          command.ranged,
        );
      }, [...all]),
    );
  };

  const presentSites = computed(() => new Set(urls().map(siteKey)));
  /** 链接还在；属于网站的，同一网站还有别的链接也算。 */
  const inUse = (item: Pick<OwnedOptions, "scope" | "urls" | "ranged">): boolean => {
    if (item.scope === "site") return presentSites().has(siteKey(item.urls[0]!));
    const { present } = index();
    return item.urls.some((url) => present.has(url)) || rangesOf(item).some((series) => urls().some((url) => isInSeries(series, url)));
  };
  const reportIdle = () =>
    idle.set(
      untracked(effective).flatMap((item) => {
        const { scope, urls: mine, ranged, values } = item;
        const ids = changesOf(values);
        if (ids.length === 0 || untracked(() => inUse(item))) return [];
        return [{ scope, urls: mine, ranged, text: t("appNewOptionsDropped", { names: optionNames(ids), site: siteName(mine[0]!) }) }];
      }),
    );
  effect(() => {
    urls();
    if (effective().length === 0) return;
    const timer = setTimeout(reportIdle, SETTLE_MS);
    return () => clearTimeout(timer);
  });

  const limits = computed<readonly string[]>(() => {
    const present = urls();
    if (present.length <= 1 || effective().length === 0) return [];
    const shown = new Set(changedOptions(options(), false));
    /** 说法 → 用到的网站。 */
    const found = new Map<string, Set<string>>();
    const add = (text: string, url: string) => {
      const sites = found.get(text);
      if (sites === undefined) found.set(text, new Set([siteName(url)]));
      else sites.add(siteName(url));
    };
    for (const url of present) {
      const { headers = "", ...site } = ownerOf(url)?.values ?? {};
      const ids = changesOf({ headers, ...site, ...index().link.get(url)?.values }).filter((id) => !shown.has(id));
      const isLogin = (id: OptionId) => id === "cookies" || id === "auth" || (id === "headers" && hasLoginHeader(headers));
      if (ids.some(isLogin)) add("", url);
      const others = ids.filter((id) => !isLogin(id));
      if (others.length > 0) add(optionNames(others), url);
    }
    return [...found].map(([names, sites]) => {
      const listed = [...sites].slice(0, MAX_SITES).join(t("appListSeparator"));
      const text = sites.size > MAX_SITES ? t("appNewSitesMore", { sites: listed, n: sites.size }) : listed;
      return names === "" ? t("appNewLoginOnly", { sites: text }) : t("appNewOptionOnly", { names, sites: text });
    });
  });

  return {
    options,
    optionsOf,
    setOptions,
    addCommands,
    limits,
    // 链接回来了就不再提。
    notices: () => [...new Set(idle().flatMap((item) => (inUse(item) ? [] : [item.text])))],
    clear() {
      batch(() => {
        common.set(DEFAULT_OPTIONS);
        owned.set([]);
        overlay.set(null);
        loose.set({});
        idle.set([]);
      });
    },
    snapshot: () =>
      untracked(() => {
        const { present, link } = index();
        // 只带走现在的链接用到的；为别的链接留着的不能进草稿。
        const used = new Set([...present].flatMap((url) => [ownerOf(url), link.get(url)]));
        return { options: { ...common(), ...loose() }, owned: effective().filter((item) => used.has(item)) };
      }),
  };
}
