/**
 * 作者工作看板（GitHub Activity Workboard）纯类型与数据聚合模块。
 *
 * 供服务端 `/api/activity` 与客户端 `WorkboardApp` 共用：
 * - 日期分桶统一按北京时间（Asia/Shanghai，与网站社区元数据约定一致）
 * - 区分人类提交与自动化 bot 提交（如 i18n-mt / dependabot），避免自动翻译 JSON 扭曲代码变更量
 * - 统计今日 / 近 7 天 / 近 30 天提交与代码增删量、连续活跃天数（streak）、峰值日
 * - 汇总 GitHub Actions 工作流最新状态与通过率
 */

export const ACTIVITY_WINDOW_DAYS = 30;
export const ACTIVITY_TIMEZONE = "Asia/Shanghai";

export interface CommitEntry {
  oid: string;
  shortOid: string;
  headline: string;
  committedDate: string;
  additions: number;
  deletions: number;
  changedFiles: number;
  url: string;
  authorLogin: string | null;
  authorName: string;
  authorAvatarUrl: string | null;
  isBot: boolean;
}

export interface DailyBucket {
  /** YYYY-MM-DD (Asia/Shanghai) */
  date: string;
  commits: number;
  additions: number;
  deletions: number;
  changedFiles: number;
  /** additions + deletions */
  churn: number;
}

export interface PeriodStats {
  commits: number;
  additions: number;
  deletions: number;
  changedFiles: number;
}

export interface WorkloadSummary {
  today: PeriodStats;
  last7d: PeriodStats & { activeDays: number };
  last30d: PeriodStats & { activeDays: number; netLines: number };
  currentStreak: number;
  longestStreak: number;
  peakDay: { date: string; commits: number; churn: number } | null;
}

export interface ActionRunItem {
  id: number;
  name: string;
  displayTitle: string;
  headBranch: string;
  headSha: string;
  event: string;
  status: string;
  conclusion: string | null;
  createdAt: string;
  updatedAt: string;
  runStartedAt: string | null;
  durationSec: number | null;
  url: string;
  runNumber: number;
  actorLogin: string | null;
  actorAvatarUrl: string | null;
}

export interface WorkflowHead {
  name: string;
  status: string;
  conclusion: string | null;
  updatedAt: string;
  url: string;
  headBranch: string;
}

export interface ActionsSummary {
  available: boolean;
  inProgressCount: number;
  queuedCount: number;
  completedCount: number;
  successCount: number;
  failureCount: number;
  successRate: number | null;
  workflows: WorkflowHead[];
  runs: ActionRunItem[];
}

export type CheckState = "SUCCESS" | "FAILURE" | "PENDING" | "ERROR" | "EXPECTED" | null;

export interface PullRequestLabel {
  name: string;
  color: string;
}

export interface PullRequestItem {
  number: number;
  title: string;
  url: string;
  isDraft: boolean;
  state: "OPEN" | "MERGED";
  createdAt: string;
  updatedAt: string;
  mergedAt: string | null;
  additions: number;
  deletions: number;
  changedFiles: number;
  headRefName: string;
  baseRefName: string;
  authorLogin: string | null;
  authorAvatarUrl: string | null;
  labels: PullRequestLabel[];
  checkState: CheckState;
}

export interface PullRequestsSummary {
  openTotal: number;
  readyCount: number;
  draftCount: number;
  mergedLast7d: number;
  mergedLast30d: number;
  open: PullRequestItem[];
  recentMerged: PullRequestItem[];
}

export interface AuthorHighlight {
  login: string;
  avatarUrl: string | null;
  url: string;
  commits30d: number;
  sharePct: number;
}

export interface ActivityPayload {
  repo: {
    nameWithOwner: string;
    url: string;
    defaultBranch: string;
    stars: number;
    openIssues: number;
  };
  author: AuthorHighlight | null;
  windowDays: number;
  timezone: typeof ACTIVITY_TIMEZONE;
  generatedAt: string;
  /** 排除 bot 后的按天聚合（默认展示） */
  daily: DailyBucket[];
  /** 包含 bot 的按天聚合 */
  dailyAll: DailyBucket[];
  summary: WorkloadSummary;
  summaryAll: WorkloadSummary;
  botCommitCount: number;
  commits: CommitEntry[];
  actions: ActionsSummary;
  pullRequests: PullRequestsSummary;
}

const SHANGHAI_DAY_FMT = new Intl.DateTimeFormat("en-CA", {
  timeZone: ACTIVITY_TIMEZONE,
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
});

/** 将时间转换为北京时间自然日 YYYY-MM-DD。 */
export function toShanghaiDateKey(input: Date | string): string {
  const date = typeof input === "string" ? new Date(input) : input;
  return SHANGHAI_DAY_FMT.format(date);
}

/** 生成截至 now（含）的连续 N 天北京时间日期键（升序）。 */
export function buildDateWindow(now: Date, days = ACTIVITY_WINDOW_DAYS): string[] {
  const todayKey = toShanghaiDateKey(now);
  // 用中午 12:00 UTC+8 锚点按天回退，彻底避免跨日边界误差
  const anchor = new Date(`${todayKey}T12:00:00+08:00`);
  const result: string[] = [];
  for (let i = days - 1; i >= 0; i--) {
    const d = new Date(anchor.getTime() - i * 86_400_000);
    result.push(toShanghaiDateKey(d));
  }
  return result;
}

const BOT_NAMES: Record<string, true> = {
  "github-actions": true,
  "github-actions[bot]": true,
  dependabot: true,
  "dependabot[bot]": true,
  renovate: true,
  "renovate[bot]": true,
  "pre-commit-ci[bot]": true,
  "codecov[bot]": true,
  "fluxdown-bot": true,
};

/** 判断提交作者是否为自动化机器人账号。 */
export function isBotAuthor(login: string | null | undefined, name: string | null | undefined): boolean {
  const l = (login ?? "").trim().toLowerCase();
  const n = (name ?? "").trim().toLowerCase();
  if (l.endsWith("[bot]") || n.endsWith("[bot]")) return true;
  if (l && Object.hasOwn(BOT_NAMES, l)) return true;
  if (n && Object.hasOwn(BOT_NAMES, n)) return true;
  return false;
}

/** 按连续日期窗口聚合提交记录，并计算核心工作量指标。 */
export function aggregateCommits(
  commits: readonly CommitEntry[],
  now: Date,
  days = ACTIVITY_WINDOW_DAYS,
): { daily: DailyBucket[]; summary: WorkloadSummary } {
  const keys = buildDateWindow(now, days);
  const map = new Map<string, DailyBucket>();
  for (const date of keys) {
    map.set(date, { date, commits: 0, additions: 0, deletions: 0, changedFiles: 0, churn: 0 });
  }

  for (const c of commits) {
    const key = toShanghaiDateKey(c.committedDate);
    const bucket = map.get(key);
    if (!bucket) continue;
    bucket.commits += 1;
    bucket.additions += Math.max(0, c.additions);
    bucket.deletions += Math.max(0, c.deletions);
    bucket.changedFiles += Math.max(0, c.changedFiles);
    bucket.churn = bucket.additions + bucket.deletions;
  }

  const daily = keys.map((k) => map.get(k)!);
  const todayBucket = daily[daily.length - 1] ?? {
    date: toShanghaiDateKey(now),
    commits: 0,
    additions: 0,
    deletions: 0,
    changedFiles: 0,
    churn: 0,
  };

  const last7 = daily.slice(-7);
  const last7d = {
    commits: 0,
    additions: 0,
    deletions: 0,
    changedFiles: 0,
    activeDays: 0,
  };
  for (const b of last7) {
    last7d.commits += b.commits;
    last7d.additions += b.additions;
    last7d.deletions += b.deletions;
    last7d.changedFiles += b.changedFiles;
    if (b.commits > 0) last7d.activeDays += 1;
  }

  const last30d = {
    commits: 0,
    additions: 0,
    deletions: 0,
    changedFiles: 0,
    activeDays: 0,
    netLines: 0,
  };
  let longestStreak = 0;
  let runningStreak = 0;
  let peakDay: WorkloadSummary["peakDay"] = null;

  for (const b of daily) {
    last30d.commits += b.commits;
    last30d.additions += b.additions;
    last30d.deletions += b.deletions;
    last30d.changedFiles += b.changedFiles;
    if (b.commits > 0) {
      last30d.activeDays += 1;
      runningStreak += 1;
      if (runningStreak > longestStreak) longestStreak = runningStreak;
      if (
        !peakDay ||
        b.commits > peakDay.commits ||
        (b.commits === peakDay.commits && b.churn > peakDay.churn)
      ) {
        peakDay = { date: b.date, commits: b.commits, churn: b.churn };
      }
    } else {
      runningStreak = 0;
    }
  }
  last30d.netLines = last30d.additions - last30d.deletions;

  // 当前连续活跃天数：今天有提交则从今天往回数；今天尚未提交则从昨天往回数（今日未结束不打断连击）
  let currentStreak = 0;
  const startIdx = daily.length - 1;
  if (startIdx >= 0) {
    let idx = daily[startIdx].commits > 0 ? startIdx : startIdx - 1;
    while (idx >= 0 && daily[idx].commits > 0) {
      currentStreak += 1;
      idx -= 1;
    }
  }

  return {
    daily,
    summary: {
      today: {
        commits: todayBucket.commits,
        additions: todayBucket.additions,
        deletions: todayBucket.deletions,
        changedFiles: todayBucket.changedFiles,
      },
      last7d,
      last30d,
      currentStreak,
      longestStreak,
      peakDay,
    },
  };
}

/** 从人类提交中找出最活跃的主要作者。 */
export function pickPrimaryAuthor(humanCommits: readonly CommitEntry[]): AuthorHighlight | null {
  if (humanCommits.length === 0) return null;
  const counts = new Map<string, { login: string; avatarUrl: string | null; count: number }>();
  for (const c of humanCommits) {
    if (!c.authorLogin) continue;
    const prev = counts.get(c.authorLogin);
    if (prev) {
      prev.count += 1;
      if (!prev.avatarUrl && c.authorAvatarUrl) prev.avatarUrl = c.authorAvatarUrl;
    } else {
      counts.set(c.authorLogin, { login: c.authorLogin, avatarUrl: c.authorAvatarUrl, count: 1 });
    }
  }
  let top: { login: string; avatarUrl: string | null; count: number } | null = null;
  for (const entry of counts.values()) {
    if (!top || entry.count > top.count) top = entry;
  }
  if (!top) return null;
  return {
    login: top.login,
    avatarUrl: top.avatarUrl,
    url: `https://github.com/${encodeURIComponent(top.login)}`,
    commits30d: top.count,
    sharePct: Math.round((top.count / humanCommits.length) * 100),
  };
}

/** 汇总 GitHub Actions 运行列表，提取进行中数量、通过率与各流水线最新状态。 */
export function summarizeActionRuns(runs: readonly ActionRunItem[], available = true): ActionsSummary {
  let inProgressCount = 0;
  let queuedCount = 0;
  let completedCount = 0;
  let successCount = 0;
  let failureCount = 0;
  const headByWorkflow = new Map<string, WorkflowHead>();

  for (const run of runs) {
    if (run.status === "in_progress") {
      inProgressCount += 1;
    } else if (run.status === "queued" || run.status === "waiting" || run.status === "pending") {
      queuedCount += 1;
    } else if (run.status === "completed") {
      completedCount += 1;
      if (run.conclusion === "success") successCount += 1;
      else if (run.conclusion === "failure" || run.conclusion === "timed_out") failureCount += 1;
    }

    if (!headByWorkflow.has(run.name)) {
      headByWorkflow.set(run.name, {
        name: run.name,
        status: run.status,
        conclusion: run.conclusion,
        updatedAt: run.updatedAt,
        url: run.url,
        headBranch: run.headBranch,
      });
    }
  }

  const counted = successCount + failureCount;
  const successRate = counted > 0 ? Math.round((successCount / counted) * 100) : null;
  return {
    available,
    inProgressCount,
    queuedCount,
    completedCount,
    successCount,
    failureCount,
    successRate,
    workflows: [...headByWorkflow.values()].slice(0, 8),
    runs: [...runs],
  };
}

/** 计算单次 Action 运行耗时（秒）；无有效起止时间返回 null。 */
export function computeRunDurationSec(
  status: string,
  runStartedAt: string | null | undefined,
  updatedAt: string | null | undefined,
  nowMs = Date.now(),
): number | null {
  if (!runStartedAt) return null;
  const start = Date.parse(runStartedAt);
  if (!Number.isFinite(start)) return null;
  const end = status === "completed" && updatedAt ? Date.parse(updatedAt) : nowMs;
  if (!Number.isFinite(end) || end < start) return null;
  return Math.round((end - start) / 1000);
}

/** 格式化数字（1234 -> "1.2k"，百万级 -> "1.2M"），保留精确可读性。 */
export function formatCompactNumber(n: number): string {
  const abs = Math.abs(n);
  const sign = n < 0 ? "-" : "";
  if (abs >= 1_000_000) return `${sign}${(abs / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
  if (abs >= 10_000) return `${sign}${(abs / 1_000).toFixed(1).replace(/\.0$/, "")}k`;
  return n.toLocaleString("en-US");
}

type DurationFmtCtor = new (
  loc: string,
  opts: { style: "narrow" | "short" | "long" | "digital" },
) => { format: (d: { hours?: number; minutes?: number; seconds?: number }) => string };

function getDurationFormatCtor(): DurationFmtCtor | null {
  const candidate = Reflect.get(Intl, "DurationFormat");
  return typeof candidate === "function" ? (candidate as DurationFmtCtor) : null;
}

/** 将秒数格式化为紧凑本地化时长（优先使用 Intl.DurationFormat）。 */
export function formatDuration(seconds: number | null, locale: string): string {
  if (seconds === null || seconds < 0) return "—";
  const rounded = Math.max(1, Math.round(seconds));
  const hours = Math.floor(rounded / 3600);
  const minutes = Math.floor((rounded % 3600) / 60);
  const secs = rounded % 60;

  const Ctor = getDurationFormatCtor();
  if (Ctor) {
    try {
      const fmt = new Ctor(locale, { style: "narrow" });
      if (hours > 0) return fmt.format({ hours, minutes });
      if (minutes > 0) return fmt.format({ minutes, seconds: secs });
      return fmt.format({ seconds: secs });
    } catch {
      // Fall through to compact fallback
    }
  }

  if (hours > 0) return `${hours}h ${minutes}m`;
  if (minutes > 0) return `${minutes}m ${secs}s`;
  return `${secs}s`;
}
