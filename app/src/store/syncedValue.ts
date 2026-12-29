// 本机与当前主机各存一份的值。界面读本机那份，启动时不用等主机；主机存过的以主机为准。
// 用户的改动先在本机生效，再交给主机：
// - 主机拒绝：退回改动之前的值，不自动重发；原因留在 `settings.error`。
// - 没有等到答复（断线、超时）：本机保留，重新连上后主机那边没有变过才补发。
import { batch, effect, untracked } from "nsh";
import { LOCAL_HOST_ID } from "../bridge";
import type { JsonValue, ServiceHello } from "../shared/protocol";
import { RpcError } from "../shared/reducer";
import type { HostSession } from "./hostSession";
import { sameData } from "./sameData";
import type { Sessions } from "./session";
import { preferenceDefault } from "./settingsCatalog";

export interface SyncedSpec<T> {
  /** 没有改过时的值。 */
  initial: T;
  /** 本机此刻的值。 */
  local(): T;
  /** 存进本机，立即生效。 */
  save(value: T): void;
  /** 写到主机的键值。 */
  encode(value: T): Record<string, JsonValue>;
  /** `stored` 给出主机上一个键的值，没有存过时为 `null`。不认识的返回 `null`，本机保持原样。 */
  decode(stored: (key: string) => JsonValue): T | null;
}

/** 主机还没有接受的改动。 */
interface Pending<T> {
  host: HostSession;
  /** 交给主机时的连接，换了连接才补发；断线时改的为 `null`。 */
  link: ServiceHello | null;
  /** 改动之前本机的值。 */
  before: T;
  /** 主机上可以覆盖的值：改动之前的，加上交给过它、结果不明的。都不是说明别处改过。 */
  known: readonly (T | null)[];
  sending: boolean;
}

export class SyncedValue<T> {
  private readonly sessions: Sessions;
  private readonly spec: SyncedSpec<T>;
  private pending: Pending<T> | null = null;
  /** 最近一次对过的连接与主机当时的值，不含还没有结果的改动。 */
  private link: ServiceHello | null = null;
  private seen: T | null = null;

  constructor(sessions: Sessions, spec: SyncedSpec<T>) {
    this.sessions = sessions;
    this.spec = spec;
    effect(() => this.follow());
  }

  /** 用户改了值。 */
  set(value: T): void {
    untracked(() => {
      const host = this.sessions.current();
      const earlier = this.pending?.host === host ? this.pending : null;
      const before = earlier?.before ?? this.spec.local();
      const known = earlier?.known ?? [this.seen];
      this.spec.save(value);
      if (host.data.readonly()) this.pending = { host, link: null, before, known, sending: false };
      else this.send(host, value, before, known);
    });
  }

  /** 主机的值或连接变了。 */
  private follow(): void {
    const host = this.sessions.current();
    if (host.data.readonly()) return;
    const link = host.data.hello();
    const theirs = this.read(host);
    untracked(() => this.reconcile(host, link, theirs));
  }

  private reconcile(host: HostSession, link: ServiceHello | null, theirs: T | null): void {
    const pending = this.pending?.host === host ? this.pending : null;
    if (pending?.sending) return;
    const arrived = this.link !== link;
    this.link = link;
    this.seen = theirs;
    const mine = this.spec.local();
    // 主机还停在能覆盖的旧值上：没收到这次改动。已经是新值就算存好了，之后别处再改以主机为准。
    if (pending !== null && !sameData(theirs, mine) && pending.known.some((value) => sameData(value, theirs))) {
      if (pending.link !== link) this.send(host, mine, pending.before, pending.known);
      return;
    }
    this.pending = null;
    if (theirs !== null) {
      this.adopt(theirs);
      return;
    }
    // 旧版本只存在本机：内嵌主机还没有时，把调过的值补上去。每次连接只补一次，被拒绝也不反复发。
    if (arrived && host.hostId === LOCAL_HOST_ID && !sameData(mine, this.spec.initial)) {
      this.send(host, mine, mine, [null]);
    }
  }

  private send(host: HostSession, value: T, before: T, known: readonly (T | null)[]): void {
    const pending: Pending<T> = { host, link: host.data.hello(), before, known: [...known, value], sending: true };
    this.pending = pending;
    void push(host, this.spec.encode(value)).then((reason) => this.settle(pending, reason));
  }

  private settle(pending: Pending<T>, reason: Error | null): void {
    // 期间又改过，或者换了主机。
    if (this.pending !== pending) return;
    pending.sending = false;
    if (!isUnanswered(reason)) {
      this.pending = null;
      if (reason !== null) this.adopt(pending.before);
    }
    this.follow();
  }

  private adopt(value: T): void {
    if (!sameData(value, this.spec.local())) this.spec.save(value);
  }

  /** 还没有被主机确认的改动也算数，否则刚改的值会被旧值盖回去。 */
  private read({ data, settings }: HostSession): T | null {
    const values = data.agentField("preferences")?.values ?? {};
    return this.spec.decode((key) => {
      const value = settings.value(key);
      // 没有存过时 `settings.value` 给出默认值，不能当成主机的选择。
      return key in values || value !== preferenceDefault(key) ? value : null;
    });
  }
}

/** 几个键一起生效：方案与自定义色分开生效会先显示成旧的自定义色。返回没有存进去的原因。 */
async function push(host: HostSession, values: Record<string, JsonValue>): Promise<Error | null> {
  const keys = Object.keys(values);
  await Promise.all(batch(() => keys.map((key) => host.settings.set(key, values[key]))));
  return keys.map((key) => host.settings.error(key)).find((error) => error !== null) ?? null;
}

/** 断线或超时：不知道主机收到没有，不算它拒绝。 */
const isUnanswered = (reason: Error | null): boolean =>
  reason instanceof RpcError && (reason.is("unavailable") || reason.is("timeout"));
