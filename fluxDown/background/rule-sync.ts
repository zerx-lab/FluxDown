/**
 * 规则同步的纯逻辑：应答应用（校验 / 回滚 / plugin epoch）、单飞互斥与结论归类。
 *
 * 不依赖 `browser.*` 与 host：存储、NMH、设置、定时器都经 {@link RuleSyncDeps} 注入，
 * rules-store.ts 负责接线，本模块可直接用假依赖测试。
 */
import { applyReply } from "@/rules/apply";
import { effectiveOfficialPack } from "@/rules/engine";
import type { SniffRulesHave, SniffRulesOptions, SniffRulesReply } from "./host";
import type {
  HostSyncStatus,
  RuleSyncOutcome,
  RuleSyncProblem,
  RuleSyncResult,
  RuleSyncStatus,
  StoredRulePacks,
  StoredSyncMeta,
} from "./protocol";

/** 手动 = 用户点「立即同步」（强制桌面端拉取并等待）；自动 = 定时 / 启动 / 插件规则变化；followup = 自动同步后的补查。 */
export type RuleSyncTrigger = "manual" | "auto" | "followup";

/** 桌面端仍在后台拉取时，补查一次的等待时间。 */
export const FOLLOW_UP_DELAY_MS = 10_000;
/** 应答因体积被拆分时最多连续补取的轮数（官方 / 社区 / 吊销 / plugin 各一轮足够）。 */
const MAX_ROUNDS = 4;
/** 启动同步：最近一次成功同步距今不足此时长且已有远程包则跳过。 */
export const STARTUP_SYNC_MIN_AGE_MS = 60 * 60 * 1000;

export interface RuleSyncDeps {
  remoteEnabled(): Promise<boolean>;
  capabilities(force: boolean): Promise<{ protocol: 1 | 2 }>;
  loadPacks(): Promise<StoredRulePacks>;
  savePacks(packs: StoredRulePacks): Promise<void>;
  loadMeta(): Promise<StoredSyncMeta>;
  saveMeta(meta: StoredSyncMeta): Promise<void>;
  fetch(have: SniffRulesHave, options: SniffRulesOptions): Promise<SniffRulesReply | null>;
  status(): Promise<RuleSyncStatus>;
  now(): number;
  /** 延迟执行一次补查。 */
  later(run: () => void, delayMs: number): void;
}

export function haveOf(stored: StoredRulePacks): SniffRulesHave {
  return {
    official: effectiveOfficialPack(stored.official).sequence,
    community: stored.community?.sequence,
    plugin: stored.plugin?.sequence,
    pluginEpoch: stored.pluginEpoch,
    revocations: stored.revocations?.sequence,
  };
}

/** 启动同步是否可以跳过：近期同步过且本地已有远程包（否则新装 / 清空后要尽快取到）。 */
export function canSkipStartupSync(meta: StoredSyncMeta, stored: StoredRulePacks, now: number): boolean {
  const age = meta.lastSyncAt === undefined ? Number.POSITIVE_INFINITY : now - meta.lastSyncAt;
  const hasRemote = stored.official !== undefined || stored.community !== undefined || stored.revocations !== undefined;
  return age >= 0 && age < STARTUP_SYNC_MIN_AGE_MS && hasRemote;
}

export function normalizeHostStatus(raw: Partial<HostSyncStatus> | null | undefined): HostSyncStatus | null {
  if (!raw || typeof raw !== "object") return null;
  return {
    lastFetchUnix: typeof raw.lastFetchUnix === "number" ? raw.lastFetchUnix : null,
    lastAttemptUnix: typeof raw.lastAttemptUnix === "number" ? raw.lastAttemptUnix : null,
    lastError: typeof raw.lastError === "string" ? raw.lastError : null,
    errors: raw.errors && typeof raw.errors === "object" ? raw.errors : {},
    refreshing: raw.refreshing === true,
  };
}

function outcomeOf(remote: boolean, problems: RuleSyncProblem[], host: HostSyncStatus | null): RuleSyncOutcome {
  if (problems.length > 0) return "partial";
  if (!remote) return "disabled";
  if (host?.lastError) return "fetch-failed";
  return "ok";
}

export interface RuleSync {
  /** 同步一次；同一时刻只有一个在跑（见 {@link createRuleSync}）。默认手动。 */
  sync(trigger?: RuleSyncTrigger): Promise<RuleSyncResult>;
}

/**
 * 创建同步协调器。
 * - 单飞：任意时刻至多一个同步在跑；自动 / 补查遇到进行中的同步直接共用其结果。
 * - 手动同步遇到进行中的非手动同步：等它结束后再强制跑一轮（不能搭载在一次没有 force 的同步上）。
 */
export function createRuleSync(deps: RuleSyncDeps): RuleSync {
  let current: { manual: boolean; promise: Promise<RuleSyncResult> } | null = null;
  let queuedManual: Promise<RuleSyncResult> | null = null;
  let followUpScheduled = false;

  async function finish(
    meta: StoredSyncMeta,
    patch: Partial<StoredSyncMeta>,
    outcome: RuleSyncOutcome,
  ): Promise<RuleSyncResult> {
    await deps.saveMeta({ ...meta, ...patch, lastAttemptAt: deps.now(), lastOutcome: outcome });
    return { outcome, status: await deps.status() };
  }

  async function run(trigger: RuleSyncTrigger): Promise<RuleSyncResult> {
    const manual = trigger === "manual";
    const remote = await deps.remoteEnabled();
    const caps = await deps.capabilities(manual);
    const meta = await deps.loadMeta();
    if (caps.protocol !== 2) return finish(meta, { problems: [] }, "offline");

    let stored = await deps.loadPacks();
    let packsChanged = false;
    let answered = false;
    let host: HostSyncStatus | null = null;
    const problems: RuleSyncProblem[] = [];
    for (let round = 0; round < MAX_ROUNDS; round++) {
      const reply = await deps.fetch(haveOf(stored), {
        force: manual && remote && round === 0,
        pluginOnly: !remote,
      });
      if (!reply) break;
      answered = true;
      const applied = applyReply(stored, reply, remote);
      stored = applied.next;
      problems.push(...applied.problems);
      if (applied.changed) packsChanged = true;
      if (remote && reply.status) host = normalizeHostStatus(reply.status);
      // 只有本轮有进展才继续补取被推迟的文档，避免死循环。
      if (!reply.deferred?.length || !applied.changed) break;
    }
    if (packsChanged) await deps.savePacks(stored);
    if (!answered) return finish(meta, { problems: [{ code: "unavailable" }] }, "unavailable");

    const outcome = outcomeOf(remote, problems, host);
    const patch: Partial<StoredSyncMeta> = { problems };
    if (remote) {
      patch.lastSyncAt = deps.now();
      if (host) patch.host = host;
    }
    const result = await finish(meta, patch, outcome);
    if (remote && trigger === "auto" && host?.refreshing && !followUpScheduled) {
      followUpScheduled = true;
      deps.later(() => {
        followUpScheduled = false;
        void sync("followup").catch(() => {});
      }, FOLLOW_UP_DELAY_MS);
    }
    return result;
  }

  function start(trigger: RuleSyncTrigger): Promise<RuleSyncResult> {
    const promise: Promise<RuleSyncResult> = run(trigger).finally(() => {
      if (current?.promise === promise) current = null;
    });
    current = { manual: trigger === "manual", promise };
    return promise;
  }

  function sync(trigger: RuleSyncTrigger = "manual"): Promise<RuleSyncResult> {
    if (!current) return start(trigger);
    if (trigger !== "manual" || current.manual) return current.promise;
    queuedManual ??= current.promise
      .catch(() => undefined)
      .then(() => {
        queuedManual = null;
        return sync("manual");
      });
    return queuedManual;
  }

  return { sync };
}
