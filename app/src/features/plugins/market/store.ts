// 一台主机上的插件市场：目录、专属插件、收藏与安装中的状态。按主机会话各存一份：离开页面再回来，
// 安装中的仍在转、失败原因仍在项上；换主机后是另一份，结果不会写到新主机的页面上。
import { type Accessor, batch, cleanup, effect, signal, untracked } from "nsh";
import { BridgeError } from "../../../bridge";
import { toRpcError } from "../../../bridge/error";
import { language, t } from "../../../i18n";
import {
  availableUpdate,
  beginPrivateLoad,
  type ConsentSet,
  failedPrivateLoad,
  hostsToConfirm,
  INITIAL_PRIVATE_CATALOG,
  installedVersionYanked,
  isPrivateEntry,
  latestPerPlugin,
  localizedMarketEntry,
  marketNeedsLoad,
  type MarketLoadState,
  permissionsToConfirm,
  postInstallConsent,
  type PrivateCatalogState,
  replacesLocalPlugin,
} from "../../../shared/plugins";
import type { InstalledPlugin, MarketEntryDto, PluginDto } from "../../../shared/protocol";
import { RpcError } from "../../../shared/reducer";
import { type PageHost, router, toast } from "../../../shell";
import { session } from "../../../store";
import { phoneConflictNotice } from "../manage/actions";
import { pluginFailureText } from "../manage/errors";
import { findPlugin, pageScriptSites, pluginName } from "../manage/state";

export interface CatalogState {
  loading: boolean;
  /** 成功取到过一次：没取到过时空目录不算「暂无插件」。 */
  loaded: boolean;
  error: string | null;
  /** 全部版本条目（含撤回历史）。 */
  entries: readonly MarketEntryDto[];
}

export interface Favorites {
  counts: Readonly<Record<string, number>>;
  mine: readonly string[];
  failed: boolean;
}

/** 装好之后还要让用户知道的事。 */
export interface InstallOutcome {
  /** 主机上缺的外部组件（`ffmpeg` / `ytdlp`）。 */
  missing: readonly string[];
  /** 与别的插件重叠时的说明。 */
  notice: string | null;
}

const NO_FAVORITES: Favorites = { counts: {}, mine: [], failed: false };

/** 名称与说明按界面语言取。名称为空时用标识。 */
export function displayEntry(entry: MarketEntryDto): { name: string; description: string } {
  const local = localizedMarketEntry(entry, language());
  return { name: pluginName({ name: local.name, identity: entry.pluginId }), description: local.description };
}

/** 这次安装要不要再问一次：有用户还没同意的权限或网站，或会换掉本机同名的插件。 */
export const needsConsent = (entry: MarketEntryDto, installed: PluginDto | undefined): boolean =>
  permissionsToConfirm(entry, installed).length > 0 ||
  hostsToConfirm(entry, installed).length > 0 ||
  replacesLocalPlugin(entry, installed);

const errorReason = (error: unknown) => {
  const failure = error instanceof BridgeError ? toRpcError(error, "") : error;
  return failure instanceof RpcError ? failure.reason : undefined;
};

/** 断线与超时：连上后自动再拉一次。 */
const isTransport = (error: unknown): boolean => {
  const code = error instanceof BridgeError ? error.code : error instanceof RpcError ? error.appCode : undefined;
  return code === "unavailable" || code === "timeout";
};

export class HostMarket {
  readonly catalog = signal<CatalogState>({ loading: false, loaded: false, error: null, entries: [] });
  readonly privates = signal<PrivateCatalogState>(INITIAL_PRIVATE_CATALOG);
  readonly favorites = signal<Favorites>(NO_FAVORITES);
  readonly favoriting = signal<ReadonlySet<string>>(new Set());
  private readonly busy = signal<ReadonlySet<string>>(new Set());
  private readonly failures = signal<ReadonlyMap<string, string>>(new Map());
  private readonly results = signal<ReadonlyMap<string, InstallOutcome>>(new Map());

  private readonly host: PageHost;
  private loadState: MarketLoadState = { requested: false, retryOnReconnect: false, failed: false, loadedAt: null };
  private loading: Promise<void> | null = null;
  private privateRequested = false;
  /** 只采纳最后一次专属目录的应答。 */
  private privateGeneration = 0;
  private signedInSeen: boolean | null = null;

  constructor(host: PageHost) {
    this.host = host;
  }

  signedIn(): boolean {
    const account = this.host.data.agentField("session");
    return account !== null && account !== undefined;
  }

  installing(): ReadonlySet<string> {
    return this.busy();
  }

  failure(identity: string): string | null {
    return this.failures().get(identity) ?? null;
  }

  outcome(identity: string): InstallOutcome | undefined {
    return this.results().get(identity);
  }

  /** 安装过、还有话要说的插件。 */
  outcomes(): ReadonlyMap<string, InstallOutcome> {
    return this.results();
  }

  /** 可装的公开条目，每个插件一条。 */
  publicEntry(pluginId: string): MarketEntryDto | undefined {
    return latestPerPlugin(this.catalog().entries).find((entry) => entry.pluginId === pluginId);
  }

  privateEntry(pluginId: string): MarketEntryDto | undefined {
    return latestPerPlugin(this.privates().entries).find((entry) => entry.pluginId === pluginId);
  }

  updateFor(plugin: PluginDto): MarketEntryDto | undefined {
    return availableUpdate(
      plugin,
      this.publicEntry(plugin.identity),
      this.privateEntry(plugin.identity),
      this.host.data.hello()?.serviceVersion ?? "",
    );
  }

  yankedFor(plugin: PluginDto): string | null {
    const entries = plugin.source === "private" ? this.privates().entries : this.catalog().entries;
    return installedVersionYanked(entries, plugin);
  }

  authorOf(identity: string): string {
    return (this.publicEntry(identity) ?? this.privateEntry(identity))?.author ?? "";
  }

  /** 组件体内调用：页面看得见且连着时按需拉目录，登录状态变了重新取收藏与专属插件。 */
  follow(active: Accessor<boolean>): void {
    effect(() => {
      const signedIn = this.signedIn();
      untracked(() => this.signedInChanged(signedIn));
    });
    effect(() => {
      if (!active() || this.host.data.readonly()) return;
      untracked(() => this.ensure());
    });
  }

  /** 公开目录与专属目录一起重拉。 */
  refresh(): void {
    void this.loadCatalog();
    if (this.privateRequested) void this.loadPrivate(false);
  }

  retryPrivate(): void {
    void this.loadPrivate(true);
  }

  /** 正写着某个插件安装失败原因的地方。 */
  private readonly reasonPlaces = new Set<{ pluginId: Accessor<string>; visible: Accessor<boolean> }>();

  /** 组件体内调用：这里写着该插件的失败原因，看得见时失败不另弹提示。 */
  showsFailure(pluginId: Accessor<string>, visible: Accessor<boolean>): void {
    const place = { pluginId, visible };
    this.reasonPlaces.add(place);
    cleanup(() => this.reasonPlaces.delete(place));
  }

  /** 返回是否成功；原因由发起的那一行写。 */
  async toggleFavorite(pluginId: string): Promise<boolean> {
    if (untracked(this.favoriting).has(pluginId)) return true;
    const favorited = !untracked(this.favorites).mine.includes(pluginId);
    this.favoriting.set(new Set(untracked(this.favoriting)).add(pluginId));
    try {
      const result = await this.host.rpc.agent.pluginFavorite.set({ pluginId, favorited });
      const now = untracked(this.favorites);
      const rest = now.mine.filter((id) => id !== pluginId);
      this.favorites.set({
        ...now,
        mine: result.favorited ? [pluginId, ...rest] : rest,
        counts: { ...now.counts, [pluginId]: result.count },
      });
      return true;
    } catch {
      return false;
    } finally {
      this.favoriting.set(without(untracked(this.favoriting), pluginId));
    }
  }

  /** 需要再次授权时打开确认面板，否则直接更新。 */
  requestUpdate(entry: MarketEntryDto): void {
    const installed = untracked(() => findPlugin(this.host.data, entry.pluginId));
    if (untracked(() => needsConsent(entry, installed))) {
      router.present({ name: "marketPlugin", pluginId: entry.pluginId, private: isPrivateEntry(entry), step: "confirm" });
    } else {
      void this.install(entry);
    }
  }

  /**
   * 装 `entry`（用户看到并同意过的版本）。同一插件装着时再调什么也不做。
   * 成功为 true；失败的原因留在这个插件上。
   */
  async install(entry: MarketEntryDto): Promise<boolean> {
    const id = entry.pluginId;
    if (untracked(this.busy).has(id)) return false;
    const { host } = this;
    const { name, installed, where } = untracked(() => ({
      name: displayEntry(entry).name,
      installed: findPlugin(host.data, id),
      where: host.name(),
    }));
    const updating = installed !== undefined;
    const confirmed: ConsentSet = {
      permissions: permissionsToConfirm(entry, installed),
      networkHosts: hostsToConfirm(entry, installed),
    };
    const knownSites = new Set(installed === undefined ? [] : pageScriptSites(installed));
    batch(() => {
      this.busy.set(new Set(untracked(this.busy)).add(id));
      this.failures.set(omit(untracked(this.failures), id));
      this.results.set(omit(untracked(this.results), id));
    });
    try {
      const target = { pluginId: id, version: entry.version };
      const result = isPrivateEntry(entry)
        ? await host.rpc.agent.privatePlugin.install(target)
        : await host.rpc.daemon.plugin.marketInstall(target);
      await this.finish(result, confirmed, knownSites);
      toast.show({ text: t(updating ? "appPluginUpdatedOn" : "appPluginInstalledOn", { name, host: where }), tone: "success" });
      return true;
    } catch (error) {
      // 用户同意的版本已经不是最新：重拉目录，下一次按新版本重新确认。
      if (errorReason(error) === "marketVersionChanged") void (isPrivateEntry(entry) ? this.loadPrivate(false) : this.loadCatalog());
      const message = untracked(() =>
        t(updating ? "pluginOpUpdateFailed" : "pluginOpInstallFailed", { message: pluginFailureText(error, where) }),
      );
      this.failures.set(new Map(untracked(this.failures)).set(id, message));
      const written = untracked(() => [...this.reasonPlaces].some((place) => place.pluginId() === id && place.visible()));
      if (!written) toast.show({ text: `${where} · ${name}: ${message}`, tone: "error" });
      return false;
    } finally {
      this.busy.set(without(untracked(this.busy), id));
    }
  }

  /** 装好之后：按用户确认过的内容授权，对不上时请用户看一遍；记下缺的组件与解析重叠。 */
  private async finish(result: InstalledPlugin, confirmed: ConsentSet, knownSites: ReadonlySet<string>): Promise<void> {
    const { rpc } = this.host;
    let plugins: PluginDto[];
    try {
      plugins = await rpc.daemon.plugin.list();
    } catch (error) {
      const reason = untracked(() => pluginFailureText(error, this.host.name()));
      this.note(result.identity, result.missingComponents, t("pluginResolverUrlConflictsCheckFailed", { message: reason }));
      return;
    }
    const plugin = plugins.find((item) => item.identity === result.identity);
    let action = plugin === undefined ? "none" : postInstallConsent(plugin, confirmed);
    // 市场目录不含运行页面脚本的网站，装好才知道：没给用户看过的不代为授权。
    if (action === "grant" && pageScriptSites(plugin!).some((site) => !knownSites.has(site))) action = "dialog";
    if (plugin !== undefined && action === "grant") {
      try {
        await rpc.daemon.plugin.consent({
          identity: plugin.identity,
          permissions: plugin.permissions,
          networkHosts: plugin.networkHosts,
        });
        // 授权后，原来只是可能重叠的会变成真的重叠。
        plugins = await rpc.daemon.plugin.list().catch(() => plugins);
      } catch (error) {
        const reason = untracked(() => pluginFailureText(error, this.host.name()));
        toast.show({ text: t("pluginConsentFailed", { message: reason }), tone: "error" });
        this.askConsent(plugin.identity);
      }
    } else if (plugin !== undefined && action === "dialog") {
      this.askConsent(plugin.identity);
    }
    const defaults = await rpc.daemon.plugin.siteDefaults().catch(() => []);
    this.note(result.identity, result.missingComponents, phoneConflictNotice(plugins, defaults, result.identity));
  }

  private note(identity: string, missing: readonly string[], notice: string | null): void {
    if (missing.length === 0 && notice === null) return;
    this.results.set(new Map(untracked(this.results)).set(identity, { missing, notice }));
  }

  /** 授权面板属于当前主机；装的途中换了主机就不打开。 */
  private askConsent(identity: string): void {
    if (untracked(() => session.current().data) === this.host.data) router.present({ name: "pluginConsent", identity });
  }

  private signedInChanged(signedIn: boolean): void {
    const previous = this.signedInSeen;
    this.signedInSeen = signedIn;
    if (previous === null || previous === signedIn) return;
    if (this.loadState.requested) void this.loadFavorites();
    if (this.privateRequested) void this.loadPrivate(true);
  }

  private ensure(): void {
    if (this.loading === null && marketNeedsLoad(this.loadState, Date.now())) void this.loadCatalog();
    if (!this.privateRequested) void this.loadPrivate(true);
  }

  /** 同一时刻只有一个目录请求。 */
  private loadCatalog(): Promise<void> {
    this.loading ??= this.fetchCatalog().finally(() => {
      this.loading = null;
    });
    return this.loading;
  }

  private async fetchCatalog(): Promise<void> {
    this.loadState = { ...this.loadState, requested: true, retryOnReconnect: false, failed: false };
    this.catalog.set({ ...untracked(this.catalog), loading: true, error: null });
    void this.loadFavorites();
    try {
      const entries = await this.host.rpc.daemon.plugin.marketList();
      this.loadState = { ...this.loadState, loadedAt: Date.now() };
      this.catalog.set({ loading: false, loaded: true, error: null, entries });
    } catch (error) {
      this.loadState = { ...this.loadState, failed: true, retryOnReconnect: isTransport(error) };
      const message = untracked(() => pluginFailureText(error, this.host.name()));
      this.catalog.set({ ...untracked(this.catalog), loading: false, error: message });
    }
  }

  private async loadFavorites(): Promise<void> {
    try {
      const result = await this.host.rpc.agent.pluginFavorite.list();
      this.favorites.set({ counts: result.counts, mine: result.mine, failed: false });
    } catch {
      // 收藏失败不影响市场列表。
      this.favorites.set({ counts: {}, mine: [], failed: true });
    }
  }

  private async loadPrivate(reset: boolean): Promise<void> {
    const generation = ++this.privateGeneration;
    this.privateRequested = true;
    this.privates.set(beginPrivateLoad(untracked(this.privates), reset));
    try {
      const result = await this.host.rpc.agent.privatePlugin.list();
      if (generation !== this.privateGeneration) return;
      this.privates.set({ loading: false, failed: false, signedIn: result.signedIn, entries: result.entries });
    } catch {
      if (generation !== this.privateGeneration) return;
      this.privates.set(failedPrivateLoad(untracked(this.privates)));
    }
  }
}

function without(set: ReadonlySet<string>, value: string): ReadonlySet<string> {
  const next = new Set(set);
  next.delete(value);
  return next;
}

function omit<V>(map: ReadonlyMap<string, V>, key: string): ReadonlyMap<string, V> {
  if (!map.has(key)) return map;
  const next = new Map(map);
  next.delete(key);
  return next;
}

const markets = new WeakMap<PageHost["data"], HostMarket>();

export function marketOf(host: PageHost): HostMarket {
  let market = markets.get(host.data);
  if (market === undefined) {
    market = new HostMarket(host);
    markets.set(host.data, market);
  }
  return market;
}