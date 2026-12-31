// 主机上受管组件（FFmpeg / yt-dlp）的版本列表、安装与卸载。按主机会话各存一份：离开页面再回来，
// 安装中的仍在转；进度来自主机推送的引擎事件。
import { cleanup, effect, signal, untracked } from "nsh";
import { onHost, type WireItem } from "../../../bridge";
import { t } from "../../../i18n";
import type { ComponentKind } from "../../../shared/protocol";
import { type PageHost, toast } from "../../../shell";
import { session } from "../../../store";
import type { HostSession } from "../../../store/hostSession";
import { pluginFailureText } from "../manage/errors";
import { COMPONENT_TITLES } from "./Missing";

export interface VersionList {
  loading: boolean;
  error: string | null;
  list: readonly string[];
}

export interface InstallProgress {
  downloaded: number;
  /** 0 = 总大小未知。 */
  total: number;
}

export class ManagedComponent {
  readonly versions = signal<VersionList | null>(null);
  readonly selected = signal<string | null>(null);
  readonly installing = signal<InstallProgress | null>(null);
  readonly uninstalling = signal(false);
  readonly error = signal<string | null>(null);

  private readonly kind: ComponentKind;
  private readonly host: PageHost;
  private readonly watch: () => () => void;
  /** 本机发起的安装还没返回；别的客户端发起的，由结果事件结束进度。 */
  private own = false;
  /** 主机随结果推送的失败说明；RPC 错误只有错误码。 */
  private reported = "";

  constructor(kind: ComponentKind, host: PageHost, watch: () => () => void) {
    this.kind = kind;
    this.host = host;
    this.watch = watch;
  }

  progress(downloaded: number, total: number): void {
    this.installing.set({ downloaded, total });
  }

  result(ok: boolean, message: string): void {
    this.reported = ok ? "" : message;
    if (!this.own) this.installing.set(null);
  }

  /** 没在听的时候可能错过结果：别的客户端的进度先清掉，还在装的下一条进度会带回来。 */
  resume(): void {
    if (!this.own) this.installing.set(null);
  }

  async fetchVersions(): Promise<void> {
    if (untracked(this.versions)?.loading) return;
    this.versions.set({ loading: true, error: null, list: untracked(this.versions)?.list ?? [] });
    try {
      const { versions, latestStable } = await this.host.rpc.daemon.component.listVersions({ component: this.kind });
      this.versions.set({ loading: false, error: null, list: versions });
      const chosen = untracked(this.selected);
      if (chosen === null || !versions.includes(chosen)) this.selected.set(latestStable || (versions[0] ?? null));
    } catch (error) {
      const reason = untracked(() => pluginFailureText(error, this.host.name()));
      this.versions.set({ loading: false, error: reason, list: untracked(this.versions)?.list ?? [] });
    }
  }

  async install(): Promise<void> {
    if (untracked(this.installing) !== null || untracked(this.uninstalling)) return;
    const { host, kind } = this;
    const where = untracked(() => host.name());
    this.own = true;
    this.reported = "";
    this.error.set(null);
    this.installing.set({ downloaded: 0, total: 0 });
    const stop = this.watch();
    try {
      await host.rpc.daemon.component.install({ component: kind, version: untracked(this.selected) });
      toast.show({ text: t("appPluginInstalledOn", { name: t(COMPONENT_TITLES[kind]), host: where }), tone: "success" });
    } catch (error) {
      const reason = this.reported || untracked(() => pluginFailureText(error, where));
      const message = t("componentsInstallFailed", { message: reason });
      this.error.set(message);
      toast.show({ text: message, tone: "error" });
    } finally {
      stop();
      this.own = false;
      this.installing.set(null);
    }
  }

  async uninstall(): Promise<void> {
    if (untracked(this.installing) !== null || untracked(this.uninstalling)) return;
    this.uninstalling.set(true);
    this.error.set(null);
    try {
      await this.host.rpc.daemon.component.uninstall({ component: this.kind });
    } catch (error) {
      const reason = untracked(() => pluginFailureText(error, this.host.name()));
      this.error.set(t("componentsUninstallFailed", { message: reason }));
    } finally {
      this.uninstalling.set(false);
    }
  }
}

export interface HostComponents {
  readonly ffmpeg: ManagedComponent;
  readonly ytdlp: ManagedComponent;
  /** 在组件里调用：连着主机时收进度与结果事件，随组件停止。 */
  follow(): void;
}

const stores = new WeakMap<PageHost["data"], HostComponents>();

/** 应用里是否知道那台主机正在装这个组件；只读已有的状态，不为它新建一份。在绑定里读取。 */
export const isInstalling = (data: PageHost["data"], kind: ComponentKind): boolean =>
  (stores.get(data)?.[kind].installing() ?? null) !== null;

export function componentsOf(host: PageHost): HostComponents {
  const known = stores.get(host.data);
  if (known !== undefined) return known;
  const owner: HostSession = untracked(() => session.current());
  const watch = () =>
    onHost("wire", ({ sessionId, batch }) => {
      // 每批都会到这里，不含组件事件的不解析。
      if (owner.data !== host.data || sessionId !== untracked(owner.sessionId) || !batch.includes('"component')) return;
      for (const item of JSON.parse(batch) as WireItem[]) {
        if (item.t !== "event" || item.event.type !== "daemon" || item.event.data.type !== "engine") continue;
        const message = item.event.data.data;
        if (message.type === "componentProgress" && (message.component === "ffmpeg" || message.component === "ytdlp")) {
          store[message.component].progress(message.downloadedBytes, message.totalBytes);
        } else if (message.type === "componentResult" && (message.component === "ffmpeg" || message.component === "ytdlp")) {
          store[message.component].result(message.ok, message.message);
        }
      }
    });
  const store: HostComponents = {
    ffmpeg: new ManagedComponent("ffmpeg", host, watch),
    ytdlp: new ManagedComponent("ytdlp", host, watch),
    follow: () =>
      effect(() => {
        if (host.data.readonly()) return;
        untracked(() => {
          store.ffmpeg.resume();
          store.ytdlp.resume();
        });
        cleanup(watch());
      }),
  };
  stores.set(host.data, store);
  return store;
}