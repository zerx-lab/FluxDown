// 主机名册：本机在首位，其后是已保存的主机。每台主机最近一次连不上的原因记在它自己名下。
import { signal, untracked } from "nsh";
import type { Bridge, BridgeError, HostCalls, SavedHost } from "../bridge";
import { LOCAL_HOST_ID } from "../bridge";
import { t } from "../i18n";
import { reportSaveFailure } from "./saveFailure";

/** 本机的 `endpoint` 为空串。 */
export type HostEntry = SavedHost;

export interface HostsOptions {
  currentId(): string;
  /** 地址或密钥变了：已打开的会话还拿着旧的，要重新打开。 */
  onCredentials(hostId: string): void;
}

export class Hosts {
  private readonly source: Bridge;
  private readonly options: HostsOptions;
  /** 不含本机；还没取到时为 `null`。 */
  private readonly saved = signal<readonly SavedHost[] | null>(null);
  private readonly failures = signal<ReadonlyMap<string, BridgeError>>(new Map());
  private readonly removals: ((hostId: string) => void)[] = [];

  constructor(source: Bridge, options: HostsOptions) {
    this.source = source;
    this.options = options;
    source.on("hosts.changed", ({ hosts }) => this.saved.set(hosts));
  }

  /** 取名册，返回上次使用的主机；失败以 `BridgeError` 拒绝。 */
  async load(): Promise<string> {
    const { hosts, currentId } = await this.source.native.hosts.list();
    this.saved.set(hosts);
    return currentId;
  }

  /** 名册已取到；在此之前只有本机一项。 */
  loaded(): boolean {
    return this.saved() !== null;
  }

  list(): readonly HostEntry[] {
    return [this.local(), ...(this.saved() ?? [])];
  }

  get(hostId: string): HostEntry | undefined {
    return hostId === LOCAL_HOST_ID ? this.local() : this.saved()?.find((host) => host.id === hostId);
  }

  current(): HostEntry {
    return this.get(this.options.currentId()) ?? this.local();
  }

  /** 主机已不在名册里时为空串。 */
  name(hostId: string): string {
    return this.get(hostId)?.name ?? "";
  }

  /** 最近一次连不上的原因；连上后清除。 */
  failure(hostId: string): BridgeError | null {
    return this.failures().get(hostId) ?? null;
  }

  setFailure(hostId: string, error: BridgeError | null): void {
    const failures = new Map(untracked(() => this.failures()));
    if (error !== null) failures.set(hostId, error);
    else if (!failures.delete(hostId)) return;
    this.failures.set(failures);
  }

  /** 先真实连接、成功才保存；失败以 `BridgeError` 拒绝。同一设备重新配对时原位更新。 */
  async add(host: HostCalls["hosts.add"]["args"]): Promise<HostEntry> {
    const { host: added } = await this.source.native.hosts.add(host);
    this.store(added);
    this.credentialsChanged(added.id);
    return added;
  }

  /** 改名称、地址或密钥；不要求主机在线。 */
  async update(change: HostCalls["hosts.update"]["args"]): Promise<HostEntry> {
    const { host } = await this.source.native.hosts.update(change);
    this.store(host);
    if (change.endpoint !== undefined || change.accessKey !== undefined) this.credentialsChanged(host.id);
    return host;
  }

  /** 移除当前主机后自动回到本机。 */
  async remove(hostId: string): Promise<void> {
    await this.source.native.hosts.remove({ id: hostId });
    this.setFailure(hostId, null);
    this.saved.set((untracked(() => this.saved()) ?? []).filter((host) => host.id !== hostId));
    for (const listener of this.removals) listener(hostId);
  }

  /** 主机移除之后调用，供各域清理这台设备上归它的数据。 */
  onRemoved(listener: (hostId: string) => void): void {
    this.removals.push(listener);
  }

  /** 记住当前主机：下次启动直接打开，通知与后台下载也跟着它。 */
  async remember(hostId: string): Promise<void> {
    try {
      await this.source.native.hosts.setCurrent({ id: hostId });
    } catch (error) {
      reportSaveFailure(error);
    }
  }

  private local(): HostEntry {
    return { id: LOCAL_HOST_ID, name: t("mobileHostLocalName"), endpoint: "", linkFingerprint: null };
  }

  private credentialsChanged(hostId: string): void {
    this.setFailure(hostId, null);
    this.options.onCredentials(hostId);
  }

  private store(host: SavedHost): void {
    const hosts = untracked(() => this.saved()) ?? [];
    const known = hosts.some((item) => item.id === host.id);
    this.saved.set(known ? hosts.map((item) => (item.id === host.id ? host : item)) : [...hosts, host]);
  }
}
